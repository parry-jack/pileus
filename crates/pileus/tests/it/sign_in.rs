use fake_icloud::{APPLE_ACCOUNT, CODE, FakeICloud, KEY_ID, PASSWORD, sign_with_key};
use pileus::{CodeDelivery, ErrorKind, SecurityKeyAssertion, SignIn, WebAccess};
use serde_json::json;

use crate::common::{builder, code_challenge, kind, sign_in_with, start};

#[tokio::test]
async fn with_a_code() {
    let fake = FakeICloud::start().await;
    let challenge = code_challenge(builder(&fake)).await;
    assert_eq!(challenge.request_code().await.unwrap(), CodeDelivery::Sent);
    assert_eq!(kind(challenge.submit_code("000000").await), Some(ErrorKind::WrongCode));
    let icloud = challenge.submit_code(" 123 456 ").await.unwrap();
    assert_eq!(icloud.apple_account(), APPLE_ACCOUNT);
    assert_eq!(icloud.session().apple_account(), APPLE_ACCOUNT);
    assert_eq!(fake.count("signin/init"), 2, "the first one is refused with -900007");
    assert_eq!(fake.state().sessions, 1);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn with_a_text_message() {
    let fake = FakeICloud::start().await;
    fake.state().switches.factors_as_page = true;
    let challenge = code_challenge(builder(&fake)).await;
    let phone = &challenge.phone_numbers()[0];
    challenge.request_sms(phone).await.unwrap();
    assert_eq!(fake.state().texts_sent, [phone.id()]);
    assert_eq!(kind(challenge.submit_sms_code(phone, "000000").await), Some(ErrorKind::WrongCode));
    challenge.submit_sms_code(phone, CODE).await.unwrap();

    fake.fail_next("verify/phone", 1, 503, json!({}));
    assert_eq!(kind(challenge.request_sms(phone).await), Some(ErrorKind::Busy));
    fake.assert_no_complaints();
}

#[tokio::test]
async fn right_codes_come_back_with_strange_statuses() {
    for status in [200, 204, 409, 412] {
        let fake = FakeICloud::start().await;
        fake.state().switches.right_code_status = status;
        sign_in_with(builder(&fake)).await;
        fake.assert_no_complaints();
    }
}

#[tokio::test]
async fn with_a_security_key() {
    let fake = FakeICloud::start().await;
    fake.state().switches.security_key = true;
    let SignIn::SecurityKeyRequired(challenge) = builder(&fake).sign_in(APPLE_ACCOUNT, PASSWORD).await.unwrap() else {
        panic!("no key is wanted")
    };
    assert_eq!(challenge.relying_party_id(), "apple.com");
    assert_eq!(challenge.credential_ids(), [KEY_ID]);
    assert!(challenge.client_data().starts_with(br#"{"type":"webauthn.get","challenge":"#));

    let sign = |hash: &[u8; 32]| {
        let authenticator_data = vec![1, 2, 3];
        let signature = sign_with_key(&authenticator_data, hash);
        SecurityKeyAssertion::new(KEY_ID.to_vec(), authenticator_data, signature)
    };
    let rejected = challenge.submit(sign(&[0; 32])).await;
    assert_eq!(kind(rejected), Some(ErrorKind::SecurityKeyRejected));
    // Apple accepts a signature only once. If a later step fails, only that step is repeated.
    fake.state().switches.right_code_status = 412;
    fake.fail_next("2sv/trust", 1, 503, json!({}));
    let tries = fake.count("verify/security/key");
    assert_eq!(kind(challenge.submit(sign(challenge.client_data_hash())).await), Some(ErrorKind::Busy));
    challenge.submit(sign(&[0; 32])).await.unwrap();
    assert_eq!(fake.count("verify/security/key"), tries + 1);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn what_apple_says_against_it() {
    let fake = FakeICloud::start().await;
    let sign_in = async |password: &str| kind(builder(&fake).sign_in(APPLE_ACCOUNT, password).await);
    assert_eq!(sign_in("wrong").await, Some(ErrorKind::WrongPassword));
    assert_eq!(sign_in("").await, Some(ErrorKind::InvalidInput));
    assert_eq!(kind(builder(&fake).sign_in(" ", PASSWORD).await), Some(ErrorKind::InvalidInput));

    fake.fail_next("signin/init", 1, 503, json!({}));
    assert_eq!(sign_in(PASSWORD).await, Some(ErrorKind::Busy));
    fake.fail_next("signin/init", 1, 403, json!({}));
    assert_eq!(sign_in(PASSWORD).await, Some(ErrorKind::WrongPassword));
    fake.fail_next("signin/init", 2, 400, json!({ "serviceErrors": [{ "code": "-900007" }] }));
    assert_eq!(sign_in(PASSWORD).await, Some(ErrorKind::Refused), "only once");

    fake.state().switches.other_region = Some("icloud.com.cn".into());
    let error = code_challenge(builder(&fake)).await.submit_code(CODE).await.unwrap_err();
    assert_eq!((error.kind(), error.domain()), (ErrorKind::OtherRegion, Some("icloud.com.cn")));
    assert_eq!(fake.state().sessions, 0);
    fake.assert_no_complaints();
}

/// Attempts are limited per account, even with a new builder each time.
#[tokio::test]
async fn guesses_do_not_reach_apple() {
    let fake = FakeICloud::start().await;
    let sign_in = async |password: &str| builder(&fake).sign_in(APPLE_ACCOUNT, password).await;
    for _ in 0..3 {
        assert_eq!(kind(sign_in("wrong").await), Some(ErrorKind::WrongPassword));
    }
    let asked = fake.state().requests.len();
    let error = sign_in(PASSWORD).await.unwrap_err();
    assert_eq!((error.kind(), error.is_transient()), (ErrorKind::TooManyTries, false));
    assert!((4..=5).contains(&error.retry_after().unwrap().as_secs()));
    assert_eq!(fake.state().requests.len(), asked);
    // Other accounts are not affected.
    assert_eq!(kind(builder(&fake).sign_in("other@example.com", "wrong").await), Some(ErrorKind::WrongPassword));

    // A locked account is limited at once.
    let fake = FakeICloud::start().await;
    fake.state().switches.account_locked = true;
    let sign_in = async || builder(&fake).sign_in(APPLE_ACCOUNT, PASSWORD).await;
    assert_eq!(kind(sign_in().await), Some(ErrorKind::AccountLocked));
    fake.state().switches.account_locked = false;
    assert_eq!(kind(sign_in().await), Some(ErrorKind::TooManyTries));

    let fake = FakeICloud::start().await;
    let challenge = code_challenge(builder(&fake)).await;
    for _ in 0..3 {
        assert_eq!(kind(challenge.submit_code("000000").await), Some(ErrorKind::WrongCode));
    }
    assert_eq!(kind(challenge.submit_code(CODE).await), Some(ErrorKind::TooManyTries));
}

#[tokio::test]
async fn what_apple_wants_to_show_can_wait() {
    let (fake, icloud) = start().await;
    fake.state().switches.repair_wanted = true;
    let sign_in = builder(&fake).trusted_by(&icloud.session()).sign_in(APPLE_ACCOUNT, PASSWORD).await.unwrap();
    assert!(matches!(sign_in, SignIn::Complete(_)));
    assert_eq!(fake.count("repair/complete"), 1);
    fake.assert_no_complaints();
}

/// The password hash `s2k_fo`, which some accounts use.
#[tokio::test]
async fn the_other_protocol() {
    let fake = FakeICloud::start().await;
    fake.state().switches.hex_password_hash = true;
    sign_in_with(builder(&fake)).await;
    fake.assert_no_complaints();
}

/// A failed sign-in to another account must keep the existing session.
#[tokio::test]
async fn a_failed_sign_in_touches_no_other_session() {
    let (fake, icloud) = start().await;
    let session = icloud.session();
    for (account, password) in [("other@example.com", "wrong"), (APPLE_ACCOUNT, "wrong")] {
        let result = builder(&fake).trusted_by(&session).sign_in(account, password).await;
        assert_eq!(kind(result), Some(ErrorKind::WrongPassword));
    }
    assert_eq!(icloud.session(), session);
    assert_eq!(icloud.photos().libraries().await.unwrap().len(), 2);
    assert_eq!(fake.state().sessions, 1);
}

#[tokio::test]
async fn an_earlier_session_needs_no_second_factor() {
    let (fake, icloud) = start().await;
    let session = icloud.session();
    let trusted = async |account: &str| builder(&fake).trusted_by(&session).sign_in(account, PASSWORD).await;
    let Ok(SignIn::Complete(again)) = trusted(APPLE_ACCOUNT).await else { panic!("a code is wanted") };
    assert_eq!(again.photos().libraries().await.unwrap().len(), 2);
    assert_eq!(fake.state().sessions, 2);

    // A code can also be requested when the program is already trusted.
    fake.state().switches.always_second_factor = true;
    let Ok(SignIn::CodeRequired(challenge)) = trusted(APPLE_ACCOUNT).await else { panic!("no code is wanted") };
    challenge.submit_code(CODE).await.unwrap();
    fake.assert_no_complaints();
}

/// Errors when requesting a code or trust must be reported.
#[tokio::test]
async fn an_error_is_no_success() {
    let fake = FakeICloud::start().await;
    let challenge = code_challenge(builder(&fake)).await;
    for (status, expected) in [(503, ErrorKind::Busy), (500, ErrorKind::Busy), (401, ErrorKind::SignedOut)] {
        fake.fail_next("verify/trusteddevice/securitycode", 1, status, json!({}));
        assert_eq!(kind(challenge.request_code().await), Some(expected), "{status}");
    }
    fake.state().switches.codes_declined = true;
    assert_eq!(challenge.request_code().await.unwrap(), CodeDelivery::Declined);

    for (status, expected) in [(500, ErrorKind::Busy), (403, ErrorKind::Refused)] {
        fake.fail_next("2sv/trust", 1, status, json!({}));
        assert_eq!(kind(challenge.submit_code(CODE).await), Some(expected), "{status}");
    }
    assert_eq!(fake.state().sessions, 0);

    // Apple accepted the code, so only the failed step is repeated.
    let codes = fake.count("verify/trusteddevice/securitycode");
    challenge.submit_code(CODE).await.unwrap();
    assert_eq!(fake.count("verify/trusteddevice/securitycode"), codes);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn what_the_web_gets_to_see() {
    let (fake, icloud) = start().await;
    assert_eq!(icloud.web_access().await.unwrap(), WebAccess::Allowed);
    fake.state().switches.advanced_data_protection = true;
    assert_eq!(icloud.web_access().await.unwrap(), WebAccess::ApprovalRequired);
    fake.state().switches.web_access = false;
    assert_eq!(icloud.web_access().await.unwrap(), WebAccess::Disabled);
    fake.assert_no_complaints();
}
