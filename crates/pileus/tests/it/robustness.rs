//! Unexpected responses return errors and never panic, and nothing is sent to an untrusted URL.

use fake_icloud::{APPLE_ACCOUNT, FakeICloud, PASSWORD, PERSONAL};
use pileus::photos::{
    Album, AlbumId, Download, FileBody, PhotoFile, Photos, RawUpload, Upload, UploadJob, UploadOutcome,
};
use pileus::{ErrorKind, ICloud, SignIn};
use serde_json::{Value, json};

use crate::common::{builder, code_challenge, id, kind, libraries, start};

/// Unexpected responses.
fn nonsense() -> [Value; 9] {
    [
        json!(null),
        json!("<html>"),
        json!([]),
        json!({}),
        json!(7),
        json!({ "records": [null, 7, {}], "zones": [null, 7], "tokens": 3, "operations": [null, 7], "webservices": [] }),
        json!({ "records": {}, "zones": [{ "records": [[]], "syncToken": 5 }], "dsInfo": { "dsid": [] } }),
        json!({ "singleFile": { "size": -1, "fileChecksum": 3 }, "uploadUrls": [], "response": 5 }),
        json!({ "salt": 1, "b": "é", "iteration": -5, "protocol": "s2k", "hsaTrustedBrowser": true }),
    ]
}

fn assert_understood(error: Option<ErrorKind>, operation: &str, answer: &Value) {
    if let Some(kind) = error {
        let expected = [
            ErrorKind::UnexpectedAnswer,
            // The response doesn't mention the photo.
            ErrorKind::NotFound,
            ErrorKind::ServiceClosed,
            // The session is checked and then renewed, both without success.
            ErrorKind::SignedOut,
            // The content doesn't match the record.
            ErrorKind::Incomplete,
        ];
        assert!(expected.contains(&kind), "{operation} with {answer}: {kind:?}");
    }
}

#[tokio::test]
async fn strange_answers_to_a_sign_in() {
    let fake = FakeICloud::start().await;
    fake.state().switches.first_try_refused = false;
    for operation in ["signin/init", "auth"] {
        for answer in nonsense() {
            fake.fail_next(operation, 1, 200, answer.clone());
            let result = builder(&fake).sign_in(APPLE_ACCOUNT, PASSWORD).await;
            if operation == "auth" {
                // If a security key isn't mentioned, a code is assumed.
                assert!(matches!(result, Ok(SignIn::CodeRequired(_))), "{answer}: {result:?}");
            } else {
                assert_eq!(kind(result), Some(ErrorKind::UnexpectedAnswer), "{answer}");
            }
        }
    }
    let challenge = code_challenge(builder(&fake)).await;
    for answer in nonsense() {
        fake.fail_next("accountLogin", 1, 200, answer.clone());
        let result = challenge.submit_code(fake_icloud::CODE).await;
        assert_understood(kind(result), "accountLogin", &answer);
    }
}

#[tokio::test]
async fn strange_answers_to_everything_else() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", b"a photo");
    let photo = [id("IMG_0001.HEIC")];
    let upload = || Upload::new("IMG_0002.HEIC", FileBody::from_bytes("another photo"));
    let raw = || RawUpload::new("com.adobe.raw-image", 1, 1, FileBody::from_bytes("raw"));
    let UploadOutcome::Created(job) = personal.upload(upload()).await.unwrap() else { panic!("it is new") };

    for answer in nonsense() {
        for operation in [
            "validate",
            "requestWebAccessState",
            "zones/list",
            "records/lookup",
            "records/modify",
            "changes/zone",
            "assets/upload",
            "createUploadUrl",
            "bytes",
            "putAsset",
            "uploadStatus",
            "sharedlibrary/move",
            "download",
        ] {
            let before = fake.count(operation);
            fake.fail_next(operation, 1, 200, answer.clone());
            let results = match operation {
                "validate" => vec![kind(icloud.refresh().await)],
                "requestWebAccessState" => vec![kind(icloud.web_access().await)],
                "zones/list" => vec![kind(icloud.photos().personal_library().await)],
                "records/lookup" => vec![kind(personal.photo(&photo[0]).await)],
                "records/modify" => {
                    let favorite = !personal.photo(&photo[0]).await.unwrap().unwrap().is_favorite;
                    vec![kind(personal.set_favorite(&photo, favorite).await.into_result())]
                }
                "changes/zone" => vec![kind(personal.changes(None).await)],
                "assets/upload" => vec![kind(personal.attach_raw(&photo[0], raw()).await)],
                "createUploadUrl" | "bytes" | "putAsset" => vec![kind(personal.upload(upload()).await)],
                "uploadStatus" => vec![kind(job.status().await)],
                "sharedlibrary/move" => vec![kind(personal.move_to(&shared, &photo).await.into_result())],
                _ => {
                    let download = personal.download(&photo[0], PhotoFile::Original).await.unwrap();
                    vec![kind(download.bytes().await)]
                }
            };
            assert!(fake.count(operation) > before, "{operation} was not asked for");
            assert!(
                results[0].is_some() || operation == "changes/zone" || operation == "validate",
                "{operation} {answer}"
            );
            results.into_iter().for_each(|error| assert_understood(error, operation, &answer));
        }
    }
    fake.assert_no_complaints();
}

#[tokio::test]
async fn addresses_from_apple_must_be_its_own() {
    let (fake, icloud) = start().await;
    let (personal, _) = libraries(&icloud).await;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", b"a photo");
    for address in ["http://example.com/x", "https://example.com/x", "ftp://example.com", "nonsense", ""] {
        let resource = json!({ "resOriginalRes": { "value": { "downloadURL": address }, "type": "ASSETID" } });
        fake.change_record(PERSONAL, "m-IMG_0001.HEIC", resource.as_object().unwrap());
        let result = personal.download(&id("IMG_0001.HEIC"), PhotoFile::Original).await;
        assert_eq!(kind(result), Some(ErrorKind::UnexpectedAnswer), "{address}");
    }
    let services = [("photosupload".to_owned(), "https://example.com".to_owned())];
    fake.state().switches.service_addresses.extend(services);
    icloud.refresh().await.unwrap();
    let upload = Upload::new("IMG_0002.HEIC", FileBody::from_bytes("another photo"));
    assert_eq!(kind(personal.upload(upload).await), Some(ErrorKind::UnexpectedAnswer));
}

/// The Python package runs all futures on a multi-threaded runtime.
#[tokio::test]
async fn futures_can_go_to_other_threads() {
    fn check<T: Send + Sync + 'static>() {}
    fn future<F: Future + Send>(future: F) -> F {
        future
    }
    check::<ICloud>();
    check::<Photos>();
    check::<Download>();
    check::<FileBody>();
    check::<UploadJob>();
    check::<Album>();
    check::<SignIn>();
    check::<pileus::Error>();

    let (_fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    let photo = id("nobody");
    let _ = tokio::spawn(async move {
        let _ = future(icloud.refresh()).await;
        let _ = future(icloud.web_access()).await;
        let _ = future(personal.changes(None)).await;
        let _ = future(personal.photos(&[])).await;
        let _ = future(personal.upload(Upload::new("", FileBody::from_bytes("")))).await;
        let _ = future(personal.attach_raw(&photo, RawUpload::new("", 0, 0, FileBody::from_bytes("")))).await;
        let _ = future(personal.copy_raw(&photo, &photo)).await;
        let _ = future(personal.move_to(&shared, &[])).await;
        let _ = future(personal.set_favorite(&[], true)).await;
        let _ = future(personal.download(&photo, PhotoFile::Raw)).await;
        let _ = future(icloud.photos().album(&AlbumId::random())).await;
        if let Ok(album) = future(icloud.photos().create_album(&AlbumId::random(), "Holiday")).await {
            let _ = future(album.add(&[])).await;
            let _ = future(album.remove(&[])).await;
            let _ = future(album.delete()).await;
        }
    })
    .await;
}

#[tokio::test]
async fn an_answer_that_is_too_long() {
    let (fake, icloud) = start().await;
    let page = |filler: usize| json!({ "zones": [], "filler": "x".repeat(filler) });
    fake.fail_next("zones/list", 1, 200, page(15 * 1024 * 1024));
    icloud.photos().libraries().await.unwrap();
    fake.fail_next("zones/list", 1, 200, page(17 * 1024 * 1024));
    assert_eq!(kind(icloud.photos().libraries().await), Some(ErrorKind::UnexpectedAnswer));
}

/// A redirect could expose the cookies to another host.
#[tokio::test]
async fn redirects_lead_nowhere() {
    let (fake, icloud) = start().await;
    let (validated, asked) = (fake.count("validate"), fake.state().requests.len());
    let elsewhere = format!("{}/validate", fake.setup_url());
    fake.fail_next_with_headers("zones/list", 1, 302, &[("Location", &elsewhere)], json!({}));
    let error = icloud.photos().libraries().await.unwrap_err();
    assert_eq!((error.kind(), error.status()), (ErrorKind::Refused, Some(302)));
    assert_eq!((fake.count("validate"), fake.state().requests.len()), (validated, asked + 1));
}

/// Runs another test in a process of its own, because environment variables are global.
#[test]
fn a_proxy_does_not_see_what_stays_on_this_machine() {
    let mut test = std::process::Command::new(std::env::current_exe().unwrap());
    test.args(["sign_in::with_a_code", "--exact"]);
    for name in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        // A port on which nothing listens.
        test.env(name, "http://127.0.0.1:9");
    }
    for name in ["NO_PROXY", "no_proxy", "REQUEST_METHOD"] {
        test.env_remove(name);
    }
    let output = test.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && text.contains("1 passed"), "{text}");
}
