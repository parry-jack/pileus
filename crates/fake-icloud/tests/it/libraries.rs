//! Zones, records, change tags, changes and moves.

use fake_icloud::{FakeICloud, PERSONAL, PhotoFile, SHARED, SharedLibrary, fingerprint};
use serde_json::{Map, Value, json};

use crate::browser::Browser;

async fn start() -> (FakeICloud, Browser, Value, Value) {
    let fake = FakeICloud::start().await;
    let browser = Browser::signed_in(&fake).await;
    let (personal, shared) = (browser.zone("private", PERSONAL).await, browser.zone("private", SHARED).await);
    (fake, browser, personal, shared)
}

fn heart(on: i64) -> Value {
    json!({ "isFavorite": { "value": on } })
}

#[tokio::test]
async fn the_shared_library_is_ours_or_somebody_elses_or_not_there() {
    let (fake, browser, personal, shared) = start().await;
    fake.state().switches.shared_library = SharedLibrary::Joined;
    let joined = browser.zone("shared", SHARED).await;
    assert_ne!(joined["ownerRecordName"], shared["ownerRecordName"]);
    let names = |answer: Value| {
        let zones = answer["zones"].as_array().unwrap().iter().filter(|zone| zone["deleted"] != true);
        zones.map(|zone| zone["zoneID"]["zoneName"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
    };
    let private = names(browser.ask("private/zones/list", &Value::Null).await.json());
    assert!(private.contains(&PERSONAL.into()) && !private.contains(&SHARED.into()));
    fake.state().switches.shared_library = SharedLibrary::None;
    assert!(names(browser.ask("shared/zones/list", &Value::Null).await.json()).is_empty());
    fake.state().switches.no_libraries = true;
    assert_eq!(names(browser.ask("private/zones/list", &Value::Null).await.json()), ["CMM-1"]);
    let gone = browser.ask("private/changes/zone", &json!({ "zones": [{ "zoneID": personal }] })).await;
    assert_eq!((gone.status, &gone.json()["serverErrorCode"]), (404, &json!("ZONE_NOT_FOUND")));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_photo_is_two_records() {
    let (fake, browser, personal, _) = start().await;
    fake.put_photo(PERSONAL, "A.HEIC", b"a photo");
    fake.state().switches.plain_file_names = true;
    fake.put_photo(PERSONAL, "B.JPG", b"another");
    for file in [PhotoFile::Raw, PhotoFile::LiveVideo, PhotoFile::Edited, PhotoFile::EditedVideo] {
        fake.put_file(PERSONAL, "A.HEIC", file, b"beside it");
        assert_eq!(fake.file(PERSONAL, "A.HEIC", file).unwrap(), b"beside it");
    }
    let found = browser.lookup(&personal, &["A.HEIC", "m-A.HEIC", "m-B.JPG", "nobody"]).await;
    let value = |record: usize, field: &str| found[record]["fields"][field]["value"].clone();
    assert_eq!(value(0, "masterRef")["recordName"], "m-A.HEIC");
    assert_eq!(value(0, "resJPEGFullFileSize"), 9);
    assert_eq!(value(0, "resVidFullFileType"), "com.apple.quicktime-movie");
    assert_eq!(value(1, "filenameEnc"), "QS5IRUlD");
    assert_eq!((value(1, "resOriginalFileType"), value(1, "resOriginalFileSize")), (json!("public.heic"), json!(7)));
    assert_eq!(value(1, "resOriginalFingerprint"), fingerprint(b"a photo"));
    assert_eq!(value(1, "resOriginalAltFingerprint"), fingerprint(b"beside it"));
    assert_eq!(value(1, "resOriginalVidComplFileSize"), 9);
    assert!(value(1, "resOriginalRes")["downloadURL"].as_str().unwrap().contains("${f}"));
    assert_eq!(found[2]["fields"]["filenameEnc"], json!({ "value": "B.JPG", "type": "STRING" }));
    assert_eq!(found[3]["serverErrorCode"], "NOT_FOUND");

    // Tests can add any record.
    let odd =
        json!({ "recordName": "odd", "recordType": "CPLAsset", "fields": { "filenameEnc": { "value": "../../x" } } });
    fake.put_record(PERSONAL, &odd);
    let odd = browser.lookup(&personal, &["odd"]).await.remove(0);
    assert_eq!(odd["fields"], json!({ "filenameEnc": { "value": "../../x" } }));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_change_needs_the_tag_of_the_moment() {
    let (fake, browser, personal, _) = start().await;
    fake.put_photo(PERSONAL, "A.JPG", b"a");
    fake.put_photo(PERSONAL, "B.JPG", b"b");
    let tag = |name: &str| fake.record(PERSONAL, name).unwrap()["recordChangeTag"].clone();
    let before = (tag("A.JPG"), tag("B.JPG"));
    assert_ne!(before.0, before.1, "each has its own");
    let done = browser.modify(&personal, &["A.JPG"], heart(1), true).await;
    assert_eq!((&done[0]["fields"]["isFavorite"]["value"], &done[0]["recordChangeTag"]), (&json!(1), &tag("A.JPG")));
    assert_eq!((before.0 == tag("A.JPG"), before.1 == tag("B.JPG")), (false, true));

    // Another client changes the records in between.
    let codes = |answer: &[Value]| answer.iter().map(|r| r["serverErrorCode"].clone()).collect::<Vec<_>>();
    fake.state().switches.stale_lookups = 1;
    assert_eq!(codes(&browser.modify(&personal, &["A.JPG"], heart(0), true).await), ["CONFLICT"]);
    fake.state().switches.busy_changes = 1;
    let busy = browser.modify(&personal, &["A.JPG"], heart(0), true).await;
    assert_eq!(codes(&busy), ["ATOMIC_ERROR"]);
    assert!(busy[0]["reason"].as_str().unwrap().contains("atomic batch"));

    // In an atomic request, one refused record refuses all.
    fake.state().switches.refused_records.insert("B.JPG".into(), "ACCESS_DENIED".into());
    let both = ["A.JPG", "B.JPG", "nobody"];
    let together = browser.modify(&personal, &both, heart(0), true).await;
    assert_eq!(codes(&together), ["ATOMIC_ERROR", "ACCESS_DENIED", "NOT_FOUND"]);
    let each = browser.modify(&personal, &both, heart(0), false).await;
    assert_eq!(codes(&each), [Value::Null, json!("ACCESS_DENIED"), json!("NOT_FOUND")]);
    fake.assert_no_complaints();

    assert!(
        browser.ask("private/records/modify", &json!({ "zoneID": personal, "operations": [] })).await.status == 400
    );
    let wrong = json!({ "caption": { "value": 1 } });
    let record =
        json!({ "recordName": "A.JPG", "recordType": "CPLAsset", "recordChangeTag": tag("A.JPG"), "fields": wrong });
    let body = json!({ "zoneID": personal, "operations": [{ "operationType": "update", "record": record }] });
    assert_eq!(browser.ask("private/records/modify", &body).await.status, 400);
    assert_eq!(fake.state().complaints.len(), 2);
}

#[tokio::test]
async fn captions_and_locations() {
    let (fake, browser, personal, _) = start().await;
    for name in ["A.JPG", "B.JPG"] {
        fake.put_photo(PERSONAL, name, b"a");
    }
    fake.set_caption(PERSONAL, "A.JPG", "Käfer");
    fake.set_location(PERSONAL, "A.JPG", Some((1.5, -2.5)));
    assert_eq!(fake.caption(PERSONAL, "A.JPG").as_deref(), Some("Käfer"));
    assert_eq!(fake.location(PERSONAL, "A.JPG"), Some((1.5, -2.5)));
    assert_eq!((fake.caption(PERSONAL, "B.JPG"), fake.location(PERSONAL, "B.JPG")), (None, None));

    // Clients set the same fields.
    let fields = fake.record(PERSONAL, "A.JPG").unwrap()["fields"].clone();
    let details = json!({ "extendedDescEnc": fields["extendedDescEnc"], "locationEnc": fields["locationEnc"] });
    browser.modify(&personal, &["B.JPG"], details, true).await;
    assert_eq!(fake.location(PERSONAL, "B.JPG"), Some((1.5, -2.5)));
    let nothing = json!({ "value": null, "type": "ENCRYPTED_BYTES" });
    browser.modify(&personal, &["B.JPG"], json!({ "extendedDescEnc": nothing, "locationEnc": nothing }), true).await;
    let left = fake.record(PERSONAL, "B.JPG").unwrap()["fields"].as_object().unwrap().clone();
    assert!(!left.contains_key("extendedDescEnc") && !left.contains_key("locationEnc"));
    fake.assert_no_complaints();

    let tag = fake.record(PERSONAL, "B.JPG").unwrap()["recordChangeTag"].clone();
    for (field, value) in [
        ("extendedDescEnc", json!({ "value": "S8OkZmVy" })),
        ("extendedDescEnc", json!({ "value": "Käfer", "type": "ENCRYPTED_BYTES" })),
        ("extendedDescEnc", json!({ "value": "//79", "type": "ENCRYPTED_BYTES" })),
        ("extendedDescEnc", json!({ "type": "ENCRYPTED_BYTES" })),
        ("locationEnc", json!({ "value": "S8OkZmVy", "type": "ENCRYPTED_BYTES" })),
        ("captionEnc", fields["extendedDescEnc"].clone()),
    ] {
        let record = json!({
            "recordName": "B.JPG", "recordType": "CPLAsset", "recordChangeTag": tag, "fields": { field: value },
        });
        let body = json!({ "zoneID": personal, "operations": [{ "operationType": "update", "record": record }] });
        assert_eq!(browser.ask("private/records/modify", &body).await.status, 400, "{body}");
    }
    assert_eq!(fake.state().complaints.len(), 6);
}

#[tokio::test]
async fn of_two_changes_at_the_same_moment_one_is_refused() {
    let (fake, browser, personal, _) = start().await;
    fake.put_photo(PERSONAL, "A.JPG", b"a");
    fake.put_photo(PERSONAL, "B.JPG", b"b");
    fake.state().switches.change_ms = 200;
    let (a, b) = tokio::join!(
        browser.modify(&personal, &["A.JPG"], heart(1), true),
        browser.modify(&personal, &["B.JPG"], heart(1), true)
    );
    let refused = [&a, &b].iter().filter(|answer| answer[0]["serverErrorCode"] == "ATOMIC_ERROR").count();
    assert_eq!((refused, fake.state().clashes), (1, 1));
}

/// All changes since a token, and the next token.
async fn follow(browser: &Browser, zone: &Value, since: Option<&str>) -> (Vec<(String, bool)>, String) {
    let (mut all, mut token) = (Vec::new(), since.map(str::to_owned));
    loop {
        let (some, next, more) = browser.changes(zone, token.as_deref()).await;
        all.extend(some);
        token = Some(next);
        if !more {
            return (all, token.unwrap());
        }
    }
}

#[tokio::test]
async fn a_token_stands_for_a_moment() {
    let (fake, browser, personal, shared) = start().await;
    for name in ["A.JPG", "B.JPG", "C.JPG", "D.JPG"] {
        fake.put_photo(PERSONAL, name, b"a photo");
    }
    let (first, middle, more) = browser.changes(&personal, None).await;
    assert_eq!((first.len(), more), (3, true), "without the two root folders of the albums");
    let (rest, end) = follow(&browser, &personal, Some(&middle)).await;
    assert_eq!(rest.len(), 5);
    assert_eq!(follow(&browser, &personal, Some(&end)).await, (vec![], end.clone()), "nothing new");

    browser.modify(&personal, &["B.JPG"], heart(1), true).await;
    fake.change_record(PERSONAL, "m-B.JPG", &Map::new());
    browser.modify(&personal, &["B.JPG"], json!({ "isDeleted": { "value": 1 } }), true).await;
    fake.remove_record(PERSONAL, "A.JPG");
    let (new, _) = follow(&browser, &personal, Some(&end)).await;
    let expected = [("m-B.JPG", false), ("B.JPG", false), ("A.JPG", true)].map(|(name, gone)| (name.to_owned(), gone));
    assert_eq!(new, expected, "each once, in the order of their last change");
    let (all, _) = follow(&browser, &personal, None).await;
    assert!(all.iter().all(|(_, gone)| !gone) && all.len() == 7, "a first listing has no deletions");
    assert_eq!(fake.photos(PERSONAL), ["C.JPG", "D.JPG"]);
    // Older tokens still work, including one from between two pages.
    assert_eq!(follow(&browser, &personal, Some(&middle)).await.0.len(), 7);

    let refused = |zone: &Value, token: &str| {
        let body = json!({ "zones": [{ "zoneID": zone, "syncToken": token }] });
        let browser = browser.clone();
        async move {
            let answer = browser.ask("private/changes/zone", &body).await;
            let json = answer.json();
            (answer.status, json["serverErrorCode"].clone(), json["zones"][0]["serverErrorCode"].clone())
        }
    };
    assert_eq!(refused(&personal, "no token").await, (200, Value::Null, json!("BAD_REQUEST")));
    assert_eq!(refused(&shared, &end).await, (200, Value::Null, json!("TRY_AGAIN_LATER")));
    fake.expire_sync_tokens();
    assert_eq!(refused(&personal, &end).await, (200, Value::Null, json!("TRY_AGAIN_LATER")));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_move_takes_all_or_none() {
    let (fake, browser, personal, shared) = start().await;
    for name in ["A.JPG", "B.JPG", "C.JPG"] {
        fake.put_photo(PERSONAL, name, name.as_bytes());
    }
    fake.put_file(PERSONAL, "A.JPG", PhotoFile::Raw, b"raw");
    let (_, token) = follow(&browser, &personal, None).await;
    let code = |answer: &Value| {
        let operations = answer["operations"].as_array().unwrap();
        operations.last().map(|last| last["movedRecord"]["serverErrorCode"].clone())
    };
    let moved = browser.move_photos(&personal, &shared, &["A.JPG"]).await;
    assert_eq!((code(&moved), moved["batchError"].is_null()), (Some(Value::Null), true));
    assert_eq!(fake.photos(SHARED), ["A.JPG"]);
    assert_eq!(fake.file(SHARED, "A.JPG", PhotoFile::Raw).unwrap(), b"raw", "the RAW moves with the photo");
    let left = browser.lookup(&personal, &["A.JPG", "m-A.JPG"]).await;
    assert_eq!(left[0]["fields"], json!({ "isSparsePrivateRecord": { "value": 1, "type": "INT64" } }));
    assert_eq!(left[1]["serverErrorCode"], "NOT_FOUND");
    let (new, _) = follow(&browser, &personal, Some(&token)).await;
    assert_eq!(new, [("m-A.JPG".to_owned(), true), ("A.JPG".to_owned(), false)]);

    // A photo that already moved refuses the whole request. Alone, it is refused itself.
    let refused = browser.move_photos(&personal, &shared, &["A.JPG", "B.JPG"]).await;
    assert!(!refused["batchError"].is_null() && code(&refused).is_none());
    assert_eq!(fake.photos(PERSONAL), ["B.JPG", "C.JPG"]);
    assert_eq!(code(&browser.move_photos(&personal, &shared, &["A.JPG"]).await), Some(json!("NOT_FOUND")));
    let stranger = browser.move_photos(&personal, &shared, &["nobody"]).await;
    assert_eq!(code(&stranger), Some(json!("NOT_FOUND")));
    fake.state().switches.refused_records.insert("B.JPG".into(), "ACCESS_DENIED".into());
    assert_eq!(code(&browser.move_photos(&personal, &shared, &["C.JPG", "B.JPG"]).await), Some(json!("ACCESS_DENIED")));
    assert_eq!(fake.photos(PERSONAL), ["B.JPG"]);

    // Moving back leaves no marker.
    browser.move_photos(&shared, &personal, &["A.JPG"]).await;
    assert_eq!(
        (fake.photos(PERSONAL), fake.photos(SHARED)),
        (vec!["A.JPG".into(), "B.JPG".into()], vec!["C.JPG".into()])
    );
    assert!(fake.record(SHARED, "A.JPG").is_none());
    fake.state().switches.move_refusal = Some(json!({ "message": "no" }));
    let held = browser.move_photos(&personal, &shared, &["A.JPG"]).await;
    assert_eq!(held["batchError"]["message"], "no");
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_move_needs_whole_names_and_both_halves() {
    let (fake, browser, personal, shared) = start().await;
    fake.put_photo(PERSONAL, "A.JPG", b"a");
    let mut short = shared.clone();
    short.as_object_mut().unwrap().remove("zoneType");
    browser.move_photos(&personal, &short, &["A.JPG"]).await;
    for half in ["A.JPG", "m-A.JPG"] {
        let operations = json!([{ "originRecordId": half }]);
        let body = json!({ "originZoneId": personal, "destinationZoneId": shared, "operations": operations });
        assert_eq!(browser.ask("sharedlibrary/move", &body).await.status, 400);
    }
    let complaints = fake.state().complaints.clone();
    for (complaint, words) in complaints.iter().zip(["complete zone id", "without its master", "without their assets"])
    {
        assert!(complaint.contains(words), "{complaint}");
    }
    assert_eq!((complaints.len(), fake.photos(PERSONAL).len()), (3, 1));
}
