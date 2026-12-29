use fake_icloud::{FakeICloud, PERSONAL};
use futures_util::future::join_all;
use pileus::photos::{FileBody, Upload};
use pileus::{ErrorKind, ICloud, RetryPolicy, Session};
use serde_json::{Value, json};

use crate::common::{builder, id, kind, libraries, sign_in_with, start};

/// Restores the session as a restarted program would.
fn restart(fake: &FakeICloud, icloud: &ICloud) -> ICloud {
    let session = Session::from_json(&icloud.session().to_json()).unwrap();
    builder(fake).restore(session).unwrap()
}

/// How often the session was checked, and how many were created.
fn sessions(fake: &FakeICloud) -> (u32, u32) {
    (fake.count("validate"), fake.count("accountLogin"))
}

#[tokio::test]
async fn a_restart_is_no_other_sign_in() {
    let (fake, icloud) = start().await;
    let restored = restart(&fake, &icloud);
    assert_eq!(sessions(&fake), (0, 1), "to restore a session sends nothing");
    libraries(&restored).await;
    restored.refresh().await.unwrap();
    assert_eq!(sessions(&fake), (2, 1));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn the_token_makes_a_new_session() {
    let (fake, icloud) = start().await;
    let mut stored: Value = serde_json::from_str(&icloud.session().to_json()).unwrap();
    stored["cookies"] = json!([]);
    let restored = builder(&fake).restore(Session::from_json(&stored.to_string()).unwrap()).unwrap();
    libraries(&restored).await;
    assert_eq!(sessions(&fake), (0, 2), "without cookies there is nothing to ask for");

    // Also in the middle of a call.
    fake.end_sessions();
    let before = icloud.session();
    libraries(&icloud).await;
    assert_eq!(sessions(&fake), (1, 3));
    assert_ne!(icloud.session(), before, "there is something new to store");
    fake.assert_no_complaints();
}

#[tokio::test]
async fn once_signed_out_somebody_has_to_sign_in() {
    let (fake, icloud) = start().await;
    fake.sign_out();
    assert_eq!(kind(icloud.photos().libraries().await), Some(ErrorKind::SignedOut));
    assert_eq!(kind(icloud.refresh().await), Some(ErrorKind::SignedOut));
    assert_eq!(sessions(&fake), (2, 3), "each asks once, and tries nothing again");
    for _ in 0..50 {
        let error = icloud.photos().libraries().await.unwrap_err();
        assert_eq!((error.kind(), error.operation()), (ErrorKind::SignedOut, "list the libraries"));
    }
    assert_eq!(sessions(&fake), (2, 3), "more attempts would look like an attack to Apple");

    let nobody = Session::from_json(r#"{"version": 1, "account": "someone@example.com"}"#).unwrap();
    let nobody = builder(&fake).restore(nobody).unwrap();
    assert_eq!(kind(nobody.refresh().await), Some(ErrorKind::SignedOut));
    assert_eq!(sessions(&fake), (2, 3), "there are no cookies to send");
    fake.assert_no_complaints();
}

#[test]
fn a_session_is_restored_without_a_runtime() {
    let session = Session::from_json(r#"{"version": 1, "account": "someone@example.com"}"#).unwrap();
    let icloud = ICloud::restore(session).unwrap();
    let _photos = icloud.photos();
    assert_eq!(icloud.apple_account(), "someone@example.com");
}

/// A 500 from `accountLogin` is not a sign-out.
#[tokio::test]
async fn a_bad_day_of_apple_does_not_mean_signed_out() {
    let fake = FakeICloud::start().await;
    let icloud = sign_in_with(builder(&fake).retry_policy(RetryPolicy::none())).await;
    fake.end_sessions();
    for operation in ["accountLogin", "validate"] {
        for status in [500, 503] {
            fake.fail_next(operation, 1, status, json!({}));
            let error = icloud.refresh().await.unwrap_err();
            assert_eq!((error.kind(), error.is_transient()), (ErrorKind::Busy, true), "{operation} {status}");
        }
    }
    icloud.refresh().await.unwrap();
    libraries(&icloud).await;
    assert_eq!(fake.state().sessions, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_at_once_share_one_refresh() {
    let (fake, icloud) = start().await;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", b"a photo");
    let (personal, _) = libraries(&icloud).await;
    let photo = id("IMG_0001.HEIC");

    for round in 1..=5 {
        fake.end_sessions();
        let found = join_all((0..20).map(|_| {
            let (personal, photo) = (personal.clone(), photo.clone());
            tokio::spawn(async move { personal.photo(&photo).await })
        }));
        for result in found.await {
            assert!(result.unwrap().unwrap().is_some());
        }
        assert_eq!(sessions(&fake), (round, 1 + round));
    }

    // After restoring, all calls wait for the same first check.
    let restored = restart(&fake, &icloud);
    let photos = restored.photos();
    for result in join_all((0..20).map(|_| photos.personal_library())).await {
        result.unwrap();
    }
    assert_eq!(sessions(&fake), (6, 6));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn calls_at_once_share_a_failed_refresh() {
    let (fake, icloud) = start().await;
    fake.sign_out();
    let photos = icloud.photos();
    for result in join_all((0..10).map(|_| photos.libraries())).await {
        assert_eq!(kind(result), Some(ErrorKind::SignedOut));
    }
    assert_eq!(sessions(&fake), (1, 2));
}

#[tokio::test]
async fn whoever_does_the_refresh_may_go_away() {
    let (fake, icloud) = start().await;
    fake.end_sessions();
    fake.stall_next("validate", 1);
    let (first, second) = (icloud.clone(), icloud.clone());
    let first = tokio::spawn(async move { first.refresh().await });
    while fake.count("validate") == 0 {
        tokio::task::yield_now().await;
    }
    let second = tokio::spawn(async move { second.refresh().await });
    tokio::task::yield_now().await;
    first.abort();
    second.await.unwrap().unwrap();
    assert_eq!(sessions(&fake), (2, 2));
}

/// A two-digit year must not make a cookie look expired.
#[tokio::test]
async fn cookies_with_old_dates() {
    let fake = FakeICloud::start().await;
    fake.state().switches.two_digit_years = true;
    let icloud = sign_in_with(builder(&fake)).await;
    libraries(&icloud).await;
    assert_eq!(sessions(&fake), (0, 1));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_request_that_met_the_end_of_a_session_goes_once_more() {
    let (fake, icloud) = start().await;
    let refused = json!({ "serverErrorCode": "AUTHENTICATION_FAILED" });
    fake.fail_next("zones/list", 1, 200, refused.clone());
    icloud.photos().personal_library().await.unwrap();
    assert_eq!((fake.count("zones/list"), sessions(&fake)), (2, (1, 1)));

    // Apple renews the session but still reports "signed out". Renewing it again for each photo would create a session
    // each time.
    fake.fail_next("zones/list", 2, 421, refused);
    fake.fail_next("validate", 1, 421, json!({}));
    for _ in 0..10 {
        assert_eq!(kind(icloud.photos().personal_library().await), Some(ErrorKind::SignedOut));
    }
    assert_eq!((fake.count("zones/list"), sessions(&fake)), (4, (2, 2)));
    icloud.refresh().await.unwrap();
    icloud.photos().personal_library().await.unwrap();
}

#[tokio::test]
async fn a_refresh_is_tried_again() {
    let (fake, icloud) = start().await;
    fake.fail_next("validate", 2, 503, json!({}));
    icloud.refresh().await.unwrap();
    assert_eq!(fake.count("validate"), 3);
}

/// Otherwise photos could go to someone else's account, also after a restart.
#[tokio::test]
async fn a_session_does_not_change_its_account() {
    let (fake, icloud) = start().await;
    let other = json!({
        "dsInfo": { "dsid": "99", "hsaVersion": 2 }, "hsaTrustedBrowser": true, "webservices": {},
    });
    let stored = icloud.session();
    let cookie = [("Set-Cookie", "S=of-somebody-else; Path=/"), ("X-Apple-Session-Token", "of-somebody-else")];
    for icloud in [icloud.clone(), restart(&fake, &icloud)] {
        fake.fail_next_with_headers("validate", 1, 200, &cookie, other.clone());
        assert_eq!(kind(icloud.refresh().await), Some(ErrorKind::SignedOut));
        let asked = fake.state().requests.len();
        assert_eq!(kind(icloud.photos().libraries().await), Some(ErrorKind::SignedOut));
        assert_eq!(fake.state().requests.len(), asked);
        assert_eq!(icloud.session(), stored, "nothing of the old session is kept");
    }
    icloud.refresh().await.unwrap();
    icloud.photos().libraries().await.unwrap();
    fake.assert_no_complaints();
}

#[tokio::test]
async fn servers_of_files_sign_nobody_in() {
    let (fake, icloud) = start().await;
    let personal = icloud.photos().personal_library().await.unwrap();
    let headers = [("X-Apple-Session-Token", "of somebody else"), ("X-Apple-TwoSV-Trust-Token", "of somebody else")];
    fake.fail_next_with_headers("bytes", 1, 200, &headers, json!({ "singleFile": { "receipt": "r" } }));
    let _ = personal.upload(Upload::new("IMG_0001.JPG", FileBody::from_bytes("a photo"))).await;
    assert!(!icloud.session().to_json().contains("of somebody else"));
}

/// Photo servers can't set session tokens.
#[tokio::test]
async fn only_the_servers_of_the_account_give_tokens() {
    let (fake, icloud) = start().await;
    let headers = [("X-Apple-Session-Token", "planted"), ("X-Apple-TwoSV-Trust-Token", "planted")];
    fake.fail_next_with_headers("records/lookup", 1, 200, &headers, json!({ "records": [] }));
    let (personal, _) = libraries(&icloud).await;
    let _ = personal.photo(&id("A")).await;
    assert!(!icloud.session().to_json().contains("planted"));
    fake.fail_next_with_headers("requestWebAccessState", 1, 200, &headers, json!({}));
    let _ = icloud.web_access().await;
    assert!(icloud.session().to_json().contains("planted"));
}

/// Only signing in again helps in these cases.
#[tokio::test]
async fn when_the_token_is_no_longer_enough() {
    let (fake, icloud) = start().await;
    fake.end_sessions();
    fake.fail_next("accountLogin", 1, 400, json!({ "error": "no" }));
    assert_eq!(kind(icloud.refresh().await), Some(ErrorKind::SignedOut));
    let second_factor = json!({ "dsInfo": { "dsid": "42", "hsaVersion": 2 }, "hsaTrustedBrowser": false });
    fake.fail_next("accountLogin", 1, 200, second_factor);
    assert_eq!(kind(icloud.refresh().await), Some(ErrorKind::SignedOut));
    icloud.refresh().await.unwrap();
    fake.assert_no_complaints();
}
