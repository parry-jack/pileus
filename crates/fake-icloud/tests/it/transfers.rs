//! Uploads and downloads.

use std::time::Duration;

use fake_icloud::{DownloadFault, FakeICloud, PERSONAL, PhotoFile, SHARED, UploadFault};
use reqwest::{Client, Method};
use serde_json::{Value, json};

use crate::browser::Browser;

async fn start() -> (FakeICloud, Browser) {
    let fake = FakeICloud::start().await;
    let browser = Browser::signed_in(&fake).await;
    (fake, browser)
}

#[tokio::test]
async fn a_file_becomes_a_photo_once() {
    let (fake, browser) = start().await;
    fake.state().switches.processing_steps = 2;
    let made = browser.upload("A.JPG", b"a photo").await;
    assert_eq!((&made["cplAsset"], &made["cplMaster"]), (&json!("A.JPG"), &json!("m-A.JPG")));
    let said = fake.state().uploads[0].clone();
    assert_eq!((said.time_zone.as_str(), said.time_zone_offset), ("Asia/Kolkata", -330));

    let job = made["uploadJobId"].as_str().unwrap();
    let mut progress = Vec::new();
    for _ in 0..3 {
        let before = fake.photos(PERSONAL).len();
        let status = browser.ask("photosupload/uploadStatus", &json!({ "uploadJobIds": [job] })).await.json();
        progress.push((before, status[job]["progress"].clone()));
    }
    assert_eq!(progress, [(0, json!(0)), (0, json!(50)), (1, json!(100))]);
    assert_eq!(fake.file(PERSONAL, "A.JPG", PhotoFile::Original).unwrap(), b"a photo");

    for name in ["A.JPG", "OTHER.JPG"] {
        let again = browser.upload(name, b"a photo").await;
        assert_eq!((&again["response"]["status"], &again["cplAsset"]), (&json!(409), &json!("A.JPG")));
    }
    assert_eq!(browser.upload("A.JPG", b"another photo").await["cplAsset"], "A.JPG-2");
    assert_eq!(browser.upload("A.DNG", b"raw").await["response"]["status"], 415);

    // A photo that is still being processed already reserves its id.
    assert_eq!(fake.photos(PERSONAL), ["A.JPG"]);
    assert_eq!(browser.upload("C.JPG", b"another photo").await["cplAsset"], "A.JPG-2");
    assert_eq!(browser.upload("A.JPG", b"a third photo").await["cplAsset"], "A.JPG-3");
    fake.state().switches.processing_steps = 0;
    fake.state().switches.processing_error = Some(7);
    let failed = browser.upload("B.JPG", b"broken").await;
    let job = failed["uploadJobId"].as_str().unwrap();
    let status = browser.ask("photosupload/uploadStatus", &json!({ "uploadJobIds": [job, "lost"] })).await.json();
    assert_eq!(status, json!({ job: { "errorCode": 7 }, "lost": { "errorCode": 404 } }));
    assert_eq!(fake.photos(PERSONAL), ["A.JPG", "A.JPG-2", "A.JPG-3"]);

    fake.state().switches.storage_full = true;
    let body = json!({ "zoneName": "PrimarySync", "assets": { "key": 1 } });
    let full = browser.ask("photosupload/createUploadUrl", &body).await;
    assert_eq!((full.status, full.json()), (400, json!({ "reason": "QUOTA_EXCEEDED" })));
    fake.assert_no_complaints();
}

/// Observed with a real account.
#[tokio::test]
async fn a_file_whose_photo_is_not_in_the_personal_library_any_more() {
    let (fake, browser) = start().await;
    fake.put_photo(PERSONAL, "A.JPG", b"a photo");
    fake.put_file(PERSONAL, "A.JPG", PhotoFile::Raw, b"raw");
    let deleted = json!({ "isDeleted": { "value": 1 } });
    fake.change_record(PERSONAL, "A.JPG", deleted.as_object().unwrap());
    let second = browser.upload("B.JPG", b"a photo").await;
    assert_eq!((&second["cplAsset"], &second["cplMaster"]), (&json!("B.JPG"), &json!("m-A.JPG")));
    assert_eq!(fake.file(PERSONAL, "B.JPG", PhotoFile::Raw).unwrap(), b"raw");

    fake.move_photo(PERSONAL, SHARED, "B.JPG");
    let third = browser.upload("C.JPG", b"a photo").await;
    assert_eq!((&third["cplAsset"], &third["cplMaster"]), (&json!("C.JPG"), &json!("m-A.JPG")));
    fake.move_photo(PERSONAL, SHARED, "C.JPG");
    assert_eq!((fake.photos(SHARED), fake.photos(PERSONAL)), (vec!["B.JPG".into(), "C.JPG".into()], vec![]));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_raw_goes_into_the_record_it_was_sent_for() {
    let (fake, browser) = start().await;
    fake.put_photo(PERSONAL, "A.JPG", b"a photo");
    fake.put_photo(PERSONAL, "B.JPG", b"another");
    let zone = browser.zone("private", PERSONAL).await;
    let token = json!({ "recordType": "CPLMaster", "recordName": "m-A.JPG", "fieldName": "resOriginalAltRes" });
    let places = browser.ask("private/assets/upload", &json!({ "zoneID": zone, "tokens": [token] })).await.json();
    let receipt = browser.send(places["tokens"][0]["url"].as_str().unwrap(), b"raw").await;
    let fields = json!({
        "resOriginalAltFileType": { "value": "com.adobe.raw-image" }, "resOriginalAltFileSize": { "value": 3 },
        "resOriginalAltWidth": { "value": 6000 }, "resOriginalAltHeight": { "value": 4000 },
        "resOriginalAltFingerprint": { "value": receipt["fileChecksum"] }, "resOriginalAltRes": { "value": receipt },
    });
    let done = browser.modify(&zone, &["m-A.JPG"], fields.clone(), true).await;
    assert_eq!(done[0]["fields"]["resOriginalAltWidth"]["value"], 6000);
    assert_eq!(fake.file(PERSONAL, "A.JPG", PhotoFile::Raw).unwrap(), b"raw");
    let url = done[0]["fields"]["resOriginalAltRes"]["value"]["downloadURL"].as_str().unwrap().replace("${f}", "x");
    assert_eq!(Client::new().get(url).send().await.unwrap().bytes().await.unwrap().as_ref(), b"raw");
    fake.assert_no_complaints();

    let record = |name: &str, fields: &Value| {
        let tag = fake.record(PERSONAL, name).unwrap()["recordChangeTag"].clone();
        let record = json!({ "recordName": name, "recordType": "CPLMaster", "recordChangeTag": tag, "fields": fields });
        json!({ "zoneID": zone, "operations": [{ "operationType": "update", "record": record }] })
    };
    assert_eq!(browser.ask("private/records/modify", &record("m-B.JPG", &fields)).await.status, 400);
    let mut wrong = fields;
    wrong["resOriginalAltFileSize"]["value"] = json!(4);
    assert_eq!(browser.ask("private/records/modify", &record("m-A.JPG", &wrong)).await.status, 400);
    let complaints = fake.state().complaints.clone();
    assert!(complaints[0].contains("was sent for") && complaints[1].contains("size"), "{complaints:?}");
}

#[tokio::test]
async fn uploads_go_wrong_as_asked() {
    let (fake, browser) = start().await;
    let body = json!({ "zoneName": "PrimarySync", "assets": { "a": 4, "b": 4 } });
    let urls = browser.ask("photosupload/createUploadUrl", &body).await.json()["uploadUrls"].take();
    let (a, b) = (urls["a"].as_str().unwrap(), urls["b"].as_str().unwrap());
    tokio::join!(browser.send(a, b"1234"), browser.send(b, b"5678"));
    assert_eq!(fake.state().most_uploads, 2);

    fake.state().switches.upload_fault = Some(UploadFault::WrongSize);
    let receipt = browser.send(a, b"1234").await;
    assert_eq!(receipt["size"], 3);
    fake.state().switches.upload_fault = Some(UploadFault::WrongFingerprint);
    assert_ne!(browser.send(a, b"1234").await["fileChecksum"], fake_icloud::fingerprint(b"1234"));
    fake.assert_no_complaints();
    browser.put_asset("A.JPG", &receipt).await;
    assert!(fake.state().complaints.pop().unwrap().contains("doesn't match its file"));

    fake.state().switches.upload_fault = Some(UploadFault::Stalls);
    let stalled =
        browser.http.post(a).header("Origin", fake.home_url()).header("Referer", format!("{}/", fake.home_url()));
    let stalled = stalled.timeout(Duration::from_millis(100)).body("1234").send().await;
    assert!(stalled.unwrap_err().is_timeout());
    fake.state().switches.upload_fault = None;
    fake.assert_no_complaints();
    assert_eq!(browser.page(Method::POST, a, b"12345".to_vec()).await.status, 400);
    assert!(fake.state().complaints[0].contains("the file has 5 bytes, but 4 were announced"));
}

#[tokio::test]
async fn downloads_go_wrong_as_asked() {
    let (fake, browser) = start().await;
    let file: Vec<u8> = (0..=255).cycle().take(300_000).collect();
    fake.put_photo(PERSONAL, "A.JPG", &file);
    let master = fake.record(PERSONAL, "m-A.JPG").unwrap();
    let address = master["fields"]["resOriginalRes"]["value"]["downloadURL"].as_str().unwrap();
    let url = address.replace("${f}", "photo");
    let get = |fault: Option<DownloadFault>, limit: u64| {
        fake.state().switches.download_fault = fault;
        let request = browser.http.get(&url).timeout(Duration::from_millis(limit));
        async move {
            let answer = request.send().await.unwrap();
            assert_eq!(answer.status(), 200);
            answer.bytes().await
        }
    };
    assert_eq!(get(None, 5000).await.unwrap(), file);
    assert_eq!(get(Some(DownloadFault::Slow(5)), 5000).await.unwrap(), file);
    assert_eq!(get(Some(DownloadFault::Short), 5000).await.unwrap(), file[..299_999]);
    let other = get(Some(DownloadFault::OtherBytes), 5000).await.unwrap();
    assert!(other.len() == file.len() && other != file);
    let broken = get(Some(DownloadFault::EndsEarly), 5000).await.unwrap_err();
    assert!(!broken.is_timeout());
    assert!(get(Some(DownloadFault::Stalls), 300).await.unwrap_err().is_timeout());
    fake.assert_no_complaints();

    fake.state().switches.download_fault = None;
    assert_eq!(browser.page(Method::GET, &url, vec![]).await.status, 400, "with a cookie");
    assert_eq!(browser.http.get(address).send().await.unwrap().status(), 400, "without a name");
    assert_eq!(fake.state().complaints.len(), 2);
    assert_eq!(fake.count("download"), 8);
}
