//! The sign-in of icloud.com:
//!
//! 1. `signin/init` and `signin/complete` verify the password with SRP.
//! 2. The status 409 means that Apple wants a second factor: a code or a security key.
//! 3. `2sv/trust` returns a trust token. With it, the next sign-ins need no second factor for some weeks.
//! 4. `accountLogin` creates the session, and returns the URLs of the services.
//!
//! The order and the headers are ported from `auth.rs` of [Fuji](https://github.com/muimidev/fuji), © 2026 inane.tools,
//! under the MIT licence (see `licenses/Fuji.txt`). Some answers of Apple are handled as in icloudpd.

pub(crate) mod cookies;
mod security_key;
pub(crate) mod session;
mod srp;

use std::collections::HashMap;
use std::fmt;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use reqwest::Method;
use reqwest::header::{ACCEPT, CONTENT_TYPE, ORIGIN, REFERER};
use serde_json::{Value, json};
use zeroize::Zeroizing;

pub use security_key::SecurityKeyAssertion;
pub use session::Session;

use crate::client::ICloud;
use crate::error::{Error, ErrorKind, Result, harmless};
use crate::retry::Tries;
use crate::transport::{Answer, Transport};
use session::SharedSession;
use srp::SrpClient;

/// The OAuth client id of icloud.com.
const WIDGET_KEY: &str = "d39ba9916b7251055b22c7f910e2ea796ee65e98b2ddecea8f5dde8d9d1a815d";
const JSON: &str = "application/json, text/javascript";
/// Apple can refuse `signin/init` once with this code. The next try works.
const TRY_ONCE_MORE: &str = "-900007";
/// Apple's code for a wrong code.
const WRONG_CODE: i64 = -21669;
/// The accepted number of PBKDF2 rounds. Apple uses about 20,000. With far fewer, the proof would allow guessing the
/// password offline; far more would block this machine.
const ITERATIONS: RangeInclusive<u32> = 1_000..=5_000_000;
/// The minimum length of the salt, against precomputed tables.
const MIN_SALT: usize = 8;

const SIGN_IN: &str = "sign in";

/// The result of a sign-in with a password.
#[derive(Debug)]
#[non_exhaustive]
pub enum SignIn {
    /// Signed in, without a second factor.
    Complete(ICloud),
    /// Apple asks for a code.
    CodeRequired(CodeChallenge),
    /// Apple asks for a security key. Such accounts get no codes.
    SecurityKeyRequired(SecurityKeyChallenge),
}

/// A sign-in that needs a code. After a wrong code you can submit another one.
///
/// If a submit fails with a transient error, submit the same code again: the sign-in continues where it stopped.
///
/// ```no_run
/// # async fn example() -> pileus::Result<()> {
/// use pileus::{ICloud, SignIn};
///
/// let icloud = match ICloud::sign_in("someone@example.com", "password").await? {
///     SignIn::Complete(icloud) => icloud,
///     SignIn::CodeRequired(challenge) => {
///         challenge.request_code().await?;
///         challenge.submit_code("123456").await?
///     }
///     _ => panic!("this account has security keys"),
/// };
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct CodeChallenge {
    attempt: Arc<Attempt>,
    phone_numbers: Vec<PhoneNumber>,
}

/// The result of [`CodeChallenge::request_code`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CodeDelivery {
    /// The person's devices show a code.
    Sent,
    /// Apple sends no code now. Some accounts get one as soon as the password is accepted. An iPhone also shows one in
    /// Settings > \[name\] > Sign-In & Security > Two-Factor Authentication > Get Verification Code.
    Declined,
}

/// A phone number that can receive a code by text message.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PhoneNumber {
    id: i64,
    masked: String,
}

impl PhoneNumber {
    /// Apple's id for this phone number.
    pub fn id(&self) -> i64 {
        self.id
    }

    /// The phone number with all but its last digits hidden.
    pub fn masked(&self) -> &str {
        &self.masked
    }
}

/// A sign-in that needs a security key.
///
/// This library cannot use the key itself. Pass [`relying_party_id`](Self::relying_party_id),
/// [`credential_ids`](Self::credential_ids) and [`client_data_hash`](Self::client_data_hash) to
/// `authenticatorGetAssertion` of CTAP2. WebAuthn in a browser does not work, since a browser only signs for the site
/// it shows.
#[derive(Clone)]
pub struct SecurityKeyChallenge {
    attempt: Arc<Attempt>,
    request: Arc<security_key::Request>,
}

impl fmt::Debug for CodeChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeChallenge").finish_non_exhaustive()
    }
}

impl fmt::Debug for SecurityKeyChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecurityKeyChallenge").finish_non_exhaustive()
    }
}

impl CodeChallenge {
    /// Asks Apple to show a code on the person's devices.
    ///
    /// # Errors
    ///
    /// If Apple is busy or cannot be reached, or if the sign-in is too old. [`CodeDelivery::Declined`] is not an error.
    pub async fn request_code(&self) -> Result<CodeDelivery> {
        let operation = "request a code";
        let path = "/verify/trusteddevice/securitycode";
        let answer = self.attempt.send(operation, Method::PUT, path, JSON, None).await?;
        if answer.is_success() {
            return Ok(CodeDelivery::Sent);
        }
        let error = answer.refusal(operation);
        if error.kind() == ErrorKind::Refused && answer.status < 500 { Ok(CodeDelivery::Declined) } else { Err(error) }
    }

    /// Finishes the sign-in with the code from a device.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::WrongCode`]. You can submit another one.
    pub async fn submit_code(&self, code: &str) -> Result<ICloud> {
        let body = json!({ "securityCode": { "code": without_white_space(code) } });
        self.attempt.submit_code("/verify/trusteddevice/securitycode", &body).await
    }

    /// The phone numbers that can receive a code by text message.
    pub fn phone_numbers(&self) -> &[PhoneNumber] {
        &self.phone_numbers
    }

    /// Sends a code by text message.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Refused`], for example after too many messages.
    pub async fn request_sms(&self, phone: &PhoneNumber) -> Result<()> {
        let operation = "request a text message";
        let body = json!({ "phoneNumber": { "id": phone.id }, "mode": "sms" });
        let answer = self.attempt.send(operation, Method::PUT, "/verify/phone", JSON, Some(&body)).await?;
        if answer.is_success() { Ok(()) } else { Err(answer.refusal(operation)) }
    }

    /// Finishes the sign-in with the code sent to this phone.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::WrongCode`]. You can submit another one.
    pub async fn submit_sms_code(&self, phone: &PhoneNumber, code: &str) -> Result<ICloud> {
        let code = without_white_space(code);
        let body = json!({ "phoneNumber": { "id": phone.id }, "securityCode": { "code": code }, "mode": "sms" });
        self.attempt.submit_code("/verify/phone/securitycode", &body).await
    }
}

impl SecurityKeyChallenge {
    /// The relying party, `apple.com`.
    pub fn relying_party_id(&self) -> &str {
        &self.request.relying_party_id
    }

    /// The keys that are registered for this account.
    pub fn credential_ids(&self) -> &[Vec<u8>] {
        &self.request.credential_ids
    }

    /// The WebAuthn client data, as JSON.
    pub fn client_data(&self) -> &[u8] {
        self.request.client_data.as_bytes()
    }

    /// The SHA-256 of [`client_data`](Self::client_data), which the key signs.
    pub fn client_data_hash(&self) -> &[u8; 32] {
        &self.request.client_data_hash
    }

    /// Finishes the sign-in with the signature.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::SecurityKeyRejected`] if Apple rejects it.
    pub async fn submit(&self, assertion: SecurityKeyAssertion) -> Result<ICloud> {
        let operation = "submit the answer of a security key";
        if self.attempt.verified.load(Ordering::Relaxed) {
            return self.attempt.trust().await;
        }
        let body = self.request.answer(&assertion);
        let answer = self.attempt.send(operation, Method::POST, "/verify/security/key", JSON, Some(&body)).await?;
        // As with codes, 409 and 412 do not mean that it was wrong.
        if !answer.is_success() && !matches!(answer.status, 409 | 412) {
            let error = answer.refusal(operation);
            let rejected = error.kind() == ErrorKind::Refused;
            return Err(if rejected { error.with_kind(ErrorKind::SecurityKeyRejected) } else { error });
        }
        self.attempt.trust().await
    }
}

/// A sign-in in progress. It has its own session, so a failure does not affect any other.
struct Attempt {
    transport: Arc<Transport>,
    session: SharedSession,
    echoes: Mutex<Echoes>,
    codes: Tries,
    /// Whether Apple has accepted the second factor. It accepts none twice, so if a later step fails, the next try
    /// starts after it.
    verified: AtomicBool,
}

/// Headers of an answer that the next request of the sign-in has to repeat.
#[derive(Default)]
struct Echoes {
    scnt: Option<String>,
    session_id: Option<String>,
}

/// Signs in. `session` is new, or an earlier one of the same account.
pub(crate) async fn sign_in(transport: Arc<Transport>, session: Session, password: &str) -> Result<SignIn> {
    let attempt = Attempt {
        transport,
        session: SharedSession::new(session),
        echoes: Mutex::default(),
        codes: Tries::default(),
        verified: AtomicBool::new(false),
    };
    let restraint = attempt.transport.restraint.clone();
    let _turn = restraint.passwords.next(SIGN_IN, attempt.transport.retry).await?;
    let result = Arc::new(attempt).prove_password(password).await;
    restraint.passwords.note(&result);
    result
}

impl Attempt {
    fn echoes(&self) -> MutexGuard<'_, Echoes> {
        self.echoes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn prove_password(self: Arc<Self>, password: &str) -> Result<SignIn> {
        let account = self.session.lock().apple_account().to_owned();
        let (srp, init) = self.init(&account).await?;
        let challenge = read_challenge(&init)?;
        // Many PBKDF2 rounds, so not on a runtime thread.
        let proof = tokio::task::spawn_blocking({
            let (account, password) = (account.clone(), Zeroizing::new(password.to_owned()));
            move || srp.prove(&account, &password, &challenge)
        });
        let proof =
            proof.await.ok().flatten().ok_or_else(|| Error::unexpected(SIGN_IN, "the SRP parameters are invalid"))?;

        let trust_tokens: Vec<_> = self.session.lock().trust_token().map(str::to_owned).into_iter().collect();
        let body = json!({
            "accountName": account,
            "c": init["c"],
            "m1": BASE64.encode(proof.client),
            "m2": BASE64.encode(proof.server),
            "rememberMe": true,
            "trustTokens": trust_tokens,
        });
        let path = "/signin/complete?isRememberMeEnabled=true";
        let answer = self.send(SIGN_IN, Method::POST, path, JSON, Some(&body)).await?;
        match answer.status {
            409 => self.second_factor().await,
            // Apple wants to show something, such as new terms. Postpone it: icloud.com will show it again. If Apple
            // does not allow that, the next request fails.
            412 => {
                tracing::info!(operation = SIGN_IN, "Apple has a message for this account at icloud.com");
                self.send(SIGN_IN, Method::POST, "/repair/complete", JSON, Some(&json!({}))).await?;
                self.finish_password().await
            }
            401 => Err(Error::new(ErrorKind::WrongPassword, SIGN_IN)),
            403 => Err(Error::new(ErrorKind::AccountLocked, SIGN_IN)),
            _ if answer.is_success() => self.finish_password().await,
            _ => Err(answer.refusal(SIGN_IN)),
        }
    }

    /// Sends `A`, and returns Apple's challenge.
    async fn init(&self, account: &str) -> Result<(SrpClient, Value)> {
        let mut first = true;
        loop {
            let srp = SrpClient::new().map_err(|e| Error::io(SIGN_IN, e))?;
            let body = json!({
                "a": BASE64.encode(srp.public()),
                "accountName": account,
                "protocols": ["s2k", "s2k_fo"],
            });
            let answer = self.send(SIGN_IN, Method::POST, "/signin/init", JSON, Some(&body)).await?;
            match answer.status {
                _ if answer.is_success() => return Ok((srp, answer.json())),
                400 if first && answer.body.contains(TRY_ONCE_MORE) => first = false,
                401 | 403 => return Err(Error::new(ErrorKind::WrongPassword, SIGN_IN)),
                _ => return Err(answer.refusal(SIGN_IN)),
            }
        }
    }

    async fn finish_password(self: Arc<Self>) -> Result<SignIn> {
        match log_in(&self.transport, SIGN_IN, &self.session).await? {
            Login::Complete(account) => Ok(SignIn::Complete(self.finish(account))),
            Login::SecondFactorRequired => self.second_factor().await,
        }
    }

    /// Asks which second factor Apple wants.
    async fn second_factor(self: Arc<Self>) -> Result<SignIn> {
        let answer = self.send(SIGN_IN, Method::GET, "", "application/json", None).await?;
        // 409 is the usual status here.
        if !answer.is_success() && answer.status != 409 {
            return Err(answer.refusal(SIGN_IN));
        }
        let factors = read_factors(&answer.body);
        Ok(match security_key::Request::from_factors(&factors, &self.transport.endpoints.auth_origin())? {
            Some(request) => {
                SignIn::SecurityKeyRequired(SecurityKeyChallenge { attempt: self, request: Arc::new(request) })
            }
            None => SignIn::CodeRequired(CodeChallenge { attempt: self, phone_numbers: read_phone_numbers(&factors) }),
        })
    }

    async fn submit_code(&self, path: &str, body: &Value) -> Result<ICloud> {
        let operation = "submit a code";
        if self.verified.load(Ordering::Relaxed) {
            return self.trust().await;
        }
        let _turn = self.codes.next(operation, self.transport.retry).await?;
        let answer = self.send(operation, Method::POST, path, JSON, Some(body)).await?;
        let result = read_verdict(operation, &answer);
        self.codes.note(&result);
        result?;
        self.trust().await
    }

    /// Requests trust, so that the next sign-in needs no second factor, and creates the session.
    async fn trust(&self) -> Result<ICloud> {
        self.verified.store(true, Ordering::Relaxed);
        let answer = self.send(SIGN_IN, Method::GET, "/2sv/trust", JSON, None).await?;
        if !answer.is_success() {
            return Err(answer.refusal(SIGN_IN));
        }
        match log_in(&self.transport, SIGN_IN, &self.session).await? {
            Login::Complete(account) => Ok(self.finish(account)),
            Login::SecondFactorRequired => Err(Error::unexpected(SIGN_IN, "it asks for a second factor again")),
        }
    }

    fn finish(&self, account: Account) -> ICloud {
        ICloud::signed_in(self.transport.clone(), self.session.get(), account)
    }

    async fn send(
        &self,
        operation: &'static str,
        method: Method,
        path: &str,
        accept: &'static str,
        body: Option<&Value>,
    ) -> Result<Answer> {
        let endpoints = &self.transport.endpoints;
        // The SRP requests come from the sign-in frame, the others from the page around it.
        let page = if path.starts_with("/signin/") { endpoints.auth_origin() } else { endpoints.home().to_owned() };
        let session = self.session.get();
        let mut request = self
            .transport
            .request(method, &format!("{}{path}", endpoints.auth()))
            .header(ACCEPT, accept)
            .header(CONTENT_TYPE, "application/json")
            .header("X-Apple-Widget-Key", WIDGET_KEY)
            .header("X-Apple-OAuth-Client-Id", WIDGET_KEY)
            .header("X-Apple-OAuth-Client-Type", "firstPartyAuth")
            .header("X-Apple-OAuth-Redirect-URI", endpoints.home())
            .header("X-Apple-OAuth-Require-Grant-Code", "true")
            .header("X-Apple-OAuth-Response-Mode", "web_message")
            .header("X-Apple-OAuth-Response-Type", "code")
            .header(REFERER, format!("{page}/"))
            .header(ORIGIN, page)
            .header("X-Apple-OAuth-State", session.client_id())
            // Since December 2026, Apple answers 503 without this.
            .header("X-Apple-Frame-Id", session.client_id());
        {
            let echoes = self.echoes();
            for (name, value) in [("scnt", &echoes.scnt), ("X-Apple-ID-Session-Id", &echoes.session_id)] {
                if let Some(value) = value {
                    request = request.header(name, value);
                }
            }
        }
        if let Some(body) = body {
            request = request.body(body.to_string());
        }
        let answer = self.transport.send(operation, request, session.cookies()).await?;

        self.session.lock().update(&answer);
        let mut echoes = self.echoes();
        if let Some(value) = session::header(&answer, "scnt") {
            echoes.scnt = Some(value);
        }
        if let Some(value) = session::header(&answer, "X-Apple-ID-Session-Id") {
            echoes.session_id = Some(value);
        }
        drop(echoes);
        Ok(answer)
    }
}

/// The URLs of an account's services.
pub(crate) struct Account {
    /// Apple's id of the account, `dsid`.
    pub id: String,
    services: HashMap<String, String>,
}

impl Account {
    /// The URL of a service, without a trailing slash.
    pub(crate) fn service(&self, operation: &'static str, name: &str) -> Result<&str> {
        let address = self.services.get(name).ok_or_else(|| Error::new(ErrorKind::ServiceClosed, operation))?;
        Ok(address.trim_end_matches('/'))
    }
}

/// Apple's answer about a session.
pub(crate) enum Login {
    Complete(Account),
    SecondFactorRequired,
}

/// Checks whether a session is still valid.
pub(crate) async fn validate(transport: &Transport, operation: &'static str, session: &SharedSession) -> Result<Login> {
    read_login(operation, &setup(transport, operation, "validate", &Value::Null, session).await?)
}

/// Creates a new session from the token. Apple treats this as a sign-in, and sends an email about it.
pub(crate) async fn log_in(transport: &Transport, operation: &'static str, session: &SharedSession) -> Result<Login> {
    let body = {
        let session = session.lock();
        json!({
            "accountCountryCode": session.country(),
            "dsWebAuthToken": session.token(),
            "extended_login": true,
            "trustToken": session.trust_token().unwrap_or_default(),
        })
    };
    read_login(operation, &setup(transport, operation, "accountLogin", &body, session).await?)
}

async fn setup(
    transport: &Transport,
    operation: &'static str,
    path: &str,
    body: &Value,
    session: &SharedSession,
) -> Result<Value> {
    let url = format!("{}/{path}", transport.endpoints.setup());
    let content_type = if body.is_null() { "text/plain" } else { "application/json" };
    let request = transport.page_request(Method::POST, &url, content_type).body(body.to_string());
    let cookies = session.lock().cookies().clone();
    let answer = transport.send(operation, request, &cookies).await?;
    session.lock().update(&answer);
    if let Some(domain) = answer.json()["domainToUse"].as_str() {
        return Err(Error::new(ErrorKind::OtherRegion, operation).with_detail(harmless(domain)));
    }
    answer.into_json(operation)
}

fn read_login(operation: &'static str, value: &Value) -> Result<Login> {
    let info = &value["dsInfo"];
    let trusted = value["hsaTrustedBrowser"] == true && value["hsaChallengeRequired"] != true;
    if info["hsaVersion"].as_i64().unwrap_or(0) >= 1 && !trusted {
        return Ok(Login::SecondFactorRequired);
    }
    let id = info["dsid"].as_str().map(str::to_owned).or_else(|| info["dsid"].as_i64().map(|id| id.to_string()));
    let id = id.ok_or_else(|| Error::unexpected(operation, "the account id is missing"))?;
    let services = value["webservices"].as_object();
    let services = services.ok_or_else(|| Error::unexpected(operation, "the services are missing"))?;
    let services = services
        .iter()
        .filter_map(|(name, service)| Some((name.clone(), service["url"].as_str()?.to_owned())))
        .collect();
    Ok(Login::Complete(Account { id, services }))
}

fn read_challenge(init: &Value) -> Result<srp::Challenge> {
    let bytes = |key: &str| BASE64.decode(init[key].as_str()?).ok();
    let read = || {
        Some(srp::Challenge {
            protocol: init["protocol"].as_str()?.to_owned(),
            salt: bytes("salt").filter(|salt| salt.len() >= MIN_SALT)?,
            iterations: init["iteration"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| ITERATIONS.contains(n))?,
            server_public: bytes("b")?,
        })
    };
    read().ok_or_else(|| Error::unexpected(SIGN_IN, "the SRP parameters are missing"))
}

/// Reads JSON, or a web page with JSON in a script.
fn read_factors(text: &str) -> Value {
    let in_page = || {
        let (_, rest) = text.split_once("boot_args")?;
        let (_, rest) = rest.split_once('>')?;
        Some(rest.split_once("</script>")?.0.trim())
    };
    let value = serde_json::from_str(text).ok().or_else(|| serde_json::from_str(in_page()?).ok());
    value.unwrap_or(Value::Null)
}

fn read_phone_numbers(factors: &Value) -> Vec<PhoneNumber> {
    let nested = &factors["direct"]["twoSV"];
    [
        &factors["trustedPhoneNumbers"],
        &factors["phoneNumberVerification"]["trustedPhoneNumbers"],
        &nested["phoneNumberVerification"]["trustedPhoneNumbers"],
        &nested["bridgeInitiateData"]["phoneNumberVerification"]["trustedPhoneNumbers"],
    ]
    .into_iter()
    .find_map(|list| list.as_array().filter(|list| !list.is_empty()))
    .into_iter()
    .flatten()
    .filter_map(|phone| {
        let masked = phone["numberWithDialCode"].as_str().or_else(|| phone["obfuscatedNumber"].as_str())?;
        Some(PhoneNumber { id: phone["id"].as_i64()?, masked: masked.into() })
    })
    .collect()
}

/// Interprets the answer to a code.
fn read_verdict(operation: &'static str, answer: &Answer) -> Result<()> {
    let value = answer.json();
    let valid = value["securityCode"]["valid"].as_bool();
    // The answer to a correct code can have the status 412 (Apple has a message to show) or 409 (after a text message).
    if answer.is_success() || answer.status == 412 || valid == Some(true) {
        return Ok(());
    }
    if answer.status == 400 || valid == Some(false) || is_wrong_code(&value) {
        return Err(Error::new(ErrorKind::WrongCode, operation));
    }
    Err(answer.refusal(operation))
}

fn is_wrong_code(value: &Value) -> bool {
    ["serviceErrors", "service_errors"].iter().filter_map(|key| value[key].as_array()).flatten().any(|error| {
        let code = &error["code"];
        code.as_i64().or_else(|| code.as_str()?.parse().ok()) == Some(WRONG_CODE)
    })
}

/// An iPhone shows the code with a space in the middle.
fn without_white_space(code: &str) -> String {
    code.split_whitespace().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_numbers_come_as_json_or_in_a_page() {
        let one = [PhoneNumber { id: 3, masked: "(•••) •••-••12".into() }];
        let list = json!([{ "id": 3, "obfuscatedNumber": "(•••) •••-••12" }, { "id": "x" }]);
        let read = |text: &str| read_phone_numbers(&read_factors(text));
        assert_eq!(read(&json!({ "trustedPhoneNumbers": list }).to_string()), one);
        let args = json!({ "direct": { "twoSV": { "phoneNumberVerification": { "trustedPhoneNumbers": list } } } });
        let page = format!("<html><script type=\"application/json\" class=\"boot_args\">\n{args}\n</script></html>");
        assert_eq!(read(&page), one);
        assert_eq!(read("<html>"), []);
    }

    #[test]
    fn wrong_codes() {
        assert!(is_wrong_code(&json!({ "service_errors": [{ "code": "-21669" }] })));
        assert!(is_wrong_code(&json!({ "serviceErrors": [{ "code": -21669 }] })));
        assert!(!is_wrong_code(&json!({ "service_errors": [{ "code": "-1" }] })));
        assert_eq!(without_white_space(" 123 456\n"), "123456");
    }

    /// The status alone does not tell whether the code was correct.
    #[test]
    fn verdicts() {
        let verdict = |status: u16, body: Value| {
            let (url, headers) = ("https://example.com".parse().unwrap(), reqwest::header::HeaderMap::new());
            let answer = Answer { url, status, headers, body: body.to_string() };
            read_verdict("test", &answer).map_err(|error| error.kind())
        };
        let valid = |valid: bool| json!({ "securityCode": { "valid": valid } });
        for (status, body, expected) in [
            (204, json!(null), Ok(())),
            (412, json!({}), Ok(())),
            (409, valid(true), Ok(())),
            (409, valid(false), Err(ErrorKind::WrongCode)),
            (400, json!({}), Err(ErrorKind::WrongCode)),
            (401, json!({ "service_errors": [{ "code": "-21669" }] }), Err(ErrorKind::WrongCode)),
            (409, json!({}), Err(ErrorKind::Refused)),
            (503, json!({}), Err(ErrorKind::Busy)),
        ] {
            assert_eq!(verdict(status, body.clone()), expected, "{status} {body}");
        }
    }

    #[test]
    fn accounts() {
        let login = json!({
            "dsInfo": { "dsid": "12345", "hsaVersion": 2 },
            "hsaTrustedBrowser": true,
            "webservices": { "drivews": { "url": "https://a" }, "ckdatabasews": { "url": "https://b/" }, "x": {} },
        });
        let Ok(Login::Complete(account)) = read_login("test", &login) else { panic!("signed in") };
        assert_eq!(account.id, "12345");
        assert_eq!(account.service("test", "ckdatabasews").unwrap(), "https://b");
        assert_eq!(account.service("test", "photosupload").unwrap_err().kind(), ErrorKind::ServiceClosed);

        let mut untrusted = login.clone();
        untrusted["hsaTrustedBrowser"] = json!(false);
        assert!(matches!(read_login("test", &untrusted), Ok(Login::SecondFactorRequired)));
        let mut challenged = login.clone();
        challenged["hsaChallengeRequired"] = json!(true);
        assert!(matches!(read_login("test", &challenged), Ok(Login::SecondFactorRequired)));
        for nonsense in [json!(null), json!([]), json!({ "dsInfo": { "dsid": 5 } })] {
            assert!(read_login("test", &nonsense).is_err_and(|e| e.kind() == ErrorKind::UnexpectedAnswer));
        }
    }

    #[test]
    fn proofs_are_neither_too_cheap_nor_too_dear() {
        let init = |salt: &str, n: Value| json!({ "protocol": "s2k", "salt": salt, "b": "AAAA", "iteration": n });
        let salt = "AAAAAAAAAAA="; // 8 bytes
        assert!(read_challenge(&init(salt, json!(20_000))).is_ok());
        for iteration in [0, 1, 999, 5_000_001, u64::MAX] {
            assert!(read_challenge(&init(salt, json!(iteration))).is_err(), "{iteration}");
        }
        for iteration in [json!(-1), json!("many"), json!(null)] {
            assert!(read_challenge(&init(salt, iteration)).is_err());
        }
        for salt in ["*", "", "AAAA"] {
            assert!(read_challenge(&init(salt, json!(20_000))).is_err(), "{salt}");
        }
    }
}
