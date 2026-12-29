use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use bytes::Bytes;
use fake_icloud::{DownloadFault, FakeICloud, PERSONAL, PhotoFile as FakeFile, SHARED, UploadFault};
use futures_util::{StreamExt, stream};
use pileus::photos::{
    FileBody, Fingerprint, Library, PhotoFile, PhotoId, RawUpload, Upload, UploadOutcome, UploadStatus,
};
use pileus::{Error, ErrorKind};
use serde_json::json;
use tempfile::TempDir;

use crate::common::{builder, id, kind, libraries, sign_in_with, start};

const DNG: &str = "com.adobe.raw-image";

/// Test data without repeating parts.
fn file(size: u32) -> Vec<u8> {
    (0..size).map(|n| (n.wrapping_mul(2_654_435_761) >> 24) as u8).collect()
}

fn picture(name: &str) -> Upload {
    Upload::new(name, FileBody::from_bytes(file(5000)))
}

fn raw(bytes: &[u8]) -> RawUpload {
    RawUpload::new(DNG, 6000, 4000, FileBody::from_bytes(bytes.to_vec()))
}

/// A body that sends a tenth of the file at a time.
fn slowly(bytes: Vec<u8>, pause: Duration) -> FileBody {
    let size = bytes.len() as u64;
    let pieces: Vec<_> = bytes.chunks(bytes.len() / 10).map(Bytes::copy_from_slice).collect();
    FileBody::from_stream(
        size,
        stream::iter(pieces).then(move |piece| async move {
            tokio::time::sleep(pause).await;
            Ok(piece)
        }),
    )
}

fn names_in(folder: &TempDir) -> Vec<String> {
    let entries = std::fs::read_dir(folder.path()).unwrap();
    entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect()
}

/// A client that times out after 200 milliseconds without progress.
async fn start_impatient() -> (FakeICloud, Library) {
    let fake = FakeICloud::start().await;
    let icloud = sign_in_with(builder(&fake).timeout(Duration::from_millis(200))).await;
    let personal = icloud.photos().personal_library().await.unwrap();
    (fake, personal)
}

#[tokio::test]
async fn a_photo() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    fake.state().switches.processing_steps = 1;
    let taken = "2026-07-01T12:00:00+05:30[Asia/Kolkata]".parse().unwrap();
    let outcome = personal.upload(picture("IMG_0001.JPG").modified_at(&taken)).await.unwrap();
    assert_eq!(outcome.photo_id(), &id("IMG_0001.JPG"));
    let UploadOutcome::Created(job) = outcome else { panic!("it is new") };
    assert!(matches!(job.status().await.unwrap(), UploadStatus::Processing { percent: 0..100, .. }));
    job.wait(Duration::from_secs(5)).await.unwrap();
    assert_eq!(job.status().await.unwrap(), UploadStatus::Complete);
    assert_eq!(fake.file(PERSONAL, "IMG_0001.JPG", FakeFile::Original), Some(file(5000)));
    let said = fake.state().uploads[0].clone();
    assert_eq!((said.time_zone.as_str(), said.time_zone_offset), ("Asia/Kolkata", -330));
    assert_eq!(said.modified_ms, taken.timestamp().as_millisecond());

    for name in ["IMG_0001.JPG", "OTHER.JPG"] {
        let again = personal.upload(picture(name)).await.unwrap();
        assert!(matches!(&again, UploadOutcome::Duplicate(photo) if *photo == id("IMG_0001.JPG")), "{again:?}");
    }
    assert_eq!(kind(shared.upload(picture("IMG_0002.JPG")).await), Some(ErrorKind::InvalidInput));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_photo_from_a_file() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let folder = TempDir::new().unwrap();
    let path = folder.path().join("IMG_0001.JPG");
    std::fs::write(&path, file(700_000)).unwrap();
    let time = std::time::UNIX_EPOCH + Duration::from_millis(1_780_000_000_000);
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();

    let _ = personal.upload(Upload::from_path(&path).await.unwrap().time_zone_name("Asia/Tokyo")).await.unwrap();
    assert_eq!(fake.file(PERSONAL, "IMG_0001.JPG", FakeFile::Original), Some(file(700_000)));
    let said = fake.state().uploads[0].clone();
    assert_eq!((said.modified_ms, said.time_zone.as_str()), (1_780_000_000_000, "Asia/Tokyo"));

    // Windows reports a folder as "permission denied".
    let is_folder = if cfg!(windows) { io::ErrorKind::PermissionDenied } else { io::ErrorKind::IsADirectory };
    for (path, reason) in [(folder.path(), is_folder), (&folder.path().join("x"), io::ErrorKind::NotFound)] {
        let error = Upload::from_path(path).await.unwrap_err();
        let cause = std::error::Error::source(&error).and_then(|cause| cause.downcast_ref::<io::Error>());
        assert_eq!((error.kind(), cause.map(io::Error::kind)), (ErrorKind::Io, Some(reason)));
    }
    fake.assert_no_complaints();
}

#[tokio::test]
async fn files_that_apple_does_not_take() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let error = personal.upload(picture("IMG_0001.DNG")).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnsupportedFile, "{error}");
    fake.fail_next("putAsset", 1, 413, json!({}));
    assert_eq!(kind(personal.upload(picture("IMG_0001.JPG")).await), Some(ErrorKind::UnsupportedFile));

    for name in ["", "..", "a/b.jpg", "a\\b.jpg", "a\n.jpg"] {
        assert_eq!(kind(personal.upload(picture(name)).await), Some(ErrorKind::InvalidInput), "{name:?}");
    }
    let empty = Upload::new("IMG_0001.JPG", FileBody::from_bytes(""));
    assert_eq!(kind(personal.upload(empty).await), Some(ErrorKind::InvalidInput));

    fake.state().switches.storage_full = true;
    let error = personal.upload(picture("IMG_0001.JPG")).await.unwrap_err();
    assert_eq!((error.kind(), error.is_transient()), (ErrorKind::StorageFull, false));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_file_of_which_no_photo_can_be_made() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    fake.state().switches.processing_error = Some(404);
    let UploadOutcome::Created(job) = personal.upload(picture("IMG_0001.JPG")).await.unwrap() else { panic!("new") };
    assert!(matches!(job.status().await.unwrap(), UploadStatus::Failed { code: 404, .. }));
    let error = job.wait(Duration::from_secs(5)).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ProcessingFailed);
    assert!(error.to_string().ends_with("404"), "{error}");

    let state = || fake.state();
    state().switches.processing_error = None;
    state().switches.processing_steps = 1000;
    let UploadOutcome::Created(job) = personal.upload(picture("IMG_0002.JPG")).await.unwrap() else { panic!("new") };
    assert_eq!(kind(job.wait(Duration::from_millis(50)).await), Some(ErrorKind::Timeout));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn mistakes_of_the_caller() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let upload = async |size: u64, pieces: Vec<io::Result<Bytes>>| {
        personal.upload(Upload::new("IMG_0001.JPG", FileBody::from_stream(size, stream::iter(pieces)))).await
    };
    let piece = || Ok(Bytes::from(file(100_000)));
    let words = |error: &Error| {
        assert_eq!(error.kind(), ErrorKind::Io, "{error:?}");
        std::error::Error::source(error).unwrap().downcast_ref::<io::Error>().unwrap().to_string()
    };
    let error = upload(200_000, vec![piece(), Err(io::Error::other("the card was pulled out"))]).await.unwrap_err();
    assert_eq!(words(&error), "the card was pulled out");
    assert!(words(&upload(200_000, vec![piece()]).await.unwrap_err()).contains("shorter"));
    assert!(words(&upload(100_000, vec![piece(), piece()]).await.unwrap_err()).contains("longer"));
    assert!(words(&upload(99_999, vec![piece()]).await.unwrap_err()).contains("longer"));

    let other = FileBody::from_bytes(file(5000)).expect_fingerprint(Fingerprint::of(b"another file"));
    let result = personal.upload(Upload::new("IMG_0001.JPG", other)).await;
    assert_eq!(kind(result), Some(ErrorKind::FingerprintMismatch));
    assert_eq!((fake.count("putAsset"), fake.photos(PERSONAL).len()), (0, 0));
}

#[tokio::test]
async fn files_that_arrive_broken() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    fake.put_photo(PERSONAL, "IMG_0002.JPG", b"a photo");
    for fault in [UploadFault::WrongSize, UploadFault::WrongFingerprint] {
        fake.state().switches.upload_fault = Some(fault);
        let error = personal.upload(picture("IMG_0001.JPG")).await.unwrap_err();
        assert_eq!((error.kind(), error.is_transient()), (ErrorKind::Incomplete, true), "{fault:?}");
        let result = personal.attach_raw(&id("IMG_0002.JPG"), raw(b"raw")).await;
        assert_eq!(kind(result), Some(ErrorKind::Incomplete), "{fault:?}");
    }
    assert_eq!((fake.count("putAsset"), fake.count("records/modify")), (0, 0));
    fake.assert_no_complaints();
}

/// Without a size or fingerprint, a receipt can't be checked. A new photo is still accepted, but not a RAW, whose
/// record the client writes itself.
#[tokio::test]
async fn receipts_that_do_not_say_what_arrived() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    fake.put_photo(PERSONAL, "IMG_0009.JPG", b"a photo");
    for (n, fault) in [UploadFault::Bare, UploadFault::UnknownFingerprint].into_iter().enumerate() {
        fake.state().switches.upload_fault = Some(fault);
        let name = format!("IMG_000{n}.JPG");
        let outcome = personal.upload(Upload::new(&name, FileBody::from_bytes(name.clone()))).await.unwrap();
        assert!(matches!(outcome, UploadOutcome::Created(_)), "{fault:?}");
        let result = personal.attach_raw(&id("IMG_0009.JPG"), raw(b"raw")).await;
        assert_eq!(kind(result), Some(ErrorKind::UnexpectedAnswer), "{fault:?}");
    }
    assert_eq!((fake.photos(PERSONAL).len(), fake.count("records/modify")), (3, 0));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn what_is_not_repeated() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    // Requesting an upload URL is safe to retry.
    fake.fail_next("createUploadUrl", 2, 503, json!({}));
    fake.fail_next("bytes", 1, 503, json!({}));
    assert_eq!(kind(personal.upload(picture("IMG_0001.JPG")).await), Some(ErrorKind::Busy));
    assert_eq!((fake.count("createUploadUrl"), fake.count("bytes"), fake.count("putAsset")), (3, 1, 0));

    fake.fail_next("putAsset", 1, 503, json!({}));
    assert_eq!(kind(personal.upload(picture("IMG_0001.JPG")).await), Some(ErrorKind::Busy));
    fake.lose_next("putAsset", 1);
    assert_eq!(kind(personal.upload(picture("IMG_0001.JPG")).await), Some(ErrorKind::Network));
    assert_eq!(fake.count("putAsset"), 2);
    // A new call reports the actual result.
    let outcome = personal.upload(picture("IMG_0001.JPG")).await.unwrap();
    assert!(matches!(outcome, UploadOutcome::Duplicate(_)));

    // File servers never receive the session, so their 401 is not a sign-out.
    fake.fail_next("bytes", 1, 401, json!({}));
    assert_eq!(kind(personal.upload(picture("IMG_0002.JPG")).await), Some(ErrorKind::Refused));
    assert_eq!(fake.count("validate"), 0);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn slow_transfers_go_on_and_those_that_stand_still_end() {
    let (fake, personal) = start_impatient().await;
    let begun = Instant::now();
    let slow = Upload::new("IMG_0001.JPG", slowly(file(5000), Duration::from_millis(40)));
    let _ = personal.upload(slow).await.unwrap();
    assert!(begun.elapsed() > Duration::from_millis(400), "longer than the stall timeout");
    let stuck = FileBody::from_stream(10, stream::iter([Ok(Bytes::from_static(b"12345"))]).chain(stream::pending()));
    assert_eq!(kind(personal.upload(Upload::new("IMG_0002.JPG", stuck)).await), Some(ErrorKind::Timeout));
    fake.state().switches.upload_fault = Some(UploadFault::Stalls);
    assert_eq!(kind(personal.upload(picture("IMG_0002.JPG")).await), Some(ErrorKind::Timeout));

    fake.put_photo(PERSONAL, "IMG_0001.HEIC", &file(50_000));
    fake.state().switches.download_fault = Some(DownloadFault::Slow(40));
    let begun = Instant::now();
    let download = personal.download(&id("IMG_0001.HEIC"), PhotoFile::Original).await.unwrap();
    assert_eq!(download.bytes().await.unwrap(), file(50_000));
    assert!(begun.elapsed() > Duration::from_millis(400));
    fake.state().switches.download_fault = Some(DownloadFault::Stalls);
    let download = personal.download(&id("IMG_0001.HEIC"), PhotoFile::Original).await.unwrap();
    assert_eq!(kind(download.bytes().await), Some(ErrorKind::Timeout));

    // A slow reader is not a stalled transfer.
    fake.state().switches.download_fault = None;
    let mut download = personal.download(&id("IMG_0001.HEIC"), PhotoFile::Original).await.unwrap();
    while let Some(piece) = download.next().await {
        piece.unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // A response that never arrives.
    fake.stall_next("records/lookup", 3);
    assert_eq!(kind(personal.photo(&id("IMG_0001.HEIC")).await), Some(ErrorKind::Timeout));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn an_upload_that_is_dropped() {
    struct Notice(Option<tokio::sync::oneshot::Sender<()>>);
    impl Drop for Notice {
        fn drop(&mut self) {
            let _ = self.0.take().unwrap().send(());
        }
    }
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let (sender, dropped) = tokio::sync::oneshot::channel();
    let notice = Notice(Some(sender));
    let begin = stream::iter([Ok(Bytes::from(file(100_000)))]);
    let body = begin.chain(stream::pending()).inspect(move |_| {
        let _ = &notice;
    });
    let upload = Upload::new("IMG_0001.JPG", FileBody::from_stream(200_000, body));
    let library = personal.clone();
    let upload = tokio::spawn(async move { library.upload(upload).await.map(drop) });
    while fake.count("bytes") == 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    upload.abort();
    assert!(upload.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(5), dropped).await.expect("the caller's stream is let go").unwrap();

    // The lock for changes is released.
    let _ = personal.upload(picture("IMG_0001.JPG")).await.unwrap();
    personal.set_favorite(&[id("IMG_0001.JPG")], true).await.into_result().unwrap();
    assert_eq!(fake.count("putAsset"), 1);
}

#[tokio::test]
async fn a_raw_beside_its_picture() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let photo = personal.upload(picture("IMG_0001.JPG")).await.unwrap().photo_id().clone();
    fake.state().switches.busy_changes = 1;
    fake.state().switches.stale_lookups = 1;
    let folder = TempDir::new().unwrap();
    let path = folder.path().join("IMG_0001.DNG");
    std::fs::write(&path, file(300_000)).unwrap();
    personal.attach_raw(&photo, RawUpload::from_path(&path, 6000, 4000).await.unwrap()).await.unwrap();
    let info = personal.photo(&photo).await.unwrap().unwrap().raw.unwrap();
    assert_eq!((info.type_id.as_deref(), info.dimensions), (Some(DNG), Some((6000, 4000))));
    assert_eq!((info.size, info.fingerprint), (300_000, Some(Fingerprint::of(&file(300_000)))));
    assert_eq!(fake.count("bytes"), 2, "a conflict does not send the file again");
    personal.attach_raw(&photo, RawUpload::from_path(&path, 6000, 4000).await.unwrap()).await.unwrap();
    assert_eq!(fake.count("bytes"), 2, "the same file is known by its fingerprint");

    // The RAW moves with the photo, in both directions.
    personal.move_to(&shared, std::slice::from_ref(&photo)).await.into_result().unwrap();
    shared.download(&photo, PhotoFile::Raw).await.unwrap().save(folder.path().join("back.DNG")).await.unwrap();
    assert!(std::fs::read(folder.path().join("back.DNG")).unwrap() == file(300_000));
    let result = personal.attach_raw(&photo, raw(b"raw")).await;
    assert_eq!(kind(result), Some(ErrorKind::NotFound), "it is not here any more");
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_raw_replaces_no_other_one() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let photo = id("IMG_0001.JPG");
    fake.put_photo(PERSONAL, "IMG_0001.JPG", b"a picture");
    personal.attach_raw(&photo, raw(b"raw")).await.unwrap();
    let sent = fake.count("bytes");

    // A different size or known fingerprint is detected before the upload.
    assert_eq!(kind(personal.attach_raw(&photo, raw(b"other")).await), Some(ErrorKind::AlreadyExists));
    let known = |bytes: &'static [u8]| {
        let body = FileBody::from_bytes(bytes).expect_fingerprint(Fingerprint::of(bytes));
        RawUpload::new(DNG, 1, 1, body)
    };
    assert_eq!(kind(personal.attach_raw(&photo, known(b"RAW")).await), Some(ErrorKind::AlreadyExists));
    personal.attach_raw(&photo, known(b"raw")).await.unwrap();
    assert_eq!(fake.count("bytes"), sent);

    // The same size without a known fingerprint is detected after it.
    assert_eq!(kind(personal.attach_raw(&photo, raw(b"RAW")).await), Some(ErrorKind::AlreadyExists));
    personal.attach_raw(&photo, raw(b"raw")).await.unwrap();
    assert_eq!((fake.count("bytes"), fake.count("records/modify")), (sent + 2, 1));
    assert_eq!(fake.file(PERSONAL, "IMG_0001.JPG", FakeFile::Raw).as_deref(), Some(b"raw".as_slice()));

    for bad in
        [RawUpload::new("", 1, 1, FileBody::from_bytes("x")), RawUpload::new(DNG, 0, 1, FileBody::from_bytes("x"))]
    {
        assert_eq!(kind(personal.attach_raw(&photo, bad).await), Some(ErrorKind::InvalidInput));
    }
    assert_eq!(kind(personal.attach_raw(&id("nobody"), raw(b"raw")).await), Some(ErrorKind::NotFound));
    fake.assert_no_complaints();
}

/// An unreadable RAW still counts as an existing one.
#[tokio::test]
async fn a_raw_that_cannot_be_read_is_not_replaced() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    for (n, size) in [json!(null), json!({ "value": "9" }), json!({ "value": 0 })].into_iter().enumerate() {
        let name = format!("IMG_000{n}.JPG");
        fake.put_photo(PERSONAL, &name, name.as_bytes());
        fake.put_file(PERSONAL, &name, FakeFile::Raw, b"first raw");
        let fields = json!({ "resOriginalAltFileSize": size });
        fake.change_record(PERSONAL, &format!("m-{name}"), fields.as_object().unwrap());
        assert_eq!(kind(personal.attach_raw(&id(&name), raw(b"other")).await), Some(ErrorKind::AlreadyExists));
        assert_eq!(fake.file(PERSONAL, &name, FakeFile::Raw).as_deref(), Some(b"first raw".as_slice()));
    }
    fake.assert_no_complaints();
}

/// Apple only recognizes a file while its photo is in the personal library.
#[tokio::test]
async fn a_file_whose_photo_was_deleted_or_moved() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let first = personal.upload(picture("IMG_0001.JPG")).await.unwrap().photo_id().clone();
    personal.attach_raw(&first, raw(b"raw")).await.unwrap();
    personal.delete(std::slice::from_ref(&first)).await.into_result().unwrap();

    // Both photos share a master, and with it the file name and the RAW.
    let outcome = personal.upload(picture("OTHER.JPG")).await.unwrap();
    assert!(matches!(outcome, UploadOutcome::Created(_)));
    let second = outcome.photo_id().clone();
    assert_eq!((second.master_id(), second == first), (first.master_id(), false));
    let photo = personal.photo(&second).await.unwrap().unwrap();
    assert_eq!((photo.filename.as_deref(), photo.raw.is_some()), (Some("IMG_0001.JPG"), true));
    assert_eq!(personal.photo(&first).await.unwrap(), None);
    personal.attach_raw(&second, raw(b"raw")).await.unwrap();
    assert_eq!(kind(personal.attach_raw(&second, raw(b"other")).await), Some(ErrorKind::AlreadyExists));

    personal.move_to(&shared, std::slice::from_ref(&second)).await.into_result().unwrap();
    let third = personal.upload(picture("IMG_0001.JPG")).await.unwrap().photo_id().clone();
    personal.move_to(&shared, std::slice::from_ref(&third)).await.into_result().unwrap();
    assert_eq!(shared.photos(&[first, second, third]).await.unwrap().len(), 2);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_change_whose_answer_was_lost() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let photo = id("IMG_0001.JPG");
    fake.put_photo(PERSONAL, "IMG_0001.JPG", b"a picture");
    fake.lose_next("records/modify", 1);
    assert_eq!(kind(personal.attach_raw(&photo, raw(b"raw")).await), Some(ErrorKind::Network));
    assert_eq!(fake.count("records/modify"), 1);
    personal.attach_raw(&photo, raw(b"raw")).await.unwrap();
    assert_eq!(fake.count("records/modify"), 1, "it was made");
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_raw_that_is_a_photo_of_its_own() {
    let (fake, icloud) = start().await;
    let (_, shared) = libraries(&icloud).await;
    let (picture, dng) = (id("IMG_0001.JPG"), id("IMG_0001.DNG"));
    fake.put_photo(SHARED, "IMG_0001.JPG", b"a picture");
    fake.put_photo(SHARED, "IMG_0001.DNG", &file(200_000));
    assert_eq!(kind(shared.copy_raw(&picture, &dng).await), Some(ErrorKind::InvalidInput), "the wrong way round");
    assert_eq!(kind(shared.copy_raw(&dng, &dng).await), Some(ErrorKind::InvalidInput));
    assert_eq!(kind(shared.copy_raw(&id("nobody"), &picture).await), Some(ErrorKind::NotFound));

    // An interrupted download is not the caller's mistake.
    fake.state().switches.download_fault = Some(DownloadFault::EndsEarly);
    assert_eq!(kind(shared.copy_raw(&dng, &picture).await), Some(ErrorKind::Incomplete));
    assert_eq!(fake.count("records/modify"), 0);
    fake.state().switches.download_fault = None;

    shared.copy_raw(&dng, &picture).await.unwrap();
    assert!(fake.file(SHARED, "IMG_0001.JPG", FakeFile::Raw) == Some(file(200_000)));
    let downloads = fake.count("download");
    shared.copy_raw(&dng, &picture).await.unwrap();
    assert_eq!(fake.count("download"), downloads, "it is there already");
    assert_eq!(fake.photos(SHARED).len(), 2, "its own RAW stays");

    fake.put_photo(SHARED, "IMG_0002.DNG", b"what another sensor saw");
    assert_eq!(kind(shared.copy_raw(&id("IMG_0002.DNG"), &picture).await), Some(ErrorKind::AlreadyExists));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn files_that_come_broken() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let folder = TempDir::new().unwrap();
    let path = folder.path().join("IMG_0001.HEIC");
    std::fs::write(&path, "what was there before").unwrap();
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", &file(100_000));
    let download = async || personal.download(&id("IMG_0001.HEIC"), PhotoFile::Original).await.unwrap();
    for fault in [DownloadFault::Short, DownloadFault::OtherBytes, DownloadFault::EndsEarly] {
        fake.state().switches.download_fault = Some(fault);
        assert_eq!(kind(download().await.bytes().await), Some(ErrorKind::Incomplete), "{fault:?}");
        assert_eq!(kind(download().await.save(&path).await), Some(ErrorKind::Incomplete), "{fault:?}");
        // In a stream, the error is the last item.
        let items: Vec<_> = download().await.collect().await;
        assert!(items.last().unwrap().is_err());
        assert_eq!(items.iter().filter(|item| item.is_err()).count(), 1);
    }
    assert_eq!(names_in(&folder), ["IMG_0001.HEIC"], "nothing is left over");
    assert_eq!(std::fs::read(&path).unwrap(), b"what was there before");
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_file_longer_than_apple_says() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", b"a photo");
    let fields = json!({ "resOriginalFileSize": { "value": 3, "type": "INT64" } });
    fake.change_record(PERSONAL, "m-IMG_0001.HEIC", fields.as_object().unwrap());
    let download = personal.download(&id("IMG_0001.HEIC"), PhotoFile::Original).await.unwrap();
    assert_eq!(kind(download.bytes().await), Some(ErrorKind::Incomplete));
}

#[tokio::test]
async fn saving() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", &file(100_000));
    let folder = TempDir::new().unwrap();
    let path = folder.path().join("IMG_0001.HEIC");
    let download = async || personal.download(&id("IMG_0001.HEIC"), PhotoFile::Original).await.unwrap();

    download().await.save_new(&path).await.unwrap();
    assert!(std::fs::read(&path).unwrap() == file(100_000));
    std::fs::write(&path, "somebody else's").unwrap();
    assert_eq!(kind(download().await.save_new(&path).await), Some(ErrorKind::AlreadyExists));
    assert_eq!(std::fs::read(&path).unwrap(), b"somebody else's");
    let (so_far, reports) = std::sync::mpsc::channel();
    download().await.on_progress(move |bytes| so_far.send(bytes).unwrap()).save(&path).await.unwrap();
    assert!(std::fs::read(&path).unwrap() == file(100_000));
    let reports: Vec<_> = reports.iter().collect();
    assert!(reports.is_sorted() && reports.last() == Some(&100_000), "{reports:?}");

    let error = download().await.save(folder.path().join("nowhere/x")).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Io);
    assert_eq!(names_in(&folder), ["IMG_0001.HEIC"]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode();
        let ordinary = folder.path().join("ordinary");
        std::fs::write(&ordinary, "").unwrap();
        assert_eq!(mode(&path), mode(&ordinary));
    }
    fake.assert_no_complaints();
}

/// Another program creates the file during the download.
#[tokio::test]
async fn a_name_that_is_taken_meanwhile() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", &file(100_000));
    fake.state().switches.download_fault = Some(DownloadFault::Slow(20));
    let folder = TempDir::new().unwrap();
    let path = folder.path().join("IMG_0001.HEIC");
    let download = personal.download(&id("IMG_0001.HEIC"), PhotoFile::Original).await.unwrap();
    let take = async {
        while names_in(&folder).is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        std::fs::write(&path, "somebody else's").unwrap();
    };
    let (result, ()) = tokio::join!(download.save_new(&path), take);
    assert_eq!(kind(result), Some(ErrorKind::AlreadyExists));
    assert_eq!(std::fs::read(&path).unwrap(), b"somebody else's");
    assert_eq!(names_in(&folder), ["IMG_0001.HEIC"]);
}

#[tokio::test]
async fn a_download_that_is_dropped() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", &file(100_000));
    fake.state().switches.download_fault = Some(DownloadFault::Stalls);
    let folder = TempDir::new().unwrap();
    let path = folder.path().join("IMG_0001.HEIC");
    let download = personal.download(&PhotoId::new("x", "m-IMG_0001.HEIC"), PhotoFile::Original).await.unwrap();
    let save = tokio::spawn(download.save(path));
    while names_in(&folder).is_empty() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    save.abort();
    assert!(save.await.unwrap_err().is_cancelled());
    assert!(names_in(&folder).is_empty(), "nothing is left over");
}

/// The file has arrived, so only the later request is repeated.
#[tokio::test]
async fn a_refresh_in_the_middle_of_an_upload_is_tried_again() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    fake.fail_next("putAsset", 1, 421, json!({}));
    fake.fail_next("validate", 1, 503, json!({}));
    let _ = personal.upload(Upload::new("A.JPG", FileBody::from_bytes("a photo"))).await.unwrap();
    assert_eq!((fake.photos(PERSONAL).len(), fake.count("bytes"), fake.count("putAsset")), (1, 1, 2));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn two_uploads_of_one_file_at_once() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let upload = || personal.upload(Upload::new("A.JPG", FileBody::from_bytes("a photo")));
    let (one, two) = tokio::join!(upload(), upload());
    assert_eq!(one.unwrap().photo_id(), two.unwrap().photo_id());
    assert_eq!(fake.photos(PERSONAL).len(), 1);
    fake.assert_no_complaints();
}
