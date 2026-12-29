use std::time::Duration;

use fake_icloud::{FakeICloud, PERSONAL, SHARED};
use futures_util::future::join_all;
use pileus::photos::{AlbumId, BatchOutcome, FileBody, Location, PhotoId, RawUpload, Upload};
use pileus::{Error, ErrorKind};
use serde_json::json;

use crate::common::{builder, id, libraries, sign_in_with, start};

fn kinds(outcome: &BatchOutcome) -> Vec<Option<ErrorKind>> {
    outcome.iter().map(|(_, result)| result.as_ref().err().map(Error::kind)).collect()
}

/// Adds photos to the personal library.
fn put_photos(fake: &FakeICloud, count: usize) -> Vec<PhotoId> {
    let ids: Vec<_> = (0..count).map(|n| id(&format!("IMG_{n:04}.HEIC"))).collect();
    for id in &ids {
        fake.put_photo(PERSONAL, id.asset_id(), id.asset_id().as_bytes());
    }
    ids
}

/// Whether a flag of a photo is set on the server.
fn is_set(fake: &FakeICloud, library: &str, id: &PhotoId, field: &str) -> bool {
    fake.record(library, id.asset_id()).unwrap()["fields"][field]["value"] == 1
}

#[tokio::test]
async fn favorites() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let ids = put_photos(&fake, 3);
    personal.set_favorite(&ids[..2], true).await.into_result().unwrap();
    assert!(is_set(&fake, PERSONAL, &ids[1], "isFavorite") && !is_set(&fake, PERSONAL, &ids[2], "isFavorite"));
    assert_eq!(fake.count("records/modify"), 1);

    personal.set_favorite(&ids[..2], true).await.into_result().unwrap();
    assert_eq!(fake.count("records/modify"), 1, "it is already a favorite");
    personal.set_favorite(&ids, false).await.into_result().unwrap();
    assert_eq!(fake.count("records/modify"), 2);
    assert!(!is_set(&fake, PERSONAL, &ids[1], "isFavorite"));

    let nothing = personal.set_favorite(&[], true).await;
    assert_eq!(nothing.iter().count(), 0);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn captions() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let ids = put_photos(&fake, 4);
    fake.set_caption(PERSONAL, ids[1].asset_id(), "Käfer");
    fake.set_caption(PERSONAL, ids[2].asset_id(), "a mistake");
    let captions: Vec<_> = ["On the beach\n🏖", "Käfer", "", ""]
        .into_iter()
        .zip(&ids)
        .map(|(caption, id)| (id.clone(), caption.to_owned()))
        .collect();
    personal.set_captions(&captions).await.into_result().unwrap();
    let there = |id: &PhotoId| fake.caption(PERSONAL, id.asset_id());
    assert_eq!(there(&ids[0]).as_deref(), Some("On the beach\n🏖"));
    assert_eq!((there(&ids[1]).as_deref(), there(&ids[2]), there(&ids[3])), (Some("Käfer"), None, None));
    let photos = personal.photos(&ids).await.unwrap();
    assert_eq!(photos[&ids[0]].caption.as_deref(), Some("On the beach\n🏖"));
    assert_eq!(photos[&ids[2]].caption, None);

    // Only the first and the third needed a change.
    let tag = |id: &PhotoId| fake.record(PERSONAL, id.asset_id()).unwrap()["recordChangeTag"].clone();
    let tags: Vec<_> = ids.iter().map(tag).collect();
    personal.set_captions(&captions).await.into_result().unwrap();
    assert_eq!((fake.count("records/modify"), ids.iter().map(tag).collect::<Vec<_>>()), (1, tags));

    // The last one counts.
    let twice = [(ids[3].clone(), "one".to_owned()), (ids[3].clone(), "two".to_owned())];
    assert_eq!(kinds(&personal.set_captions(&twice).await), [None, None]);
    assert_eq!(there(&ids[3]).as_deref(), Some("two"));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn locations() {
    let (fake, icloud) = start().await;
    let (_, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 4);
    for id in &ids[..3] {
        fake.move_photo(PERSONAL, SHARED, id.asset_id());
    }
    fake.set_location(SHARED, ids[1].asset_id(), Some((10.0, 20.0)));
    let (sydney, quito) = (Location::new(-33.8568, 151.2153).unwrap(), Location::new(-0.22, -78.51).unwrap());
    let locations =
        [(ids[0].clone(), Some(sydney)), (ids[1].clone(), None), (ids[2].clone(), None), (ids[3].clone(), Some(quito))];
    let outcome = shared.set_locations(&locations).await;
    assert_eq!(kinds(&outcome), [None, None, None, Some(ErrorKind::NotFound)]);
    let there = |id: &PhotoId| fake.location(SHARED, id.asset_id());
    assert_eq!((there(&ids[0]), there(&ids[1]), there(&ids[2])), (Some((-33.8568, 151.2153)), None, None));
    let photos = shared.photos(&ids).await.unwrap();
    assert_eq!((photos[&ids[0]].location, photos[&ids[1]].location), (Some(sydney), None));

    let _ = shared.set_locations(&locations).await;
    assert_eq!(fake.count("records/modify"), 1, "they are there already");
    shared.set_locations(&[(ids[0].clone(), Some(quito))]).await.into_result().unwrap();
    assert_eq!(there(&ids[0]), Some((-0.22, -78.51)));

    // What cannot be read can be replaced and removed.
    let damaged = json!({ "locationEnc": { "value": "AAAA" }, "extendedDescEnc": { "value": "//79" } });
    fake.change_record(SHARED, ids[0].asset_id(), damaged.as_object().unwrap());
    let photo = shared.photo(&ids[0]).await.unwrap().unwrap();
    assert_eq!((photo.location, photo.caption), (None, None));
    shared.set_locations(&[(ids[0].clone(), None)]).await.into_result().unwrap();
    shared.set_captions(&[(ids[0].clone(), String::new())]).await.into_result().unwrap();
    let record = fake.record(SHARED, ids[0].asset_id()).unwrap();
    assert_eq!(
        (&record["fields"]["locationEnc"], &record["fields"]["extendedDescEnc"]["value"]),
        (&json!(null), &json!(""))
    );
    fake.assert_no_complaints();
}

/// Each photo keeps its own value across several requests and after a conflict.
#[tokio::test]
async fn many_captions() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let ids = put_photos(&fake, 150);
    fake.state().switches.stale_lookups = 1;
    let captions: Vec<_> = ids.iter().map(|id| (id.clone(), format!("caption of {}", id.asset_id()))).collect();
    personal.set_captions(&captions).await.into_result().unwrap();
    assert_eq!(fake.count("records/modify"), 3);
    for (id, caption) in captions {
        assert_eq!(fake.caption(PERSONAL, id.asset_id()), Some(caption));
    }
    fake.assert_no_complaints();
}

#[tokio::test]
async fn photos_that_are_not_here() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 4);
    fake.move_photo(PERSONAL, SHARED, ids[0].asset_id());
    fake.remove_record(PERSONAL, ids[1].asset_id());
    fake.remove_record(PERSONAL, ids[1].master_id());
    let not_found = Some(ErrorKind::NotFound);

    let outcome = personal.set_favorite(&ids, true).await;
    assert_eq!(kinds(&outcome), [not_found, not_found, None, None]);
    let outcome = personal.delete(&ids[..3]).await;
    assert_eq!(kinds(&outcome), [not_found, not_found, None]);
    assert!(is_set(&fake, PERSONAL, &ids[2], "isDeleted"));

    // A photo in Recently Deleted counts as deleted, and is not found by other calls.
    let changes = fake.count("records/modify");
    assert_eq!(kinds(&personal.delete(&ids[2..3]).await), [None]);
    assert_eq!(kinds(&personal.set_favorite(&ids[2..3], true).await), [not_found]);
    assert_eq!(fake.count("records/modify"), changes);
    assert_eq!(kinds(&personal.move_to(&shared, &ids[1..3]).await), [not_found, not_found]);
    fake.assert_no_complaints();
}

/// `ACCESS_DENIED` concerns one photo, not the account.
#[tokio::test]
async fn one_photo_that_nobody_may_change() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 3);
    fake.state().switches.refused_records.insert(ids[1].asset_id().into(), "ACCESS_DENIED".into());
    let denied = [None, Some(ErrorKind::PermissionDenied), None];
    let outcome = personal.set_favorite(&ids, true).await;
    assert_eq!(kinds(&outcome), denied);
    assert_eq!(outcome.failed().map(|(id, _)| id).collect::<Vec<_>>(), [&ids[1]]);
    assert_eq!(kinds(&personal.move_to(&shared, &ids).await), denied);
    assert_eq!(fake.photos(PERSONAL), [ids[1].asset_id()]);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn moving() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 3);
    personal.move_to(&shared, &ids).await.into_result().unwrap();
    assert_eq!((fake.photos(PERSONAL).len(), fake.photos(SHARED).len()), (0, 3));
    assert_eq!(fake.count("sharedlibrary/move"), 1);
    shared.move_to(&personal, &ids[..1]).await.into_result().unwrap();
    assert_eq!(fake.photos(PERSONAL), [ids[0].asset_id()]);

    let outcome = personal.move_to(&personal, &ids).await;
    assert_eq!(kinds(&outcome), [Some(ErrorKind::InvalidInput); 3]);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn what_moved_before_counts_as_moved() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let mut ids = put_photos(&fake, 3);
    fake.move_photo(PERSONAL, SHARED, ids[1].asset_id());
    ids.push(id("nobody"));
    let outcome = personal.move_to(&shared, &ids).await;
    assert_eq!(kinds(&outcome), [None, None, None, Some(ErrorKind::NotFound)]);
    assert_eq!(outcome.succeeded().count(), 3);
    assert_eq!(fake.photos(SHARED).len(), 3);
    assert_eq!(fake.count("sharedlibrary/move"), 2, "one request for all, then one without the refused photo");

    // Repeat a call whose response was lost.
    let ids = [id("IMG_0009.HEIC")];
    fake.put_photo(PERSONAL, "IMG_0009.HEIC", b"a photo");
    fake.lose_next("sharedlibrary/move", 1);
    assert_eq!(kinds(&personal.move_to(&shared, &ids).await), [Some(ErrorKind::Network)]);
    assert_eq!(fake.count("sharedlibrary/move"), 3, "a change whose answer was lost is not repeated");
    assert_eq!(kinds(&personal.move_to(&shared, &ids).await), [None]);
    fake.assert_no_complaints();
}

/// An error in the second request must not hide the result of the first.
#[tokio::test]
async fn an_error_in_the_middle_of_many() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 250);
    fake.state().switches.change_ms = 50;

    let break_the_second = async |operation: &str| {
        let before = fake.count(operation);
        while fake.count(operation) == before {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        fake.lose_next(operation, 1);
    };
    let expected: Vec<_> = (0..250).map(|n| (n >= 100).then_some(ErrorKind::Network)).collect();
    let (outcome, ()) = tokio::join!(personal.move_to(&shared, &ids), break_the_second("sharedlibrary/move"));
    assert_eq!(kinds(&outcome), expected);
    assert_eq!(fake.count("sharedlibrary/move"), 2);
    assert_eq!(kinds(&personal.move_to(&shared, &ids).await), [None; 250]);
    assert_eq!(fake.count("sharedlibrary/move"), 5, "those that moved before do not go one by one");

    let (outcome, ()) = tokio::join!(shared.set_favorite(&ids, true), break_the_second("records/modify"));
    assert_eq!(kinds(&outcome), expected);
    assert!(outcome.iter().map(|(id, _)| id).eq(&ids), "in the order asked for");
    shared.set_favorite(&ids, true).await.into_result().unwrap();
    assert_eq!(fake.count("records/modify"), 2 + 1, "the lost one was made all the same");
    fake.assert_no_complaints();
}

/// A temporary error for the whole request must not count as a refusal of each photo.
#[tokio::test]
async fn a_batch_that_has_to_wait() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 5);
    let busy = json!({ "batchError": { "serverErrorCode": "TRY_AGAIN_LATER" } });
    fake.fail_next("sharedlibrary/move", 1, 200, busy.clone());
    fake.fail_next("sharedlibrary/move", 1, 500, json!({}));
    assert_eq!(kinds(&personal.move_to(&shared, &ids[..4]).await), [None; 4]);
    assert_eq!(fake.count("sharedlibrary/move"), 3);

    fake.fail_next("sharedlibrary/move", 9, 200, busy);
    let outcome = personal.move_to(&shared, &ids).await;
    assert_eq!(kinds(&outcome), [Some(ErrorKind::Busy); 5]);
    assert!(outcome.failed().all(|(_, error)| error.is_transient()));
    assert_eq!(fake.count("sharedlibrary/move"), 6, "three tries, and none of them one by one");
}

#[tokio::test]
async fn a_batch_that_never_can_move() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 3);
    fake.state().switches.move_refusal = Some(json!({ "message": "no" }));
    let outcome = personal.move_to(&shared, &ids).await;
    assert_eq!(kinds(&outcome), [Some(ErrorKind::Refused); 3]);
    assert_eq!(outcome.into_result().unwrap_err().to_string(), "cannot move photos: Apple refused: no");
    assert_eq!(fake.count("sharedlibrary/move"), 3 + 3, "three times together, and then one by one");

    fake.state().switches.move_refusal = Some(json!({ "serverErrorCode": "ACCESS_DENIED" }));
    assert_eq!(kinds(&personal.move_to(&shared, &ids).await), [Some(ErrorKind::PermissionDenied); 3]);
    assert_eq!(fake.count("sharedlibrary/move"), 6 + 1 + 3, "a photo with an error is not tried again");

    fake.state().switches.move_refusal = Some(json!({ "serverErrorCode": "QUOTA_EXCEEDED" }));
    assert_eq!(kinds(&personal.move_to(&shared, &ids).await), [Some(ErrorKind::StorageFull); 3]);
    assert_eq!(fake.count("sharedlibrary/move"), 11, "full storage applies to every photo");
    fake.assert_no_complaints();
}

/// Apple sometimes refuses a move for a moment without a reason.
#[tokio::test]
async fn refused_for_a_moment() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 5);
    let no_reason = json!({ "batchError": {}, "operations": [] });
    fake.fail_next("sharedlibrary/move", 1, 200, no_reason.clone());
    assert_eq!(kinds(&personal.move_to(&shared, &ids[..4]).await), [None; 4]);
    assert_eq!(fake.count("sharedlibrary/move"), 2, "all of them together again");

    fake.fail_next("sharedlibrary/move", 2, 200, no_reason.clone());
    assert_eq!(kinds(&personal.move_to(&shared, &ids[4..]).await), [None]);
    assert_eq!(fake.count("sharedlibrary/move"), 2 + 3);

    fake.fail_next("sharedlibrary/move", 3, 200, no_reason);
    assert_eq!(kinds(&shared.move_to(&personal, &ids[4..]).await), [Some(ErrorKind::Refused)]);
    assert_eq!(fake.count("sharedlibrary/move"), 5 + 3, "the retries end");
    assert_eq!(fake.photos(SHARED).len(), 5);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn something_else_changes_the_same_records() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let ids = put_photos(&fake, 3);
    fake.state().switches.busy_changes = 1;
    fake.state().switches.stale_lookups = 1;
    personal.set_favorite(&ids, true).await.into_result().unwrap();
    assert_eq!(fake.count("records/lookup"), fake.count("records/modify"), "each try has fresh change tags");

    fake.state().switches.busy_changes = 9;
    let changes = fake.count("records/modify");
    assert_eq!(kinds(&personal.delete(&ids).await), [Some(ErrorKind::Conflict); 3]);
    assert_eq!(fake.count("records/modify"), changes + 3);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn only_what_failed_goes_again() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let ids = put_photos(&fake, 3);
    fake.state().switches.refused_records.insert(ids[1].asset_id().into(), "TRY_AGAIN_LATER".into());
    let outcome = personal.set_favorite(&ids, true).await;
    assert_eq!(kinds(&outcome), [None, Some(ErrorKind::Busy), None]);
    let tag = |id: &PhotoId| fake.record(PERSONAL, id.asset_id()).unwrap()["recordChangeTag"].clone();
    let tags = [tag(&ids[0]), tag(&ids[2])];
    assert_eq!(fake.count("records/modify"), 3);
    fake.state().switches.refused_records.clear();
    assert_eq!(kinds(&personal.set_favorite(&ids, true).await), [None; 3]);
    assert_eq!([tag(&ids[0]), tag(&ids[2])], tags, "the others are unchanged");
    fake.assert_no_complaints();
}

#[tokio::test]
async fn changes_wait_for_each_other() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 12);
    let (favorites, moves) = ids.split_at(6);
    let clone = icloud.clone();
    let (again, _) = libraries(&clone).await;
    let album = icloud.photos().create_album(&AlbumId::random(), "There already").await.unwrap();
    let other = icloud.photos().create_album(&AlbumId::random(), "Not for long").await.unwrap();
    album.add(&ids[..1]).await.unwrap();

    let favorites_set = join_all(favorites.chunks(1).map(|ids| again.set_favorite(ids, true)));
    let moved = join_all(moves.chunks(1).map(|ids| personal.move_to(&shared, ids)));
    let raws =
        join_all(favorites.iter().map(|id| {
            personal.attach_raw(id, RawUpload::new("com.adobe.raw-image", 2, 1, FileBody::from_bytes("a raw")))
        }));
    let uploads =
        join_all((0..3).map(|n| {
            personal.upload(Upload::new(format!("NEW_{n}.JPG"), FileBody::from_bytes(format!("new photo {n}"))))
        }));
    let photos = icloud.photos();
    let albums = async {
        let (created, added, removed, deleted) = tokio::join!(
            async { photos.create_album(&AlbumId::random(), "New").await.map(drop) },
            album.add(favorites),
            other.remove(&ids[..1]),
            other.delete(),
        );
        // The photo may already be gone.
        assert!(matches!(removed.map_err(|error| error.kind()), Ok(()) | Err(ErrorKind::NotFound)));
        album.remove(&ids[..1]).await.unwrap();
        created.and(added).and(deleted)
    };
    let (favorites, moved, raws, uploads, albums) = tokio::join!(favorites_set, moved, raws, uploads, albums);
    assert!(favorites.iter().chain(&moved).all(|outcome| outcome.failed().count() == 0));
    raws.into_iter().chain([albums]).collect::<pileus::Result<()>>().unwrap();
    assert!(uploads.iter().all(Result::is_ok));
    assert_eq!(fake.state().clashes, 0);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_photo_asked_for_twice() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 1);
    let twice = [ids[0].clone(), ids[0].clone()];
    assert_eq!(kinds(&personal.set_favorite(&twice, true).await), [None, None]);
    assert_eq!(kinds(&personal.move_to(&shared, &twice).await), [None, None]);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_photo_does_not_move_without_its_files() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 1);
    let answer = json!({ "operations": [
        { "movedRecord": { "recordName": ids[0].master_id(), "serverErrorCode": "ACCESS_DENIED" } },
        { "movedRecord": { "recordName": ids[0].asset_id(), "recordType": "CPLAsset" } },
    ] });
    fake.fail_next("sharedlibrary/move", 1, 200, answer);
    assert_eq!(kinds(&personal.move_to(&shared, &ids).await), [Some(ErrorKind::PermissionDenied)]);
    fake.assert_no_complaints();
}

fn refused(name: &str, code: &str) -> serde_json::Value {
    json!({ "movedRecord": { "recordName": name, "serverErrorCode": code } })
}

/// A lost connection must not replace the permanent error of an earlier photo.
#[tokio::test]
async fn what_apple_said_before_the_connection_broke() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 2);
    let (never, later) = (refused(ids[0].asset_id(), "ACCESS_DENIED"), refused(ids[1].asset_id(), "TRY_AGAIN_LATER"));
    fake.fail_next("sharedlibrary/move", 1, 200, json!({ "operations": [never, later] }));
    fake.lose_next("sharedlibrary/move", 1);
    let outcome = personal.move_to(&shared, &ids).await;
    assert_eq!(kinds(&outcome), [Some(ErrorKind::PermissionDenied), Some(ErrorKind::Network)]);
}

/// "Busy" from an earlier attempt must not hide the final error, because callers retry it.
#[tokio::test]
async fn the_last_word_counts() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 2);
    let full = json!({ "serverErrorCode": "QUOTA_EXCEEDED" });
    let busy = |id: &PhotoId| json!({ "recordName": id.asset_id(), "serverErrorCode": "TRY_AGAIN_LATER" });
    fake.fail_next("records/modify", 1, 200, json!({ "records": [busy(&ids[0]), busy(&ids[1])] }));
    fake.fail_next("records/modify", 1, 400, full.clone());
    let outcome = personal.set_favorite(&ids, true).await;
    assert_eq!(kinds(&outcome), [Some(ErrorKind::StorageFull); 2]);

    let later = ids.iter().map(|id| refused(id.asset_id(), "TRY_AGAIN_LATER")).collect::<Vec<_>>();
    fake.fail_next("sharedlibrary/move", 1, 200, json!({ "operations": later }));
    fake.fail_next("sharedlibrary/move", 1, 400, full);
    assert_eq!(kinds(&personal.move_to(&shared, &ids).await), [Some(ErrorKind::StorageFull); 2]);
}

/// The change itself hasn't been sent yet, so it is safe to retry.
#[tokio::test]
async fn a_refresh_in_the_middle_of_a_move_is_tried_again() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 1);
    fake.end_sessions();
    fake.lose_next("validate", 1);
    assert_eq!(kinds(&personal.move_to(&shared, &ids).await), [None]);
    assert_eq!(fake.count("sharedlibrary/move"), 2);

    // The number of retries is limited.
    fake.end_sessions();
    fake.fail_next("validate", 9, 503, json!({}));
    let asked = fake.count("validate");
    assert_eq!(kinds(&shared.move_to(&personal, &ids).await), [Some(ErrorKind::Busy)]);
    assert_eq!(fake.count("validate"), asked + 3);
    fake.assert_no_complaints();
}

/// If the response doesn't mention a photo's master, its actual location decides.
#[tokio::test]
async fn a_move_without_a_word_about_the_files() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 2);
    let moved = |id: &PhotoId| json!({ "movedRecord": { "recordName": id.asset_id(), "recordType": "CPLAsset" } });
    fake.move_photo(PERSONAL, SHARED, ids[1].asset_id());
    fake.fail_next("sharedlibrary/move", 1, 200, json!({ "operations": [moved(&ids[0]), moved(&ids[1])] }));
    let outcome = personal.move_to(&shared, &ids).await;
    assert_eq!(kinds(&outcome), [Some(ErrorKind::UnexpectedAnswer), None]);
}

#[tokio::test]
async fn why_a_photo_did_not_move() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let ids = put_photos(&fake, 4);
    let denied = |id: &PhotoId| json!({ "operations": [refused(id.asset_id(), "ACCESS_DENIED")] });

    // The photo's master isn't at the destination yet.
    fake.move_photo(PERSONAL, SHARED, ids[0].asset_id());
    fake.remove_record(SHARED, ids[0].master_id());
    fake.fail_next("sharedlibrary/move", 1, 200, denied(&ids[0]));
    assert_eq!(kinds(&personal.move_to(&shared, &ids[..1]).await), [Some(ErrorKind::PermissionDenied)]);

    // The photo was deleted at the destination.
    fake.move_photo(PERSONAL, SHARED, ids[1].asset_id());
    let deleted = json!({ "isDeleted": { "value": 1 } });
    fake.change_record(SHARED, ids[1].asset_id(), deleted.as_object().unwrap());
    fake.fail_next("sharedlibrary/move", 1, 200, denied(&ids[1]));
    assert_eq!(kinds(&personal.move_to(&shared, &ids[1..2]).await), [Some(ErrorKind::NotFound)]);

    // The location is unknown, so the error is temporary.
    fake.fail_next("sharedlibrary/move", 1, 200, denied(&ids[2]));
    fake.fail_next("records/lookup", 3, 503, json!({}));
    assert_eq!(kinds(&personal.move_to(&shared, &ids[2..3]).await), [Some(ErrorKind::Busy)]);
    fake.assert_no_complaints();
}

/// Library ids are the same in every account.
#[tokio::test]
async fn photos_do_not_move_to_somebody_else() {
    let (fake, icloud) = start().await;
    let (other_fake, _) = start().await;
    other_fake.state().switches.account_id = "43".into();
    let other = sign_in_with(builder(&other_fake)).await;
    let ((personal, shared), (_, foreign)) = (libraries(&icloud).await, libraries(&other).await);
    let ids = put_photos(&fake, 1);
    assert_eq!((foreign.id(), foreign == shared), (shared.id(), false));
    assert_eq!(kinds(&personal.move_to(&foreign, &ids).await), [Some(ErrorKind::InvalidInput)]);
    assert_eq!(fake.count("sharedlibrary/move"), 0);
}

/// `PhotoId` promises this.
#[tokio::test]
async fn calls_that_need_only_the_id_of_the_asset() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    let whole = put_photos(&fake, 1);
    let name = whole[0].asset_id();
    let ids = [PhotoId::new(name, "")];
    let place = Location::new(1.5, -2.5).unwrap();
    personal.set_favorite(&ids, true).await.into_result().unwrap();
    personal.set_captions(&[(ids[0].clone(), "On the beach".to_owned())]).await.into_result().unwrap();
    personal.set_locations(&[(ids[0].clone(), Some(place))]).await.into_result().unwrap();
    let photo = personal.photo(&whole[0]).await.unwrap().unwrap();
    assert_eq!(
        (photo.is_favorite, photo.caption.as_deref(), photo.location),
        (true, Some("On the beach"), Some(place))
    );

    let album = icloud.photos().create_album(&AlbumId::random(), "Holiday").await.unwrap();
    album.add(&ids).await.unwrap();
    assert_eq!(fake.albums()[0].photos, [name]);
    assert_eq!(album.contained(&ids).await.unwrap().len(), 1);
    album.remove(&ids).await.unwrap();
    assert!(fake.albums()[0].photos.is_empty());
    personal.delete(&ids).await.into_result().unwrap();
    assert!(fake.photos(PERSONAL).is_empty());
    fake.assert_no_complaints();
}
