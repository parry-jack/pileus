use std::collections::HashSet;

use fake_icloud::{FakeICloud, OWNER, PERSONAL, SHARED, SharedLibrary};
use pileus::photos::{
    Change, ChangePage, Fingerprint, Library, LibraryKind, Location, Photo, PhotoFile, PhotoId, SyncToken,
};
use pileus::{ErrorKind, RetryPolicy};
use serde_json::{Value, json};

use crate::common::{builder, id, kind, libraries, sign_in_with, start};

/// All changes since a token, and the next token.
async fn follow(library: &Library, since: Option<SyncToken>) -> (Vec<Change>, SyncToken) {
    let (mut changes, mut token) = (Vec::new(), since);
    loop {
        let page: ChangePage = library.changes(token.as_ref()).await.unwrap();
        changes.extend(page.changes);
        if !page.has_more {
            return (changes, page.next_token);
        }
        token = Some(page.next_token);
    }
}

fn change_fields(fake: &FakeICloud, library: &str, name: &str, fields: Value) {
    fake.change_record(library, name, fields.as_object().unwrap());
}

#[tokio::test]
async fn both_libraries() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    assert_eq!((personal.kind(), personal.id(), personal.is_owner()), (LibraryKind::Personal, PERSONAL, true));
    assert_eq!((shared.kind(), shared.id(), shared.is_owner()), (LibraryKind::Shared, SHARED, true));
    let photos = icloud.photos();
    assert_eq!(photos.personal_library().await.unwrap(), personal);
    assert_eq!(photos.shared_library().await.unwrap().as_ref(), Some(&shared));
    assert_eq!(HashSet::from([personal.clone(), shared.clone(), personal.clone()]).len(), 2);

    fake.state().switches.shared_library = SharedLibrary::Joined;
    let joined = photos.shared_library().await.unwrap().unwrap();
    assert!(!joined.is_owner());
    assert_ne!(joined, shared, "it belongs to another account");
    fake.put_photo(SHARED, "IMG_0001.HEIC", b"a photo");
    assert!(joined.photo(&id("IMG_0001.HEIC")).await.unwrap().is_some());

    fake.state().switches.shared_library = SharedLibrary::None;
    assert_eq!(photos.libraries().await.unwrap(), [personal]);
    assert_eq!(photos.shared_library().await.unwrap(), None);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn an_account_without_photos() {
    let (fake, icloud) = start().await;
    fake.state().switches.no_libraries = true;
    assert_eq!(icloud.photos().libraries().await.unwrap(), []);
    assert_eq!(kind(icloud.photos().personal_library().await), Some(ErrorKind::ServiceClosed));

    fake.state().switches.missing_services.insert("ckdatabasews".into());
    icloud.refresh().await.unwrap();
    assert_eq!(kind(icloud.photos().libraries().await), Some(ErrorKind::ServiceClosed));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn debug_of_a_library_shows_its_kind() {
    let (fake, icloud) = start().await;
    let (_, shared) = libraries(&icloud).await;
    assert_eq!(format!("{shared:?}"), "Library { kind: Shared, .. }");
    assert!(!format!("{icloud:?} {shared:?} {:?}", icloud.photos()).contains(OWNER));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn following_a_library() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    for n in 1..=8 {
        fake.put_photo(SHARED, &format!("IMG_000{n}.HEIC"), b"a photo");
    }
    change_fields(&fake, SHARED, "IMG_0002.HEIC", json!({ "isFavorite": { "value": 1 } }));

    let (changes, token) = follow(&shared, None).await;
    assert!(fake.count("changes/zone") > 2, "it takes several pages");
    let masters: Vec<_> =
        changes.iter().filter_map(|c| if let Change::Master(m) = c { Some(m) } else { None }).collect();
    assert_eq!(masters.len(), 8);
    let original = masters[0].original.as_ref().unwrap();
    assert_eq!(masters[0].filename.as_deref(), Some("IMG_0001.HEIC"));
    assert_eq!((original.size, original.fingerprint), (7, Some(Fingerprint::of(b"a photo"))));
    assert_eq!((original.type_id.as_deref(), original.dimensions), (Some("public.heic"), Some((6000, 4000))));
    let favorites = changes.iter().filter(|c| matches!(c, Change::Asset(a) if a.is_favorite && !a.is_deleted));
    assert_eq!(favorites.count(), 1);

    let (nothing, token) = follow(&shared, Some(token)).await;
    assert_eq!(nothing, []);

    // Restore the token as a restarted program would.
    let token = SyncToken::from(token.as_str());
    let trash = shared.delete(&[id("IMG_0003.HEIC")]).await;
    trash.into_result().unwrap();
    fake.remove_record(SHARED, "IMG_0004.HEIC");
    let (changes, _) = follow(&shared, Some(token)).await;
    let deleted = |c: &Change| matches!(c, Change::Asset(a) if a.is_deleted && a.id == id("IMG_0003.HEIC"));
    assert_eq!(changes.iter().filter(|c| deleted(c)).count(), 1);
    assert!(changes.iter().any(|c| matches!(c, Change::Removed { record_id, .. } if record_id == "IMG_0004.HEIC")));

    // A photo moved out of the personal library is reported as removed.
    fake.put_photo(PERSONAL, "IMG_0009.HEIC", b"another photo");
    fake.move_photo(PERSONAL, SHARED, "IMG_0009.HEIC");
    let (changes, _) = follow(&personal, None).await;
    assert!(changes.iter().all(|c| matches!(c, Change::Removed { .. })), "{changes:?}");
    fake.assert_no_complaints();
}

#[tokio::test]
async fn photos_without_a_date_and_names_in_plain_text() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    fake.state().switches.plain_file_names = true;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", b"a photo");
    change_fields(&fake, PERSONAL, "IMG_0001.HEIC", json!({ "assetDate": null }));
    let photo = personal.photo(&id("IMG_0001.HEIC")).await.unwrap().unwrap();
    assert_eq!((photo.captured_at, photo.filename.as_deref()), (None, Some("IMG_0001.HEIC")));
    assert!(photo.added_at.is_some());
    let (changes, _) = follow(&personal, None).await;
    assert_eq!(changes.iter().filter(|c| matches!(c, Change::Asset(_))).count(), 1);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn captions_and_locations_in_the_changes() {
    let (fake, icloud) = start().await;
    let (_, shared) = libraries(&icloud).await;
    fake.put_photo(SHARED, "IMG_0001.HEIC", b"a photo");
    let (_, token) = follow(&shared, None).await;
    fake.set_caption(SHARED, "IMG_0001.HEIC", "On the beach");
    fake.set_location(SHARED, "IMG_0001.HEIC", Some((-33.8568, 151.2153)));
    let details = |changes: Vec<Change>| match <[Change; 1]>::try_from(changes).unwrap() {
        [Change::Asset(asset)] => (asset.caption, asset.location),
        other => panic!("not an asset: {other:?}"),
    };
    let (changes, token) = follow(&shared, Some(token)).await;
    let location = Location::new(-33.8568, 151.2153).unwrap();
    assert_eq!(details(changes), (Some("On the beach".to_owned()), Some(location)));

    fake.set_caption(SHARED, "IMG_0001.HEIC", "");
    fake.set_location(SHARED, "IMG_0001.HEIC", None);
    let (changes, _) = follow(&shared, Some(token)).await;
    assert_eq!(details(changes), (None, None));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn names_that_lead_somewhere_else() {
    let (fake, icloud) = start().await;
    let (_, shared) = libraries(&icloud).await;
    fake.put_photo(SHARED, "IMG_0001.HEIC", b"a photo");
    let name = json!({ "filenameEnc": { "value": "../../.ssh/authorized_keys", "type": "STRING" } });
    change_fields(&fake, SHARED, "m-IMG_0001.HEIC", name);
    let master = json!({ "recordName": "m-IMG_0001.HEIC" });
    for record_id in ["../../.bashrc", "..", "a\\b"] {
        let fields = json!({ "masterRef": { "value": master, "type": "REFERENCE" } });
        fake.put_record(SHARED, &json!({ "recordName": record_id, "recordType": "CPLAsset", "fields": fields }));
    }
    let (changes, _) = follow(&shared, None).await;
    let unreadable = changes.iter().filter(|c| matches!(c, Change::Unreadable { .. })).count();
    assert_eq!(unreadable, 3);
    let photo = shared.photo(&id("IMG_0001.HEIC")).await.unwrap().unwrap();
    assert_eq!(photo.filename.as_deref(), Some("authorized_keys"));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_photo_and_its_files() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let photo_id = id("IMG_0001.HEIC");
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", b"a photo");
    let files = [
        (PhotoFile::Raw, fake_icloud::PhotoFile::Raw, b"raw".as_slice()),
        (PhotoFile::LiveVideo, fake_icloud::PhotoFile::LiveVideo, b"live"),
        (PhotoFile::Edited, fake_icloud::PhotoFile::Edited, b"edited"),
        (PhotoFile::EditedVideo, fake_icloud::PhotoFile::EditedVideo, b"edited video"),
    ];
    let photo = personal.photo(&photo_id).await.unwrap().unwrap();
    assert!(!photo.is_edited);
    for (file, theirs, bytes) in files {
        assert_eq!(photo.file(file), None);
        assert_eq!(kind(personal.download(&photo_id, file).await), Some(ErrorKind::NotFound), "{file:?}");
        fake.put_file(PERSONAL, "IMG_0001.HEIC", theirs, bytes);
    }
    let photo: Photo = personal.photo(&photo_id).await.unwrap().unwrap();
    assert!(photo.is_edited && !photo.is_favorite && !photo.is_hidden);
    for (file, _, bytes) in files.into_iter().chain([(PhotoFile::Original, files[0].1, b"a photo".as_slice())]) {
        let info = photo.file(file).unwrap();
        assert_eq!((info.size, info.fingerprint), (bytes.len() as u64, Some(Fingerprint::of(bytes))), "{file:?}");
        let download = personal.download(&photo_id, file).await.unwrap();
        assert_eq!(download.info(), info);
        assert_eq!(download.bytes().await.unwrap(), bytes);
    }

    assert_eq!(shared.photo(&photo_id).await.unwrap(), None);
    fake.move_photo(PERSONAL, SHARED, "IMG_0001.HEIC");
    assert_eq!(personal.photo(&photo_id).await.unwrap(), None);
    assert!(shared.photo(&photo_id).await.unwrap().is_some());
    shared.delete(std::slice::from_ref(&photo_id)).await.into_result().unwrap();
    assert_eq!(shared.photo(&photo_id).await.unwrap(), None, "it is in Recently Deleted");
    fake.assert_no_complaints();
}

#[tokio::test]
async fn more_photos_than_fit_into_one_request() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let mut ids: Vec<_> = (0..250).map(|n| id(&format!("IMG_{n:04}.HEIC"))).collect();
    for id in &ids[..240] {
        fake.put_photo(PERSONAL, id.asset_id(), id.asset_id().as_bytes());
    }
    ids.push(ids[0].clone());
    let photos = personal.photos(&ids).await.unwrap();
    assert_eq!(photos.len(), 240);
    assert!(photos.iter().all(|(id, photo)| photo.id == *id && photo.filename.as_deref() == Some(id.asset_id())));
    assert_eq!(fake.count("records/lookup"), 3);
    assert!(personal.photos(&[]).await.unwrap().is_empty());
    assert_eq!(fake.count("records/lookup"), 3, "nothing is asked for");
    fake.assert_no_complaints();
}

#[tokio::test]
async fn what_only_reads_is_tried_again() {
    let (fake, icloud) = start().await;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", b"a photo");
    let (personal, _) = libraries(&icloud).await;
    let photo_id = id("IMG_0001.HEIC");

    for (status, body) in [(500, json!({})), (429, json!({})), (200, json!({ "serverErrorCode": "THROTTLED" }))] {
        for operation in ["zones/list", "changes/zone", "records/lookup", "download"] {
            if operation == "download" && status == 200 {
                continue;
            }
            fake.fail_next(operation, 2, status, body.clone());
        }
        icloud.photos().personal_library().await.unwrap();
        personal.changes(None).await.unwrap();
        personal.photo(&photo_id).await.unwrap().unwrap();
        let download = personal.download(&photo_id, PhotoFile::Original).await.unwrap();
        assert_eq!(download.bytes().await.unwrap(), "a photo");
    }
    for operation in ["zones/list", "changes/zone", "records/lookup", "download"] {
        fake.lose_next(operation, 1);
    }
    icloud.photos().personal_library().await.unwrap();
    personal.changes(None).await.unwrap();
    let _ = personal.download(&photo_id, PhotoFile::Original).await.unwrap();
    fake.assert_no_complaints();
}

#[tokio::test]
async fn tries_are_counted() {
    let (fake, icloud) = start().await;
    fake.fail_next("zones/list", 9, 503, json!({}));
    let error = icloud.photos().personal_library().await.unwrap_err();
    assert_eq!((error.kind(), error.status(), fake.count("zones/list")), (ErrorKind::Busy, Some(503), 3));

    let fake = FakeICloud::start().await;
    let icloud = sign_in_with(builder(&fake).retry_policy(RetryPolicy::none())).await;
    fake.fail_next("zones/list", 1, 400, json!({ "reason": "no" }));
    let error = icloud.photos().personal_library().await.unwrap_err();
    assert_eq!(error.to_string(), "cannot list the libraries: Apple refused (status 400): no");
    fake.fail_next_with_headers("zones/list", 1, 429, &[("Retry-After", "17")], json!({}));
    let error = icloud.photos().personal_library().await.unwrap_err();
    assert_eq!((error.retry_after().unwrap().as_secs(), fake.count("zones/list")), (17, 2));
}

#[tokio::test]
async fn an_error_for_one_record_is_tried_again_too() {
    let (fake, icloud) = start().await;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", b"a photo");
    let (personal, _) = libraries(&icloud).await;
    let busy = json!({ "records": [{ "recordName": "IMG_0001.HEIC", "serverErrorCode": "TRY_AGAIN_LATER" }] });
    fake.fail_next("records/lookup", 2, 200, busy.clone());
    assert!(personal.photo(&id("IMG_0001.HEIC")).await.unwrap().is_some());
    fake.fail_next("records/lookup", 3, 200, busy);
    assert_eq!(kind(personal.photo(&id("IMG_0001.HEIC")).await), Some(ErrorKind::Busy));
    let busy = json!({ "zones": [{ "serverErrorCode": "ZONE_BUSY" }] });
    fake.fail_next("changes/zone", 2, 200, busy);
    personal.changes(None).await.unwrap();
}

#[tokio::test]
async fn a_sync_token_that_apple_forgot() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let token = personal.changes(None).await.unwrap().next_token;
    personal.changes(Some(&token)).await.unwrap();
    fake.expire_sync_tokens();
    let before = fake.count("changes/zone");
    let refused = async |token: &SyncToken| {
        let error = personal.changes(Some(token)).await.unwrap_err();
        assert_eq!((error.kind(), error.is_transient()), (ErrorKind::SyncTokenExpired, false));
    };
    refused(&token).await;
    assert_eq!(fake.count("changes/zone"), before + 1, "Apple says to try again, which would not help");
    refused(&"no token".into()).await;
    fake.fail_next("changes/zone", 1, 400, json!({ "serverErrorCode": "BAD_REQUEST" }));
    refused(&token).await;
    // Without a token, the same error means something else.
    let old =
        json!({ "serverErrorCode": "TRY_AGAIN_LATER", "reason": "client knowledge differs from server knowledge" });
    fake.fail_next("changes/zone", 1, 200, json!({ "zones": [old] }));
    assert_eq!(kind(personal.changes(None).await), Some(ErrorKind::UnexpectedAnswer));
    fake.fail_next("changes/zone", 1, 400, json!({ "serverErrorCode": "BAD_REQUEST" }));
    assert_eq!(kind(personal.changes(None).await), Some(ErrorKind::Refused));
    fake.fail_next("changes/zone", 1, 404, json!({ "serverErrorCode": "ZONE_NOT_FOUND" }));
    assert_eq!(kind(personal.changes(Some(&"x".into())).await), Some(ErrorKind::NotFound));
}

/// Programs may delete their copy of a removed photo, so no other problem may look like a removal.
#[tokio::test]
async fn only_what_is_gone_looks_gone() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    for name in ["A", "B", "C"] {
        fake.put_photo(PERSONAL, name, name.as_bytes());
    }
    // The photo is returned without files, and doesn't affect others.
    fake.remove_record(PERSONAL, "m-A");
    let photos = personal.photos(&[id("A"), id("C")]).await.unwrap();
    assert_eq!((photos.len(), &photos[&id("A")].original, &photos[&id("A")].filename), (2, &None, &None));
    assert!(photos[&id("C")].original.is_some());
    assert_eq!(kind(personal.download(&id("A"), PhotoFile::Original).await), Some(ErrorKind::NotFound));
    assert_eq!(kind(personal.copy_raw(&id("A"), &id("C")).await), Some(ErrorKind::NotFound));

    let mixed = PhotoId::new("B", "m-C");
    assert_eq!(kind(personal.photo(&mixed).await), Some(ErrorKind::UnexpectedAnswer));
    assert_eq!(kind(personal.photos(&[id("B"), mixed]).await), Some(ErrorKind::UnexpectedAnswer));

    let gone = |name: &str| json!({ "recordName": name, "serverErrorCode": "ZONE_NOT_FOUND" });
    fake.fail_next("records/lookup", 1, 200, json!({ "records": [gone("B"), gone("m-B")] }));
    assert_eq!(kind(personal.photos(&[id("B")]).await), Some(ErrorKind::NotFound));

    change_fields(&fake, PERSONAL, "m-B", json!({ "resOriginalRes": { "value": { "size": 7 } } }));
    let result = personal.download(&id("B"), PhotoFile::Original).await;
    assert_eq!(kind(result), Some(ErrorKind::UnexpectedAnswer), "it is listed, but has no address");
    assert_eq!(kind(personal.download(&id("B"), PhotoFile::Raw).await), Some(ErrorKind::NotFound));

    fake.remove_record(PERSONAL, "B");
    assert_eq!(personal.photo(&id("B")).await.unwrap(), None);
    fake.assert_no_complaints();
}

/// Reading such a page would never end.
#[tokio::test]
async fn a_page_that_leads_to_itself() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let page = |has_more: bool| json!({ "zones": [{ "records": [], "syncToken": "t", "moreComing": has_more }] });
    fake.fail_next("changes/zone", 1, 200, page(true));
    assert_eq!(kind(personal.changes(Some(&"t".into())).await), Some(ErrorKind::UnexpectedAnswer));
    fake.fail_next("changes/zone", 1, 200, page(false));
    assert!(!personal.changes(Some(&"t".into())).await.unwrap().has_more);
}

/// Apple can return a record of which only the name is left.
#[tokio::test]
async fn a_photo_of_which_only_the_name_is_left() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let left = |name: &str| json!({ "recordName": name, "deleted": true });
    fake.fail_next("records/lookup", 1, 200, json!({ "records": [left("A"), left("m-A")] }));
    assert!(personal.photo(&id("A")).await.unwrap().is_none());
}

/// `fake-icloud` has its own list.
#[tokio::test]
async fn the_types_of_raw_files() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    for extension in ["arw", "cr2", "cr3", "crw", "dng", "nef", "nrw", "orf", "pef", "raf", "rw2"] {
        let name = format!("IMG_0001.{}", extension.to_uppercase());
        fake.put_photo(PERSONAL, &name, b"a RAW");
        let original = personal.photo(&id(&name)).await.unwrap().unwrap().original.unwrap();
        assert_eq!(original.type_id.as_deref(), pileus::photos::raw_type_id(extension), "{extension}");
        assert_eq!(original.extension(), Some(extension));
    }
}

#[test]
fn a_stored_token() {
    let token = SyncToken::from("AQAAAAAAAAAB");
    assert_eq!(SyncToken::from(token.as_str()), token);
}
