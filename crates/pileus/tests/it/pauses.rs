//! Rate limits.

use std::time::{Duration, Instant};

use fake_icloud::{APPLE_ACCOUNT, PASSWORD, PERSONAL};
use futures_util::future::join_all;
use pileus::photos::{FileBody, PhotoFile, RawUpload, Upload};
use pileus::{ErrorKind, RetryPolicy};
use serde_json::json;

use crate::common::{builder, id, kind, libraries, sign_in_with, start};

const SECOND: Duration = Duration::from_secs(1);

/// A rate limit applies to all calls, not only the one that received it.
#[tokio::test]
async fn all_calls_wait_as_long_as_apple_says() {
    let fake = fake_icloud::FakeICloud::start().await;
    let patient = RetryPolicy::default().initial_delay(Duration::from_millis(1)).max_delay(5 * SECOND);
    let icloud = sign_in_with(builder(&fake).retry_policy(patient)).await;
    let (personal, _) = libraries(&icloud).await;
    fake.put_photo(PERSONAL, "A", b"a photo");
    for (status, headers, body) in [
        (429, vec![("Retry-After", "1")], json!({})),
        (503, vec![], json!({ "serverErrorCode": "TRY_AGAIN_LATER", "retryAfter": 1 })),
        (200, vec![], json!({ "records": [{ "recordName": "A", "serverErrorCode": "THROTTLED", "retryAfter": 1 }] })),
    ] {
        fake.fail_next_with_headers("records/lookup", 1, status, &headers, body);
        let requests = || fake.state().requests.len();
        let (before, begin) = (requests(), Instant::now());
        let told = tokio::spawn({
            let personal = personal.clone();
            async move { personal.photo(&id("A")).await.unwrap().unwrap() }
        });
        while requests() == before {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let others = tokio::spawn(join_all((0..5).map(|_| {
            let icloud = icloud.clone();
            async move { icloud.photos().libraries().await.unwrap() }
        })));
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(requests(), before + 1, "{status}: a request during the pause");
        told.await.unwrap();
        others.await.unwrap();
        assert!(begin.elapsed() >= SECOND, "{status}");
    }
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_long_pause_ends_calls_at_once() {
    let (fake, icloud) = start().await;
    let (personal, shared) = libraries(&icloud).await;
    fake.put_photo(PERSONAL, "A", b"a photo");
    let photo = [id("A")];
    fake.fail_next_with_headers("sharedlibrary/move", 1, 429, &[("Retry-After", "1")], json!({}));
    let error = personal.move_to(&shared, &photo).await.into_result().unwrap_err();
    assert_eq!((error.kind(), error.status(), error.retry_after()), (ErrorKind::Busy, Some(429), Some(SECOND)));

    let requests = || fake.state().requests.len();
    let before = requests();
    let error = personal.photo(&photo[0]).await.unwrap_err();
    assert_eq!((error.kind(), error.status()), (ErrorKind::Busy, None));
    assert!(error.retry_after().unwrap() <= SECOND);
    assert_eq!(kind(icloud.refresh().await), Some(ErrorKind::Busy));
    assert_eq!(kind(shared.set_favorite(&photo, true).await.into_result()), Some(ErrorKind::Busy));
    assert_eq!(requests(), before, "nothing was sent");

    tokio::time::sleep(SECOND).await;
    personal.move_to(&shared, &photo).await.into_result().unwrap();
    fake.assert_no_complaints();
}

/// A call with several requests waits between them.
#[tokio::test]
async fn a_pause_holds_inside_of_a_call_too() {
    let fake = fake_icloud::FakeICloud::start().await;
    let patient = RetryPolicy::default().initial_delay(Duration::from_millis(1)).max_delay(5 * SECOND);
    let icloud = sign_in_with(builder(&fake).retry_policy(patient)).await;
    let (personal, _) = libraries(&icloud).await;
    for name in ["A", "B"] {
        fake.put_photo(PERSONAL, name, b"a photo");
    }
    let quiet_for_a_second = async |sent: u32, count: &dyn Fn() -> u32| {
        while count() < sent {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(count(), sent, "a request during the pause");
    };

    // Between checking the session and creating a new one.
    fake.fail_next_with_headers("validate", 1, 421, &[("Retry-After", "1")], json!({}));
    let logins = fake.count("accountLogin");
    let count = || fake.count("validate") + fake.count("accountLogin");
    let sent = count() + 1;
    let (result, ()) = tokio::join!(icloud.refresh(), quiet_for_a_second(sent, &count));
    result.unwrap();
    assert_eq!(fake.count("accountLogin"), logins + 1);

    // Between looking up the records and changing them. The longest duration counts.
    let busy =
        |name: &str, seconds: f64| json!({ "recordName": name, "serverErrorCode": "THROTTLED", "retryAfter": seconds });
    for records in [
        json!([busy("A", 1.0), { "recordName": "B", "recordType": "CPLAsset", "recordChangeTag": "0", "fields": {} }]),
        json!([busy("A", 1.0), busy("B", 0.01)]),
        json!([busy("A", 0.01), busy("B", 1.0)]),
    ] {
        fake.fail_next("records/lookup", 1, 200, json!({ "records": records }));
        let count = || fake.count("records/lookup") + fake.count("records/modify");
        let sent = count() + 1;
        let ids = [id("A"), id("B")];
        let (outcome, ()) = tokio::join!(personal.set_favorite(&ids, true), quiet_for_a_second(sent, &count));
        outcome.into_result().unwrap();
        personal.set_favorite(&ids, false).await.into_result().unwrap();
    }
}

/// A missing file must not delay other requests, but a busy file server must.
#[tokio::test]
async fn servers_of_files_and_pauses() {
    let (fake, icloud) = start().await;
    fake.put_photo(PERSONAL, "A", b"a photo");
    let (personal, _) = libraries(&icloud).await;
    let days = [("Retry-After", "9999999")];
    fake.fail_next_with_headers("download", 1, 404, &days, json!({}));
    assert_eq!(kind(personal.download(&id("A"), PhotoFile::Original).await), Some(ErrorKind::Refused));
    icloud.photos().libraries().await.unwrap();

    fake.fail_next_with_headers("bytes", 1, 503, &days, json!({}));
    let raw = RawUpload::new("com.adobe.raw-image", 2, 1, FileBody::from_bytes("a raw"));
    assert_eq!(kind(personal.attach_raw(&id("A"), raw).await), Some(ErrorKind::Busy));
    let before = fake.state().requests.len();
    let error = icloud.photos().libraries().await.unwrap_err();
    assert!(error.kind() == ErrorKind::Busy && error.retry_after().unwrap() > 86_000 * SECOND);
    assert_eq!(fake.state().requests.len(), before);
}

#[tokio::test]
async fn signing_in_waits_too() {
    let fake = fake_icloud::FakeICloud::start().await;
    // A new builder each time: the limit belongs to the account.
    let sign_in = || builder(&fake).sign_in(APPLE_ACCOUNT, PASSWORD);
    fake.fail_next_with_headers("signin/init", 1, 503, &[("Retry-After", "1")], json!({}));
    for _ in 0..5 {
        let error = sign_in().await.unwrap_err();
        assert!(error.kind() == ErrorKind::Busy && error.retry_after().unwrap() <= SECOND);
    }
    assert_eq!(fake.count("signin/init"), 1);
    // Another account isn't affected.
    let other = builder(&fake).sign_in("other@example.com", PASSWORD).await;
    assert_eq!(kind(other), Some(ErrorKind::WrongPassword));
    tokio::time::sleep(SECOND).await;
    sign_in().await.unwrap();
    fake.assert_no_complaints();
}

/// Each service reports the duration in a different place.
#[tokio::test]
async fn a_pause_counts_wherever_apple_writes_it() {
    let throttled = json!({ "recordName": "A", "serverErrorCode": "THROTTLED", "retryAfter": 30 });
    let answers = [
        ("sharedlibrary/move", json!({ "batchError": throttled, "operations": [] })),
        ("sharedlibrary/move", json!({ "operations": [{ "movedRecord": throttled }] })),
        ("putAsset", json!([{ "response": { "status": 429, "retryAfter": 30 } }])),
    ];
    for (operation, answer) in answers {
        let (fake, icloud) = start().await;
        let (personal, shared) = libraries(&icloud).await;
        fake.put_photo(PERSONAL, "A", b"a photo");
        fake.fail_next(operation, 1, 200, answer);
        let result = if operation == "putAsset" {
            personal.upload(Upload::new("B.JPG", FileBody::from_bytes("another photo"))).await.map(drop)
        } else {
            personal.move_to(&shared, &[id("A")]).await.into_result()
        };
        let error = result.unwrap_err();
        assert_eq!((error.kind(), error.retry_after()), (ErrorKind::Busy, Some(30 * SECOND)), "{operation}");
        let before = fake.state().requests.len();
        assert_eq!(kind(personal.photo(&id("A")).await), Some(ErrorKind::Busy), "{operation}");
        assert_eq!(fake.state().requests.len(), before, "{operation}: Apple was asked again at once");
    }
}

/// The limit can also begin between getting a file's URL and downloading it.
#[tokio::test]
async fn a_download_waits_too() {
    let (fake, icloud) = start().await;
    fake.put_photo(PERSONAL, "A", b"a photo");
    let (personal, _) = libraries(&icloud).await;
    let throttled = json!({ "serverErrorCode": "THROTTLED", "retryAfter": 30 });
    let answer = json!({ "records": [fake.record(PERSONAL, "m-A").unwrap()], "zones": [throttled] });
    fake.fail_next("records/lookup", 1, 200, answer);
    assert_eq!(kind(personal.download(&id("A"), PhotoFile::Original).await), Some(ErrorKind::Busy));
    assert_eq!(fake.count("download"), 0);
}
