//! Albums and their photos.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use fake_icloud::{FakeICloud, PERSONAL, SHARED};
use serde_json::{Value, json};

use crate::browser::{Answer, Browser};

fn int(value: i64) -> Value {
    json!({ "value": value, "type": "INT64" })
}

fn album(name: &str, position: i64) -> Value {
    let fields = json!({
        "albumNameEnc": { "value": BASE64.encode(name), "type": "ENCRYPTED_BYTES" }, "albumType": int(0),
        "isDeleted": int(0), "isExpunged": int(0), "position": int(position), "sortAscending": int(1), "sortType": int(1),
    });
    json!({ "operationType": "create", "record": { "recordName": name, "recordType": "CPLAlbum", "fields": fields } })
}

fn inside(photo: &str, album: &str, position: i64) -> Value {
    let text = |value: &str| json!({ "value": value, "type": "STRING" });
    let fields = json!({ "itemId": text(photo), "containerId": text(album), "position": int(position) });
    let name = format!("{photo}-IN-{album}");
    let record = json!({ "recordName": name, "recordType": "CPLContainerRelation", "fields": fields });
    json!({ "operationType": "create", "record": record })
}

async fn modify(browser: &Browser, zone: &Value, operations: Vec<Value>) -> Answer {
    browser.ask("private/records/modify", &json!({ "zoneID": zone, "operations": operations, "atomic": true })).await
}

#[tokio::test]
async fn an_album_holds_photos_of_both_libraries() {
    let fake = FakeICloud::start().await;
    let browser = Browser::signed_in(&fake).await;
    let personal = browser.zone("private", PERSONAL).await;
    fake.put_photo(PERSONAL, "A.JPG", b"a");
    fake.put_photo(SHARED, "B.JPG", b"b");
    modify(&browser, &personal, vec![album("two", 8), album("one", 4)]).await;
    modify(&browser, &personal, vec![inside("A.JPG", "one", 2), inside("B.JPG", "one", 1)]).await;
    let albums = fake.albums();
    assert_eq!(albums.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["one", "two"]);
    assert_eq!(albums[0].photos, ["B.JPG", "A.JPG"]);

    let query = json!({ "recordType": "CPLAlbumByPositionLive" });
    let body = json!({ "query": query, "resultsLimit": 3, "zoneID": personal, "desiredKeys": ["position"] });
    let first = browser.ask("private/records/query", &body).await.json();
    let names: Vec<_> = first["records"].as_array().unwrap().iter().map(|record| &record["recordName"]).collect();
    assert_eq!(names, ["----Project-Root-Folder----", "----Root-Folder----", "one"], "folders are in it too");
    assert_eq!(first["records"][2]["fields"], json!({ "position": int(4) }));

    let again = modify(&browser, &personal, vec![album("one", 4)]).await.json();
    assert_eq!(again["records"][0]["serverErrorCode"], "CONFLICT");
    let out = json!({ "operationType": "forceDelete", "record": { "recordName": "A.JPG-IN-one" } });
    for _ in 0..2 {
        let gone = modify(&browser, &personal, vec![out.clone()]).await.json();
        assert_eq!(gone["records"][0], json!({ "recordName": "A.JPG-IN-one", "deleted": true }));
    }
    assert_eq!((fake.albums()[0].photos.len(), fake.photos(PERSONAL)), (1, vec!["A.JPG".to_owned()]));
    let name = json!({ "value": BASE64.encode("first"), "type": "ENCRYPTED_BYTES" });
    browser.modify(&personal, &["one"], json!({ "albumNameEnc": name }), true).await;
    assert_eq!(fake.albums()[0].name, "first");
    browser.modify(&personal, &["one"], json!({ "isDeleted": int(1) }), true).await;
    assert_eq!(fake.albums().len(), 1);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn what_no_client_does() {
    let fake = FakeICloud::start().await;
    let browser = Browser::signed_in(&fake).await;
    let (personal, shared) = (browser.zone("private", PERSONAL).await, browser.zone("private", SHARED).await);
    fake.put_photo(PERSONAL, "A.JPG", b"a");
    modify(&browser, &personal, vec![album("one", 4)]).await;
    fake.assert_no_complaints();

    let mut nameless = album("two", 4);
    nameless["record"]["fields"]["albumNameEnc"]["value"] = json!("");
    let photo = json!({ "operationType": "forceDelete", "record": { "recordName": "A.JPG" } });
    let wrong = [
        (&shared, album("two", 4)),
        (&personal, album("two", -1)),
        (&personal, nameless),
        (&personal, inside("nobody", "one", 1)),
        (&personal, inside("A.JPG", "nobody", 1)),
        (&personal, photo),
    ];
    for (number, (zone, operation)) in wrong.into_iter().enumerate() {
        assert_eq!(modify(&browser, zone, vec![operation]).await.status, 400);
        assert_eq!(fake.state().complaints.len(), number + 1);
    }
}
