//! Signing in and sessions.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use fake_icloud::{APPLE_ACCOUNT, CODE, FakeICloud, KEY_ID, PASSWORD, sign_with_key};
use reqwest::Method;
use serde_json::{Value, json};

use crate::browser::{Browser, hash};

fn code(code: &str) -> Value {
    json!({ "securityCode": { "code": code } })
}

const CODE_PATH: &str = "/verify/trusteddevice/securitycode";

#[tokio::test]
async fn a_password_and_a_code_make_a_session() {
    let fake = FakeICloud::start().await;
    let mut browser = Browser::new(&fake);
    assert_eq!(browser.password("wrong").await.status, 401);
    // A new sign-in starts over, with its first attempt refused again.
    assert_eq!(browser.password(PASSWORD).await.status, 409);
    assert_eq!((fake.count("signin/init"), fake.count("signin/complete")), (4, 2));

    let half = browser.log_in().await;
    assert_eq!((half.status, half.json()["hsaChallengeRequired"] == true), (200, true), "the code is missing");
    assert_eq!(browser.auth(Method::PUT, CODE_PATH, Value::Null).await.status, 200);
    let wrong = browser.auth(Method::POST, CODE_PATH, code("000000")).await;
    assert_eq!((wrong.status, &wrong.json()["service_errors"][0]["code"]), (400, &json!("-21669")));
    assert_eq!(browser.auth(Method::POST, CODE_PATH, code(CODE)).await.status, 204);
    browser.auth(Method::GET, "/2sv/trust", Value::Null).await;
    assert_eq!(browser.log_in().await.json()["dsInfo"]["dsid"], "42");
    assert_eq!(fake.state().sessions, 1);
    assert_eq!(fake.state().codes_requested, 1);

    // A trusted client only needs the password.
    let mut again = Browser { trust: browser.trust.clone(), ..Browser::new(&fake) };
    fake.state().switches.hex_password_hash = true;
    assert_eq!(again.password(PASSWORD).await.status, 200);
    fake.state().switches.always_second_factor = true;
    assert_eq!(again.password(PASSWORD).await.status, 409);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn a_code_can_come_as_a_text() {
    let fake = FakeICloud::start().await;
    let mut browser = Browser::new(&fake);
    browser.password(PASSWORD).await;
    let phones = browser.auth(Method::GET, "", Value::Null).await;
    assert_eq!((phones.status, &phones.json()["trustedPhoneNumbers"][1]["id"]), (409, &json!(2)));
    fake.state().switches.factors_as_page = true;
    let page = String::from_utf8(browser.auth(Method::GET, "", Value::Null).await.body).unwrap();
    assert!(page.contains("boot_args") && page.contains("trustedPhoneNumbers"));

    let phone = json!({ "phoneNumber": { "id": 2 }, "mode": "sms" });
    let mut texted = phone.clone();
    texted["securityCode"] = json!({ "code": CODE });
    assert_eq!(browser.auth(Method::POST, "/verify/phone/securitycode", texted.clone()).await.status, 400);
    assert!(fake.state().complaints[0].contains("to which none was sent"));
    assert_eq!(browser.auth(Method::PUT, "/verify/phone", phone).await.status, 200);
    fake.state().switches.right_code_status = 409;
    let answer = browser.auth(Method::POST, "/verify/phone/securitycode", texted).await;
    assert_eq!((answer.status, &answer.json()["securityCode"]["valid"]), (409, &json!(true)));
    assert_eq!(fake.state().texts_sent, [2]);
}

#[tokio::test]
async fn a_security_key_signs_what_a_browser_writes() {
    let fake = FakeICloud::start().await;
    fake.state().switches.security_key = true;
    let mut browser = Browser::new(&fake);
    browser.password(PASSWORD).await;
    let asked = browser.auth(Method::GET, "", Value::Null).await.json()["fsaChallenge"].take();
    assert_eq!(asked, json!({ "challenge": "AAEC/w==", "rpId": "apple.com", "keyHandles": ["q83v"] }));
    let origin = fake.auth_url().trim_end_matches("/auth");
    let client = json!({ "type": "webauthn.get", "challenge": "AAEC_w", "origin": origin }).to_string();
    let answer = |signature: Vec<u8>| {
        json!({
            "challenge": "AAEC/w", "clientData": BASE64.encode(&client), "signatureData": BASE64.encode(signature),
            "authenticatorData": BASE64.encode([1, 2, 3]), "credentialID": BASE64.encode(KEY_ID), "rpId": "apple.com",
        })
    };
    let path = "/verify/security/key";
    assert_eq!(browser.auth(Method::POST, path, answer(vec![1])).await.status, 403);
    let right = sign_with_key(&[1, 2, 3], &hash(&[client.as_bytes()]));
    assert_eq!(browser.auth(Method::POST, path, answer(right)).await.status, 204);
    assert_eq!(browser.auth(Method::GET, "/2sv/trust", Value::Null).await.status, 204);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn sessions_end_and_are_renewed() {
    let fake = FakeICloud::start().await;
    let mut browser = Browser::signed_in(&fake).await;
    assert_eq!(browser.setup("validate", &Value::Null).await.status, 200);
    fake.end_sessions();
    assert_eq!(browser.setup("validate", &Value::Null).await.status, 421);
    let refused = browser.ask("private/zones/list", &Value::Null).await;
    assert_eq!((refused.status, &refused.json()["serverErrorCode"]), (421, &json!("AUTHENTICATION_FAILED")));
    assert_eq!(browser.log_in().await.status, 200);
    assert_eq!(browser.ask("private/zones/list", &Value::Null).await.status, 200);
    assert_eq!(fake.state().sessions, 2);
    fake.sign_out();
    assert_eq!(browser.log_in().await.status, 421);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn an_account_can_be_unusual() {
    let fake = FakeICloud::start().await;
    let mut browser = Browser::signed_in(&fake).await;
    let access = browser.setup("requestWebAccessState", &Value::Null).await.json();
    assert_eq!(access, json!({ "isWebAccessAllowed": true, "isICDRSDisabled": false }));

    fake.state().switches.missing_services.insert("ckdatabasews".into());
    let services = browser.setup("validate", &Value::Null).await.json()["webservices"].take();
    assert!(services["ckdatabasews"].is_null() && services["photosupload"]["url"].is_string());

    fake.state().switches.repair_wanted = true;
    assert_eq!(browser.password(PASSWORD).await.status, 412);
    assert_eq!(browser.log_in().await.json()["hsaChallengeRequired"], true, "something is still to be shown");
    assert_eq!(browser.auth(Method::POST, "/repair/complete", json!({})).await.status, 200);
    assert_eq!(browser.log_in().await.json()["hsaChallengeRequired"], false);

    fake.state().switches.other_region = Some("icloud.com.cn".into());
    assert_eq!(browser.log_in().await.json(), json!({ "domainToUse": "icloud.com.cn" }));
    fake.state().switches.account_locked = true;
    assert_eq!(browser.password(PASSWORD).await.status, 403);
    fake.assert_no_complaints();
}

#[tokio::test]
async fn what_no_client_may_do_is_written_down() {
    let fake = FakeICloud::start().await;
    let mut browser = Browser::new(&fake);
    let bare = browser.http.post(format!("{}/signin/init", fake.auth_url())).send().await.unwrap();
    assert_eq!(bare.status(), 503, "without its frame, as Apple does");
    fake.assert_no_complaints();

    let last = |words: &str| {
        let complaint = fake.state().complaints.pop().unwrap();
        assert!(complaint.contains(words), "{complaint}");
    };
    let sends_it = json!({ "accountName": APPLE_ACCOUNT, "password": PASSWORD });
    assert_eq!(browser.auth(Method::POST, "/signin/init", sends_it).await.status, 400);
    last("the password itself was sent");
    browser.password(PASSWORD).await;
    assert_eq!(browser.auth(Method::GET, "/2sv/trust", Value::Null).await.status, 400);
    last("before the second factor");
    browser.scnt = Some("another".into());
    assert_eq!(browser.auth(Method::GET, "", Value::Null).await.status, 400);
    last("scnt");
    assert_eq!(browser.setup("elsewhere", &Value::Null).await.status, 400);
    last("unknown endpoint: POST /setup/elsewhere");
    assert_eq!(browser.page(Method::GET, &format!("{}/validate", fake.setup_url()), vec![]).await.status, 400);
    last("unknown endpoint: GET /setup/validate");

    let mut browser = Browser::signed_in(&fake).await;
    browser.cookie = None;
    browser.ask("private/zones/list", &Value::Null).await;
    last("no session cookie");
    browser.cookie = Some("FAKE-FOREIGN=1".into());
    browser.setup("validate", &Value::Null).await;
    last("example.com");
    let caught = std::panic::catch_unwind(|| {
        fake.state().complaints.push("something".into());
        fake.assert_no_complaints();
    });
    assert!(caught.is_err());
}

#[tokio::test]
async fn answers_can_be_planned() {
    let fake = FakeICloud::start().await;
    let browser = Browser::signed_in(&fake).await;
    fake.fail_next_with_headers("validate", 2, 503, &[("Retry-After", "7")], "<html>".into());
    fake.lose_next("validate", 1);
    // Planned responses take precedence over checks.
    let foreign = Browser { cookie: Some("FAKE-FOREIGN=1".into()), ..browser.clone() };
    fake.fail_next("accountLogin", 1, 500, Value::Null);
    assert_eq!(foreign.setup("accountLogin", &Value::Null).await.status, 500);
    for _ in 0..2 {
        let planned = browser.setup("validate", &Value::Null).await;
        assert_eq!((planned.status, planned.header("Retry-After").as_deref()), (503, Some("7")));
        assert_eq!(planned.body, b"<html>");
    }
    let url = format!("{}/validate", fake.setup_url());
    assert!(browser.http.post(&url).send().await.is_err(), "the connection breaks");
    fake.state().complaints.clear();
    assert_eq!(browser.setup("validate", &Value::Null).await.status, 200);
    assert_eq!(fake.count("validate"), 4);

    fake.stall_next("validate", 1);
    let short = std::time::Duration::from_millis(100);
    assert!(browser.http.post(&url).timeout(short).send().await.unwrap_err().is_timeout());
    fake.assert_no_complaints();
}

#[tokio::test]
#[should_panic(expected = "call state() once per statement")]
async fn whoever_keeps_the_state_hears_about_it() {
    let fake = FakeICloud::start().await;
    let _kept = fake.state();
    fake.count("validate");
}

#[tokio::test]
async fn it_runs_until_the_last_handle_is_gone() {
    let fake = FakeICloud::start().await;
    let (other, url) = (fake.clone(), format!("{}/state", fake.control_url()));
    let get = || async { reqwest::Client::new().get(&url).send().await };
    drop(fake);
    assert!(get().await.is_ok());
    drop(other);
    for _ in 0..100 {
        if get().await.is_err() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("it still answers");
}
