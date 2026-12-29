//! Runs the examples.

#![allow(clippy::duplicate_mod, reason = "each example has its own copy of what they share")]

#[allow(dead_code, reason = "this needs only some of it")]
#[path = "it/common.rs"]
mod common;
#[allow(dead_code, reason = "it is a program")]
#[path = "../examples/mirror.rs"]
mod mirror;
#[allow(dead_code, reason = "it is a program")]
#[path = "../examples/upload.rs"]
mod upload;

use std::path::Path;

use fake_icloud::{PERSONAL, PhotoFile, SHARED};
use pileus::photos::{FileBody, RawUpload};
use serde_json::json;
use tempfile::tempdir;

use common::{id, libraries, start};
use mirror::mirror;
use upload::upload;

fn raw() -> RawUpload {
    RawUpload::new("com.adobe.raw-image", 6000, 4000, FileBody::from_bytes("a raw"))
}

/// The visible files in a folder.
fn names(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.retain(|name| !name.starts_with('.'));
    names.sort();
    names
}

#[tokio::test]
async fn a_mirror_follows_what_is_new() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let folder = tempdir().unwrap();
    for n in 1..=7 {
        fake.put_photo(PERSONAL, &format!("A{n}.JPG"), format!("photo {n}").as_bytes());
    }
    mirror(&icloud, folder.path()).await.unwrap();
    assert_eq!(names(folder.path()).len(), 7);

    // Attaching a RAW only changes the master. The missing files of another photo must not end the run.
    fake.change_record(PERSONAL, "A5.JPG", &serde_json::Map::new());
    fake.remove_record(PERSONAL, "m-A5.JPG");
    personal.attach_raw(&id("A3.JPG"), raw()).await.unwrap();
    let fetched = fake.count("download");
    mirror(&icloud, folder.path()).await.unwrap();
    assert_eq!(names(folder.path()).iter().filter(|name| *name == "A3.JPG A3.dng").count(), 1);
    assert_eq!(fake.count("download"), fetched + 1);

    fake.expire_sync_tokens();
    mirror(&icloud, folder.path()).await.unwrap();
    assert_eq!((names(folder.path()).len(), fake.count("download")), (8, fetched + 1));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_mirror_does_not_ask_forever() {
    let (fake, icloud) = start().await;
    let folder = tempdir().unwrap();
    for n in 1..=7 {
        fake.put_photo(PERSONAL, &format!("A{n}"), format!("photo {n}").as_bytes());
    }
    mirror(&icloud, folder.path()).await.unwrap();
    // Refuse the token of the second page every time.
    let first = json!({ "zones": [{ "records": [], "syncToken": "t", "moreComing": true }] });
    fake.fail_next("changes/zone", 1, 400, json!({ "reason": "no" }));
    fake.fail_next("changes/zone", 1, 200, first);
    fake.fail_next("changes/zone", 1, 400, json!({ "reason": "no" }));
    let before = fake.count("changes/zone");
    assert!(mirror(&icloud, folder.path()).await.is_err());
    assert_eq!(fake.count("changes/zone"), before + 3);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "a whole path has at most 260 characters there")]
async fn a_long_name_does_not_end_a_mirror() {
    let (fake, icloud) = start().await;
    let folder = tempdir().unwrap();
    fake.put_photo(PERSONAL, "2C1F4A5E-0000-4000-8000-000000000001", b"a photo");
    let long = json!({ "filenameEnc": { "value": format!("{}.jpg", "x".repeat(251)), "type": "STRING" } });
    fake.change_record(PERSONAL, "m-2C1F4A5E-0000-4000-8000-000000000001", long.as_object().unwrap());
    mirror(&icloud, folder.path()).await.unwrap();
    assert!(names(folder.path())[0].ends_with("xx.jpg"));
}

#[tokio::test]
async fn an_upload_with_its_raw_can_be_repeated() {
    let (fake, icloud) = start().await;
    let folder = tempdir().unwrap();
    let picture = folder.path().join("IMG_0001.JPG");
    std::fs::write(&picture, b"a photo").unwrap();
    for _ in 0..2 {
        upload(&icloud, &picture, raw()).await.unwrap();
        let photos = fake.photos(SHARED);
        assert_eq!((photos.len(), fake.photos(PERSONAL).len()), (1, 0));
        assert_eq!(fake.file(SHARED, &photos[0], PhotoFile::Raw).as_deref(), Some(b"a raw".as_slice()));
    }
    fake.assert_no_complaints();
}

/// A stored note would keep later runs from uploading the file again.
#[tokio::test]
async fn an_upload_that_apple_made_no_photo_of() {
    let (fake, icloud) = start().await;
    let folder = tempdir().unwrap();
    let picture = folder.path().join("IMG_0001.JPG");
    std::fs::write(&picture, b"a photo").unwrap();
    fake.state().switches.processing_error = Some(5);
    assert!(upload(&icloud, &picture, raw()).await.is_err());
    assert_eq!(names(folder.path()), ["IMG_0001.JPG"]);
    fake.state().switches.processing_error = None;
    upload(&icloud, &picture, raw()).await.unwrap();
    assert_eq!((names(folder.path()).len(), fake.photos(SHARED).len()), (2, 1));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn an_upload_of_a_photo_that_somebody_shared_already() {
    let (fake, icloud) = start().await;
    let folder = tempdir().unwrap();
    let picture = folder.path().join("IMG_0001.JPG");
    std::fs::write(&picture, b"a photo").unwrap();
    fake.put_photo(PERSONAL, "IMG_0001.JPG", b"a photo");
    fake.move_photo(PERSONAL, SHARED, "IMG_0001.JPG");
    std::fs::write(folder.path().join("IMG_0001.photo"), "IMG_0001.JPG\nm-IMG_0001.JPG\n").unwrap();
    upload(&icloud, &picture, raw()).await.unwrap();
    assert_eq!(fake.file(SHARED, "IMG_0001.JPG", PhotoFile::Raw).as_deref(), Some(b"a raw".as_slice()));
    fake.assert_no_complaints();
}
