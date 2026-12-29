//! Signing in: the password proof, the second factor, trust and sessions.

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State as Extract;
use axum::http::header::{CONTENT_TYPE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD as BASE64};
use serde_json::{Value, json};

use crate::http::{Refusal, SESSION_COOKIE, comes_from, demand, has_session, header, json_of, list, text};
use crate::server::Server;
use crate::state::State;
use crate::{APPLE_ACCOUNT, CODE, KEY_ID, srp};

/// The challenge for the security key. Its base64url form differs from its Base64 form.
const KEY_CHALLENGE: &[u8] = &[0, 1, 2, 0xff];
const TRUST_TOKEN: &str = "X-Apple-TwoSV-Trust-Token";
const SESSION_TOKEN: &str = "X-Apple-Session-Token";
/// Decodes Base64 with or without padding.
const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

type Answer = Result<Response, Refusal>;

#[derive(Clone, Debug, PartialEq)]
enum Step {
    /// Started. The first attempt may have been refused.
    Asked,
    /// Waiting for the proof. Holds the client's public value.
    Begun(Vec<u8>),
    /// The password is correct. A second factor is required.
    SecondFactor,
    /// Signed in.
    Proven,
}

/// A sign-in in progress.
#[derive(Clone, Debug)]
pub(crate) struct SignIn {
    number: usize,
    /// The last `scnt` sent, which the client must echo.
    scnt: String,
    step: Step,
}

impl SignIn {
    fn session_id(&self) -> String {
        format!("session-{}", self.number)
    }

    fn challenge_id(&self) -> String {
        format!("c-{}", self.number)
    }

    /// Every response has a new `scnt`.
    fn answer(&mut self, answered: u64, response: impl IntoResponse) -> Response {
        self.scnt = format!("scnt-{}-{answered}", self.number);
        let headers = [("scnt", self.scnt.clone()), ("X-Apple-ID-Session-Id", self.session_id())];
        (headers, response).into_response()
    }
}

/// Checks the headers that Apple's sign-in page sends with every request.
fn is_the_widget(state: &State, headers: &HeaderMap, page: &str) -> Result<(), Refusal> {
    // Required by Apple since December 2026.
    let Some(frame) = header(headers, "X-Apple-Frame-Id") else {
        return Err(Refusal::Answer(503, Value::Null));
    };
    let said = header(headers, "X-Apple-OAuth-State");
    demand!(said == Some(frame), "X-Apple-OAuth-State is {said:?}, not {frame}, as the frame");
    for name in ["X-Apple-Widget-Key", "X-Apple-OAuth-Client-Id"] {
        demand!(header(headers, name).is_some_and(|key| key.len() == 64), "{name} is missing or malformed");
    }
    for (name, value) in [
        ("X-Apple-OAuth-Client-Type", "firstPartyAuth"),
        ("X-Apple-OAuth-Redirect-URI", &state.home),
        ("X-Apple-OAuth-Response-Mode", "web_message"),
        ("X-Apple-OAuth-Response-Type", "code"),
    ] {
        demand!(header(headers, name) == Some(value), "{name} is {:?}, not {value}", header(headers, name));
    }
    comes_from(headers, page)
}

/// The sign-in that a request continues.
fn go_on(state: &mut State, headers: &HeaderMap) -> Result<usize, Refusal> {
    let (scnt, session) = (header(headers, "scnt"), header(headers, "X-Apple-ID-Session-Id"));
    let found = state.sign_ins.iter().position(|s| scnt == Some(&s.scnt));
    let Some(found) = found else {
        return Err(Refusal::Complaint(format!("scnt is {scnt:?}, not the last one received")));
    };
    let right = state.sign_ins[found].session_id();
    demand!(session == Some(&right), "X-Apple-ID-Session-Id is {session:?}, not {right}");
    Ok(found)
}

/// A sign-in that waits for its second factor.
fn second_factor_of(state: &mut State, headers: &HeaderMap) -> Result<usize, Refusal> {
    let home = state.home.clone();
    is_the_widget(state, headers, &home)?;
    let found = go_on(state, headers)?;
    let step = &state.sign_ins[found].step;
    demand!(
        *step == Step::SecondFactor,
        "a second factor before the password was accepted, or after sign-in was complete"
    );
    Ok(found)
}

fn answer(state: &mut State, found: usize, response: impl IntoResponse) -> Response {
    let answered = state.next();
    state.sign_ins[found].answer(answered, response)
}

/// Creates a session token. `accountLogin` accepts it if it is `good`.
fn token(state: &mut State, good: bool) -> [(&'static str, String); 1] {
    let token = format!("token-{}", state.next());
    state.tokens.insert(token.clone(), good);
    [(SESSION_TOKEN, token)]
}

/// Apple's error format in the sign-in service.
fn sorry(code: i64, message: &str) -> Json<Value> {
    Json(json!({ "serviceErrors": [{ "code": code.to_string(), "message": message }], "hasError": true }))
}

pub(crate) async fn init(Extract(server): Extract<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Answer {
    let mut state = server.state();
    let page = state.root.clone();
    is_the_widget(&state, &headers, &page)?;
    let body = json_of(&body)?;
    text(&body, "accountName")?;
    let hex = state.switches.hex_password_hash;
    let protocol = if hex { "s2k_fo" } else { "s2k" };
    let protocols = list(&body, "protocols")?;
    demand!(protocols.iter().any(|p| p == protocol), "protocol {protocol} is not offered: {protocols:?}");
    let sent = BASE64.decode(text(&body, "a")?);
    let sent = sent.map_err(|_| Refusal::Complaint("a is not Base64".into()))?;
    demand!(srp::proofs(hex, &sent).is_some(), "a is a multiple of the prime");

    let found = match header(&headers, "scnt") {
        None => {
            let number = state.sign_ins.len();
            state.sign_ins.push(SignIn { number, scnt: String::new(), step: Step::Asked });
            if state.switches.first_try_refused {
                let words = sorry(-900_007, "Try again.");
                return Ok(answer(&mut state, number, (StatusCode::BAD_REQUEST, words)));
            }
            number
        }
        Some(scnt) => {
            let found = state.sign_ins.iter().position(|s| s.scnt == scnt);
            found.ok_or_else(|| Refusal::Complaint(format!("scnt is {scnt}, not the last one received")))?
        }
    };
    state.sign_ins[found].step = Step::Begun(sent);
    let words = json!({
        "iteration": srp::ROUNDS, "salt": BASE64.encode(srp::SALT), "protocol": protocol,
        "b": BASE64.encode(srp::public(hex)), "c": state.sign_ins[found].challenge_id(),
    });
    Ok(answer(&mut state, found, Json(words)))
}

pub(crate) async fn complete(Extract(server): Extract<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Answer {
    let mut state = server.state();
    let page = state.root.clone();
    is_the_widget(&state, &headers, &page)?;
    let body = json_of(&body)?;
    let found = go_on(&mut state, &headers)?;
    let Step::Begun(sent) = std::mem::replace(&mut state.sign_ins[found].step, Step::Asked) else {
        return Err(Refusal::Complaint("signin/complete before signin/init".into()));
    };
    let challenge = state.sign_ins[found].challenge_id();
    demand!(body["c"] == challenge, "c is {}, not {challenge}", body["c"]);
    let account = text(&body, "accountName")?;
    let (first, second) = (text(&body, "m1")?, text(&body, "m2")?);
    demand!(body["trustTokens"].is_array(), "trustTokens is not a list: {}", body["trustTokens"]);

    if state.switches.account_locked {
        let words = sorry(-20_209, "This Apple Account has been locked for security reasons.");
        return Ok(answer(&mut state, found, (StatusCode::FORBIDDEN, words)));
    }
    let proofs = srp::proofs(state.switches.hex_password_hash, &sent);
    let right = proofs.filter(|(clients, _)| account == APPLE_ACCOUNT && first == BASE64.encode(clients));
    let Some((_, apples)) = right else {
        let words = sorry(-20_101, "Check the account information you entered and try again.");
        return Ok(answer(&mut state, found, (StatusCode::UNAUTHORIZED, words)));
    };
    demand!(second == BASE64.encode(apples), "m1 is correct, but m2 is not");

    let shown = body["trustTokens"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let trusted = shown.into_iter().any(|token| state.trust_tokens.contains(token));
    if !trusted || state.switches.always_second_factor {
        state.sign_ins[found].step = Step::SecondFactor;
        let token = token(&mut state, false);
        return Ok(answer(&mut state, found, (StatusCode::CONFLICT, token, Json(json!({ "authType": "hsa2" })))));
    }
    state.sign_ins[found].step = Step::Proven;
    let repair = state.switches.repair_wanted;
    let token = token(&mut state, !repair);
    let status = if repair { StatusCode::PRECONDITION_FAILED } else { StatusCode::OK };
    Ok(answer(&mut state, found, (status, token, Json(json!({ "authType": "hsa2" })))))
}

/// Postpones the notice that Apple wants to show.
pub(crate) async fn repair(Extract(server): Extract<Arc<Server>>, headers: HeaderMap) -> Answer {
    let mut state = server.state();
    let home = state.home.clone();
    is_the_widget(&state, &headers, &home)?;
    let found = go_on(&mut state, &headers)?;
    demand!(state.sign_ins[found].step == Step::Proven, "repair/complete before the password was accepted");
    let token = token(&mut state, true);
    Ok(answer(&mut state, found, (token, Json(json!({})))))
}

/// The second factor's options: the trusted phones, and the challenge for a security key.
pub(crate) async fn factors(Extract(server): Extract<Arc<Server>>, headers: HeaderMap) -> Answer {
    let mut state = server.state();
    let found = second_factor_of(&mut state, &headers)?;
    let phone = |id: i64, digits: &str| {
        let number = format!("(•••) •••-••{digits}");
        json!({ "id": id, "obfuscatedNumber": number, "numberWithDialCode": format!("+1 {number}"), "pushMode": "sms" })
    };
    let phones = json!([phone(1, "12"), phone(2, "34")]);
    let key = state.switches.security_key.then(|| {
        json!({ "challenge": BASE64.encode(KEY_CHALLENGE), "rpId": "apple.com", "keyHandles": [BASE64.encode(KEY_ID)] })
    });
    if state.switches.factors_as_page {
        let args = json!({ "direct": { "twoSV": {
            "phoneNumberVerification": { "trustedPhoneNumbers": phones },
            "fsaVerification": key.map(|key| json!({ "fsaChallenge": key })),
        } } });
        let page = format!(
            "<!DOCTYPE html><html><body><script type=\"application/json\" class=\"boot_args\">\n{args}\n</script></body></html>"
        );
        return Ok(answer(&mut state, found, (StatusCode::CONFLICT, [(CONTENT_TYPE, "text/html")], page)));
    }
    let mut words = json!({ "trustedPhoneNumbers": phones, "securityCode": { "length": 6 } });
    if let Some(key) = key {
        words["fsaChallenge"] = key;
    }
    Ok(answer(&mut state, found, (StatusCode::CONFLICT, Json(words))))
}

fn gets_codes(state: &State) -> Result<(), Refusal> {
    demand!(!state.switches.security_key, "an account with a security key gets no codes");
    Ok(())
}

pub(crate) async fn send_code(Extract(server): Extract<Arc<Server>>, headers: HeaderMap) -> Answer {
    let mut state = server.state();
    let found = second_factor_of(&mut state, &headers)?;
    gets_codes(&state)?;
    if state.switches.codes_declined {
        let words = Json(json!({ "serviceErrors": [], "hasError": true }));
        return Ok(answer(&mut state, found, (StatusCode::PRECONDITION_FAILED, words)));
    }
    state.codes_requested += 1;
    Ok(answer(&mut state, found, Json(json!({ "securityCode": { "length": 6 } }))))
}

pub(crate) async fn send_text(Extract(server): Extract<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Answer {
    let mut state = server.state();
    let found = second_factor_of(&mut state, &headers)?;
    gets_codes(&state)?;
    let phone = phone_in(&json_of(&body)?)?;
    state.texts_sent.push(phone);
    Ok(answer(&mut state, found, Json(json!({ "phoneNumber": { "id": phone }, "mode": "sms" }))))
}

fn phone_in(body: &Value) -> Result<i64, Refusal> {
    demand!(body["mode"] == "sms", "mode is {}, not sms", body["mode"]);
    let id = body["phoneNumber"]["id"].as_i64().filter(|id| [1, 2].contains(id));
    id.ok_or_else(|| Refusal::Complaint(format!("the account has no phone {}", body["phoneNumber"])))
}

pub(crate) async fn take_code(Extract(server): Extract<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Answer {
    let mut state = server.state();
    let found = second_factor_of(&mut state, &headers)?;
    gets_codes(&state)?;
    check_code(&mut state, found, &json_of(&body)?)
}

pub(crate) async fn take_texted_code(Extract(server): Extract<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Answer {
    let mut state = server.state();
    let found = second_factor_of(&mut state, &headers)?;
    gets_codes(&state)?;
    let body = json_of(&body)?;
    let phone = phone_in(&body)?;
    demand!(state.texts_sent.contains(&phone), "a code for phone {phone}, to which none was sent");
    check_code(&mut state, found, &body)
}

fn check_code(state: &mut State, found: usize, body: &Value) -> Answer {
    if text(&body["securityCode"], "code")? != CODE {
        let words = json!({
            "service_errors": [{ "code": "-21669", "message": "Incorrect verification code." }], "hasError": true,
        });
        return Ok(answer(state, found, (StatusCode::BAD_REQUEST, Json(words))));
    }
    state.sign_ins[found].step = Step::Proven;
    let status = crate::http::status(state.switches.right_code_status);
    if status == StatusCode::NO_CONTENT {
        return Ok(answer(state, found, status));
    }
    Ok(answer(state, found, (status, Json(json!({ "securityCode": { "valid": true } })))))
}

/// The signature of the account's security key. `authenticator_data` can be any bytes, and `client_data_hash` is the
/// SHA-256 of the client data.
pub fn sign_with_key(authenticator_data: &[u8], client_data_hash: &[u8]) -> Vec<u8> {
    srp::hash(&[b"the security key of the fake", authenticator_data, client_data_hash])
}

pub(crate) async fn take_key(Extract(server): Extract<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Answer {
    let mut state = server.state();
    let found = second_factor_of(&mut state, &headers)?;
    demand!(state.switches.security_key, "the account has no security key");
    let body = json_of(&body)?;
    let bytes = |name: &str| {
        let bytes = LENIENT.decode(text(&body, name)?);
        bytes.map_err(|_| Refusal::Complaint(format!("{name} is not Base64")))
    };
    demand!(bytes("challenge")? == KEY_CHALLENGE, "the challenge is wrong: {}", body["challenge"]);
    demand!(bytes("credentialID")? == KEY_ID, "the credentialID is wrong: {}", body["credentialID"]);
    demand!(body["rpId"] == "apple.com", "rpId is {}, not apple.com", body["rpId"]);
    let client_data = bytes("clientData")?;
    let client = json_of(&client_data)?;
    // Browsers use base64url without padding.
    let expected = [("type", "webauthn.get"), ("challenge", "AAEC_w"), ("origin", state.root.as_str())];
    for (name, value) in expected {
        demand!(client[name] == value, "{name} in clientData is {}, not {value}", client[name]);
    }
    let right = sign_with_key(&bytes("authenticatorData")?, &srp::hash(&[&client_data]));
    if bytes("signatureData")? != right {
        let words = sorry(-20_210, "The security key could not be verified.");
        return Ok(answer(&mut state, found, (StatusCode::FORBIDDEN, words)));
    }
    state.sign_ins[found].step = Step::Proven;
    let status = crate::http::status(state.switches.right_code_status);
    Ok(answer(&mut state, found, (status, Json(json!({})))))
}

/// Trusts the client, which also lets its token start a session.
pub(crate) async fn trust(Extract(server): Extract<Arc<Server>>, headers: HeaderMap) -> Answer {
    let mut state = server.state();
    let home = state.home.clone();
    is_the_widget(&state, &headers, &home)?;
    let found = go_on(&mut state, &headers)?;
    demand!(state.sign_ins[found].step == Step::Proven, "2sv/trust before the second factor was accepted");
    let trust = format!("trust-{}", state.next());
    state.trust_tokens.insert(trust.clone());
    let token = token(&mut state, true);
    Ok(answer(&mut state, found, (StatusCode::NO_CONTENT, token, [(TRUST_TOKEN, trust)])))
}

/// Describes the account and the URLs of its services.
fn account(state: &State) -> Json<Value> {
    let mut services = serde_json::Map::new();
    for name in ["ckdatabasews", "photosupload", "sharedlibrary", "drivews"] {
        if !state.switches.missing_services.contains(name) {
            let here = format!("{}/services/{name}", state.root);
            let url = state.switches.service_addresses.get(name).cloned().unwrap_or(here);
            services.insert(name.into(), json!({ "url": url, "status": "active" }));
        }
    }
    Json(json!({
        "dsInfo": { "dsid": state.switches.account_id, "hsaVersion": 2, "appleId": APPLE_ACCOUNT },
        "hsaTrustedBrowser": true, "hsaChallengeRequired": false, "webservices": services,
    }))
}

fn signed_out() -> Refusal {
    Refusal::Answer(421, json!({ "success": false, "error": "Invalid session token" }))
}

pub(crate) async fn account_login(Extract(server): Extract<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Answer {
    let mut state = server.state();
    comes_from(&headers, &state.home)?;
    let body = json_of(&body)?;
    let token = text(&body, "dsWebAuthToken")?;
    demand!(body["trustToken"].is_string(), "trustToken is not a string: {}", body["trustToken"]);
    let Some(good) = state.tokens.get(token).copied() else { return Err(signed_out()) };
    if let Some(domain) = &state.switches.other_region {
        return Ok(Json(json!({ "domainToUse": domain })).into_response());
    }
    if !good || !body["trustToken"].as_str().is_some_and(|trust| state.trust_tokens.contains(trust)) {
        let words = json!({
            "dsInfo": { "dsid": state.switches.account_id, "hsaVersion": 2 }, "hsaTrustedBrowser": false, "hsaChallengeRequired": true,
            "webservices": {},
        });
        return Ok(Json(words).into_response());
    }
    state.sessions += 1;
    let value = format!("\"v=2:t=s{}==\"", state.sessions);
    let end = if state.switches.two_digit_years { "; Expires=Wed, 21-Oct-65 07:28:00 GMT" } else { "" };
    let mut response = account(&state).into_response();
    for cookie in [
        format!("{SESSION_COOKIE}={value}; Path=/; HttpOnly{end}"),
        // These three test the client's cookie handling. See `check_cookies`.
        format!("{SETUP_ONLY}=1; Path=/setup; HttpOnly"),
        format!("{FOREIGN}=1; Domain=example.com; Path=/"),
        format!("{EXPIRED}=1; Path=/; Expires=Thu, 01-Jan-1970 00:00:00 GMT"),
    ] {
        let value = HeaderValue::from_str(&cookie).expect("letters and digits");
        response.headers_mut().append(SET_COOKIE, value);
    }
    state.cookies.insert(value, true);
    Ok(response)
}

const SETUP_ONLY: &str = "FAKE-SETUP-ONLY";
const FOREIGN: &str = "FAKE-FOREIGN";
const EXPIRED: &str = "FAKE-EXPIRED";

/// Rejects cookies that a browser wouldn't send to this path.
pub(crate) fn check_cookies(path: &str, headers: &HeaderMap) -> Result<(), Refusal> {
    for (name, _) in crate::http::cookies(headers) {
        demand!(name != FOREIGN, "a cookie of example.com was sent");
        demand!(name != EXPIRED, "an expired cookie was sent");
        demand!(name != SETUP_ONLY || path.starts_with("/setup/"), "a cookie for /setup was sent to {path}");
    }
    Ok(())
}

/// Shared by both session checks, which are sent with the body `null`.
fn asks_about_the_session(state: &State, headers: &HeaderMap, body: &[u8]) -> Result<(), Refusal> {
    comes_from(headers, &state.home)?;
    demand!(body == b"null", "the body is not null");
    if has_session(state, headers)? { Ok(()) } else { Err(signed_out()) }
}

pub(crate) async fn validate(Extract(server): Extract<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Answer {
    let state = server.state();
    asks_about_the_session(&state, &headers, &body)?;
    Ok(account(&state).into_response())
}

pub(crate) async fn web_access(Extract(server): Extract<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Answer {
    let state = server.state();
    asks_about_the_session(&state, &headers, &body)?;
    let words = json!({
        "isWebAccessAllowed": state.switches.web_access,
        "isICDRSDisabled": state.switches.advanced_data_protection,
    });
    Ok(Json(words).into_response())
}
