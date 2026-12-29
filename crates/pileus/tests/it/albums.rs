use fake_icloud::{FakeICloud, PERSONAL, SHARED};
use pileus::ErrorKind;
use pileus::photos::{AlbumId, Change, Library, PhotoId, SyncToken};
use serde_json::json;

use crate::common::{id, kind, libraries, start};

fn put_photos(fake: &FakeICloud, library: &str, count: usize) -> Vec<PhotoId> {
    let ids: Vec<_> = (0..count).map(|n| id(&format!("{library}_{n:04}.HEIC"))).collect();
    for id in &ids {
        fake.put_photo(library, id.asset_id(), id.asset_id().as_bytes());
    }
    ids
}

/// The asset ids of the photos in the only album.
fn inside(fake: &FakeICloud) -> Vec<String> {
    let albums = fake.albums();
    assert_eq!(albums.len(), 1);
    albums.into_iter().next().unwrap().photos
}

fn names(ids: &[PhotoId]) -> Vec<&str> {
    ids.iter().map(PhotoId::asset_id).collect()
}

#[tokio::test]
async fn an_album_from_beginning_to_end() {
    let (fake, icloud) = start().await;
    let photos = icloud.photos();
    let (mine, ours) = (put_photos(&fake, PERSONAL, 2), put_photos(&fake, SHARED, 2));
    let album_id = AlbumId::random();
    assert!(photos.album(&album_id).await.unwrap().is_none());

    let album = photos.create_album(&album_id, "Holiday ü").await.unwrap();
    assert_eq!((album.id(), album.name()), (&album_id, Some("Holiday ü")));
    let again = photos.create_album(&album_id, "Another name").await.unwrap();
    assert_eq!((again.name(), fake.albums().len()), (Some("Holiday ü"), 1), "it is there already");
    let found = photos.album(&album_id).await.unwrap().unwrap();
    assert_eq!(found.name(), album.name());

    album.add(&ours).await.unwrap();
    let changes = fake.count("records/modify");
    album.add(&ours).await.unwrap();
    assert_eq!(fake.count("records/modify"), changes, "they are in it already");
    album.add(&[&ours[..], &mine, &mine].concat()).await.unwrap();
    assert_eq!(inside(&fake), names(&[&ours[..], &mine].concat()));
    let when = fake.record(PERSONAL, album_id.as_str()).unwrap()["fields"]["userModificationDate"]["value"].as_i64();
    assert!(when.unwrap() > 1_700_000_000_000, "other devices are told");

    album.remove(&[ours[0].clone(), mine[1].clone(), id("never in it")]).await.unwrap();
    assert_eq!(inside(&fake), [ours[1].asset_id(), mine[0].asset_id()]);
    album.remove(&ours[..1]).await.unwrap();
    album.add(&[]).await.unwrap();

    album.delete().await.unwrap();
    album.delete().await.unwrap();
    assert!(fake.albums().is_empty() && photos.album(&album_id).await.unwrap().is_none());
    assert_eq!((fake.photos(PERSONAL).len(), fake.photos(SHARED).len()), (2, 2), "the photos stay");
    assert_eq!(kind(album.add(&mine).await), Some(ErrorKind::NotFound));
    assert_eq!(kind(album.remove(&mine).await), Some(ErrorKind::NotFound));
    assert_eq!(kind(photos.create_album(&album_id, "Holiday").await), Some(ErrorKind::AlreadyExists));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_new_album_comes_before_all_others() {
    let (fake, icloud) = start().await;
    let mut positions = Vec::new();
    for name in ["old", "newer", "newest"] {
        let album = icloud.photos().create_album(&AlbumId::random(), name).await.unwrap();
        let record = fake.record(PERSONAL, album.id().as_str()).unwrap();
        positions.push(record["fields"]["position"]["value"].as_i64().unwrap());
    }
    assert!(positions[0] > positions[1] && positions[1] > positions[2] && positions[2] > 0, "{positions:?}");
    fake.assert_no_complaints();
}

/// Earlier albums can be at 0, the lowest position. Then the order of the two is undefined.
#[tokio::test]
async fn a_new_album_when_another_is_at_position_0() {
    let (fake, icloud) = start().await;
    let first = icloud.photos().create_album(&AlbumId::random(), "first").await.unwrap();
    let at_0 = json!({ "position": { "value": 0, "type": "INT64" } });
    fake.change_record(PERSONAL, first.id().as_str(), at_0.as_object().unwrap());
    let new = icloud.photos().create_album(&AlbumId::random(), "new").await.unwrap();
    let position = &fake.record(PERSONAL, new.id().as_str()).unwrap()["fields"]["position"]["value"];
    assert_eq!((position, fake.albums().len()), (&json!(0), 2));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn renaming() {
    let (fake, icloud) = start().await;
    let id = AlbumId::random();
    let album = icloud.photos().create_album(&id, "Holiday").await.unwrap();
    album.rename("Käfer").await.unwrap();
    assert_eq!(fake.albums()[0].name, "Käfer");
    assert_eq!(album.name(), Some("Holiday"), "the handle stays the same");
    assert_eq!(icloud.photos().album(&id).await.unwrap().unwrap().name(), Some("Käfer"));
    let time = &fake.record(PERSONAL, id.as_str()).unwrap()["fields"]["userModificationDate"]["value"];
    assert!(time.is_i64(), "other devices are told");

    let changes = fake.count("records/modify");
    album.rename("Käfer").await.unwrap();
    assert_eq!(kind(album.rename("").await), Some(ErrorKind::InvalidInput));
    assert_eq!(fake.count("records/modify"), changes, "nothing to do");
    fake.state().switches.stale_lookups = 1;
    album.rename("Beetle").await.unwrap();
    assert_eq!(fake.albums()[0].name, "Beetle", "in spite of a conflict");
    album.delete().await.unwrap();
    assert_eq!(kind(album.rename("Käfer").await), Some(ErrorKind::NotFound));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn which_photos_are_in_an_album() {
    let (fake, icloud) = start().await;
    let ids = put_photos(&fake, SHARED, 150);
    let album = icloud.photos().create_album(&AlbumId::random(), "Holiday").await.unwrap();
    assert!(album.contained(&ids).await.unwrap().is_empty());
    album.add(&ids[..120]).await.unwrap();
    album.remove(&ids[..1]).await.unwrap();
    let relation = format!("{}-IN-{}", ids[1].asset_id(), album.id().as_str());
    fake.change_record(PERSONAL, &relation, json!({ "isDeleted": { "value": 1 } }).as_object().unwrap());
    let twice = [&ids[..], &ids[..5]].concat();
    assert_eq!(album.contained(&twice).await.unwrap(), ids[2..120].iter().cloned().collect());
    assert!(album.contained(&[]).await.unwrap().is_empty());

    album.delete().await.unwrap();
    assert_eq!(kind(album.contained(&ids).await), Some(ErrorKind::NotFound));
    assert_eq!(kind(album.contained(&[]).await), Some(ErrorKind::NotFound));
    fake.assert_no_complaints();
}

/// The changes since a token, and the next token.
async fn changes(library: &Library, since: &SyncToken) -> (Vec<Change>, SyncToken) {
    let page = library.changes(Some(since)).await.unwrap();
    assert!(!page.has_more);
    (page.changes, page.next_token)
}

#[tokio::test]
async fn an_album_in_the_changes() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let (mine, ours) = (put_photos(&fake, PERSONAL, 1), put_photos(&fake, SHARED, 1));
    let everything = async |library: &Library| {
        let (mut all, mut token) = (Vec::new(), None);
        loop {
            let page = library.changes(token.as_ref()).await.unwrap();
            all.extend(page.changes);
            token = Some(page.next_token);
            if !page.has_more {
                return (all, token.unwrap());
            }
        }
    };
    let (all, token) = everything(&personal).await;
    assert_eq!(all.len(), 2, "the root folders are left out");

    let id = AlbumId::random();
    let album = icloud.photos().create_album(&id, "Holiday").await.unwrap();
    let (news, token) = changes(&personal, &token).await;
    let [Change::Album(info)] = &news[..] else { panic!("{news:?}") };
    assert_eq!((&info.id, info.name.as_deref(), info.is_deleted), (&id, Some("Holiday"), false));

    // The album changes with its photos.
    album.add(&[mine[0].clone(), ours[0].clone()]).await.unwrap();
    let (news, token) = changes(&personal, &token).await;
    let photos = |news: &[Change]| {
        let place = |change: &Change| match change {
            Change::AddedToAlbum { album_id, asset_id, .. } if *album_id == id => Some((asset_id.clone(), true)),
            Change::RemovedFromAlbum { album_id, asset_id, .. } if *album_id == id => Some((asset_id.clone(), false)),
            Change::Album(info) if info.id == id => None,
            other => panic!("{other:?}"),
        };
        news.iter().filter_map(place).collect::<Vec<_>>()
    };
    assert_eq!(photos(&news), [(mine[0].asset_id().to_owned(), true), (ours[0].asset_id().to_owned(), true)]);
    assert_eq!(news.len(), 3);
    album.remove(&ours).await.unwrap();
    let (news, token) = changes(&personal, &token).await;
    assert_eq!(photos(&news), [(ours[0].asset_id().to_owned(), false)]);

    album.rename("Käfer").await.unwrap();
    let (news, token) = changes(&personal, &token).await;
    let [Change::Album(info)] = &news[..] else { panic!("{news:?}") };
    assert_eq!((info.name.as_deref(), info.is_deleted), (Some("Käfer"), false));
    album.delete().await.unwrap();
    let (news, _) = changes(&personal, &token).await;
    let [Change::Album(info)] = &news[..] else { panic!("{news:?}") };
    assert!(info.is_deleted);

    let (all, _) = everything(&shared).await;
    assert!(all.iter().all(|change| matches!(change, Change::Asset(_) | Change::Master(_))), "{all:?}");
    fake.assert_no_complaints();
}

/// Only the personal library has albums, so this name has no meaning in the Shared Library.
#[tokio::test]
async fn a_record_of_the_shared_library_is_never_a_place_in_an_album() {
    let (fake, icloud) = start().await;
    let (_, shared) = libraries(&icloud).await;
    fake.put_photo(SHARED, "A-IN-B", b"a photo");
    let token = shared.changes(None).await.unwrap().next_token;
    fake.remove_record(SHARED, "A-IN-B");
    let (news, _) = changes(&shared, &token).await;
    let [Change::Removed { record_id, .. }] = &news[..] else { panic!("{news:?}") };
    assert_eq!(record_id, "A-IN-B");
}

#[tokio::test]
async fn an_album_needs_a_name_and_an_id_of_the_usual_form() {
    let (fake, icloud) = start().await;
    let id = AlbumId::random().as_str().to_owned();
    let other_forms = [String::new(), "Holiday".into(), "x".repeat(36), id.replace('-', ""), format!("{{{id}}}")];
    for (id, name) in other_forms.iter().map(|id| (id, "Holiday")).chain([(&id, "")]) {
        let result = icloud.photos().create_album(&AlbumId::new(id), name).await;
        assert_eq!(kind(result), Some(ErrorKind::InvalidInput), "{id:?} {name:?}");
    }
    assert_eq!(fake.count("records/lookup"), 0);
    icloud.photos().create_album(&AlbumId::new(id.to_lowercase()), "Holiday").await.unwrap();
    assert!(icloud.photos().album(&AlbumId::new("Holiday")).await.unwrap().is_none());
    fake.assert_no_complaints();
}

/// Leaves gaps between positions like icloud.com, so that a photo can be moved in between.
#[tokio::test]
async fn there_is_room_between_two_photos() {
    let (fake, icloud) = start().await;
    let ids = put_photos(&fake, PERSONAL, 3);
    let album = icloud.photos().create_album(&AlbumId::random(), "Holiday").await.unwrap();
    album.add(&ids).await.unwrap();
    let position = |photo: &PhotoId| {
        let record = fake.record(PERSONAL, &format!("{}-IN-{}", photo.asset_id(), album.id().as_str())).unwrap();
        record["fields"]["position"]["value"].as_i64().unwrap()
    };
    let positions: Vec<_> = ids.iter().map(position).collect();
    assert_eq!((positions[1] - positions[0], positions[2] - positions[1]), (1024, 1024));
}

/// More photos than one request can hold, with some refusals by Apple.
#[tokio::test]
async fn many_photos() {
    let (fake, icloud) = start().await;
    let ids = put_photos(&fake, PERSONAL, 250);
    let album = icloud.photos().create_album(&AlbumId::random(), "Many").await.unwrap();
    fake.state().switches.busy_changes = 2;
    album.add(&ids).await.unwrap();
    assert_eq!(inside(&fake), names(&ids), "in the order they were given");
    fake.fail_next("records/modify", 1, 503, json!({}));
    album.remove(&ids).await.unwrap();
    assert!(inside(&fake).is_empty());

    // The second request is refused permanently.
    let relation = format!("{}-IN-{}", ids[150].asset_id(), album.id().as_str());
    fake.state().switches.refused_records.insert(relation, "ACCESS_DENIED".into());
    assert_eq!(
        kind(album.add(&ids).await),
        Some(ErrorKind::PermissionDenied),
        "not that the others failed because of it"
    );
    assert_eq!(inside(&fake).len(), 100);
    fake.state().switches.refused_records.clear();
    album.add(&ids).await.unwrap();
    assert_eq!(inside(&fake).len(), 250);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_lost_answer_makes_no_second_album() {
    let (fake, icloud) = start().await;
    let id = AlbumId::random();
    fake.lose_next("records/modify", 1);
    let lost = icloud.photos().create_album(&id, "Holiday").await;
    assert!(lost.unwrap_err().is_transient());
    icloud.photos().create_album(&id, "Holiday").await.unwrap();
    assert_eq!(fake.albums().len(), 1);

    let (photos, same) = (icloud.photos(), AlbumId::random());
    let (one, two) = tokio::join!(photos.create_album(&same, "Twice"), photos.create_album(&same, "Twice"));
    assert_eq!((one.unwrap().name(), two.unwrap().name()), (Some("Twice"), Some("Twice")));
    assert_eq!(fake.albums().len(), 2);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn debug_does_not_show_what_somebody_wrote() {
    let (_fake, icloud) = start().await;
    let id = AlbumId::random();
    let album = icloud.photos().create_album(&id, "My diary").await.unwrap();
    assert_eq!(format!("{album:?}"), format!("Album {{ id: {id:?}, .. }}"));
}

/// Other devices notice a change by the album's date. If the date were set in a second request, losing the first
/// response would mean that it is never set, because the repeated call finds nothing to do.
#[tokio::test]
async fn a_change_and_its_time_are_one() {
    let (fake, icloud) = start().await;
    let ids = put_photos(&fake, PERSONAL, 1);
    let album = icloud.photos().create_album(&AlbumId::random(), "Holiday").await.unwrap();
    let time = || fake.record(PERSONAL, album.id().as_str()).unwrap()["fields"]["userModificationDate"].clone();
    fake.lose_next("records/modify", 1);
    assert_eq!(kind(album.add(&ids).await), Some(ErrorKind::Network));
    let added = time();
    assert!(added["value"].is_i64());
    album.add(&ids).await.unwrap();
    assert_eq!((inside(&fake), time()), (vec![ids[0].asset_id().to_owned()], added));
    fake.assert_no_complaints();
}

/// Apple either deletes the record of a photo in an album, or only marks it as deleted.
#[tokio::test]
async fn a_photo_goes_in_again() {
    let (fake, icloud) = start().await;
    let ids = put_photos(&fake, PERSONAL, 2);
    let album = icloud.photos().create_album(&AlbumId::random(), "Holiday").await.unwrap();
    album.add(&ids).await.unwrap();
    for field in ["isDeleted", "isExpunged"] {
        let relation = format!("{}-IN-{}", ids[0].asset_id(), album.id().as_str());
        fake.change_record(PERSONAL, &relation, json!({ field: { "value": 1 } }).as_object().unwrap());
        assert_eq!(inside(&fake), [ids[1].asset_id()]);
        album.remove(&ids[..1]).await.unwrap();
        album.add(&ids).await.unwrap();
        assert_eq!(inside(&fake).len(), 2);
    }
    fake.assert_no_complaints();
}

/// Apple stores some names as plain text instead of Base64.
#[tokio::test]
async fn names_that_are_plain_text() {
    let (fake, icloud) = start().await;
    let id = AlbumId::random();
    icloud.photos().create_album(&id, "Holiday").await.unwrap();
    for (field, expected) in [
        (json!({ "value": "Holiday", "type": "STRING" }), Some("Holiday")),
        (json!({ "value": "not Base64!", "type": "ENCRYPTED_BYTES" }), None),
    ] {
        fake.change_record(PERSONAL, id.as_str(), json!({ "albumNameEnc": field }).as_object().unwrap());
        assert_eq!(icloud.photos().album(&id).await.unwrap().unwrap().name(), expected);
    }
}

/// Apple can return a record of which only the name is left.
#[tokio::test]
async fn a_photo_of_which_only_the_name_is_left() {
    let (fake, icloud) = start().await;
    let ids = put_photos(&fake, PERSONAL, 1);
    let album = icloud.photos().create_album(&AlbumId::random(), "Holiday").await.unwrap();
    let left = json!({ "recordName": format!("{}-IN-{}", ids[0].asset_id(), album.id().as_str()), "deleted": true });
    let album_record = fake.record(PERSONAL, album.id().as_str()).unwrap();
    fake.fail_next("records/lookup", 1, 200, json!({ "records": [album_record, left] }));
    album.add(&ids).await.unwrap();
    assert_eq!(inside(&fake), names(&ids));
    fake.assert_no_complaints();
}
