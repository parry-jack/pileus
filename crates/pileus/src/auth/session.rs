//! The session of an account, and its JSON format.

use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::cookies::CookieJar;
use crate::error::{Error, ErrorKind, Result};
use crate::transport::Answer;

const VERSION: u64 = 1;

/// The credentials of a signed-in account. Keep them like a password, in a file that only its owner can read.
///
/// Apple renews a session from time to time, so store [`ICloud::session`](crate::ICloud::session) again whenever it has
/// changed.
///
/// ```no_run
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use pileus::{ICloud, Session};
///
/// let session = Session::from_json(&std::fs::read_to_string("session.json")?)?;
/// let icloud = ICloud::restore(session)?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct Session(Data);

/// The field names are part of the format of stored sessions.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Data {
    version: u64,
    account: String,
    /// The client id sent with every request. It stays the same for the life of the session.
    #[serde(rename = "client")]
    client_id: String,
    country: Option<String>,
    token: Option<String>,
    #[serde(rename = "trust")]
    trust_token: Option<String>,
    /// Apple's id of the account, once it is known.
    #[serde(rename = "dsid", skip_serializing_if = "Option::is_none")]
    account_id: Option<String>,
    cookies: CookieJar,
}

#[derive(Deserialize)]
struct Version {
    version: Option<u64>,
}

impl Session {
    /// Returns the whole session as JSON, credentials included.
    pub fn to_json(&self) -> String {
        // Strings, numbers and lists can always be written as JSON.
        serde_json::to_string(&self.0).expect("the session is valid JSON")
    }

    /// Reads the output of [`to_json`](Self::to_json).
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidInput`] if it is not a session, or one of an unknown version. The error does not quote the
    /// input.
    pub fn from_json(json: &str) -> Result<Self> {
        let invalid = |why: &str| Error::invalid("read the session", why);
        // The errors of serde quote the input, which could be a token.
        let version: Version = serde_json::from_str(json).map_err(|_| invalid("it is not a session"))?;
        match version.version {
            Some(VERSION) => {}
            Some(other) => return Err(invalid(&format!("unknown version {other}"))),
            None => return Err(invalid("the version is missing")),
        }
        let mut data: Data = serde_json::from_str(json).map_err(|_| invalid("it is not a session"))?;
        data.account = data.account.trim().to_owned();
        if data.account.is_empty() {
            return Err(invalid("the account is missing"));
        }
        if data.client_id.is_empty() {
            data.client_id = new_client_id();
        }
        // It is used in headers and URLs.
        if !data.client_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(invalid("the client id is invalid"));
        }
        Ok(Self(data))
    }

    /// The Apple Account the session belongs to.
    pub fn apple_account(&self) -> &str {
        &self.0.account
    }

    pub(crate) fn new(apple_account: &str) -> Self {
        Self(Data {
            version: VERSION,
            account: apple_account.to_owned(),
            client_id: new_client_id(),
            ..Data::default()
        })
    }

    /// Uses this session for another spelling of the account name. The account id is checked on the next request.
    pub(crate) fn renamed(mut self, apple_account: &str) -> Self {
        apple_account.clone_into(&mut self.0.account);
        self.0.account_id = None;
        self
    }

    /// Records the account id.
    pub(crate) fn of_account(mut self, id: &str) -> Self {
        self.0.account_id = Some(id.to_owned());
        self
    }

    /// Returns this session, or `SignedOut` if Apple's answer is for another account: photos must never go to the wrong
    /// one.
    pub(crate) fn belonging_to(self, id: &str) -> Result<Self> {
        match &self.0.account_id {
            Some(known) if known != id => Err(Error::new(ErrorKind::SignedOut, "refresh the session")
                .with_detail("the session belongs to another account")),
            _ => Ok(self.of_account(id)),
        }
    }

    pub(crate) fn client_id(&self) -> &str {
        &self.0.client_id
    }

    pub(crate) fn country(&self) -> Option<&str> {
        self.0.country.as_deref()
    }

    pub(crate) fn token(&self) -> Option<&str> {
        self.0.token.as_deref()
    }

    pub(crate) fn trust_token(&self) -> Option<&str> {
        self.0.trust_token.as_deref()
    }

    pub(crate) fn cookies(&self) -> &CookieJar {
        &self.0.cookies
    }

    /// Updates the cookies only.
    pub(crate) fn store_cookies(&mut self, answer: &Answer) {
        self.0.cookies.store(&answer.url, &answer.headers, Timestamp::now());
    }

    /// Updates the cookies and tokens from an answer.
    pub(crate) fn update(&mut self, answer: &Answer) {
        self.store_cookies(answer);
        let data = &mut self.0;
        for (name, field) in [
            ("X-Apple-Session-Token", &mut data.token),
            ("X-Apple-TwoSV-Trust-Token", &mut data.trust_token),
            ("X-Apple-ID-Account-Country", &mut data.country),
        ] {
            if let Some(value) = header(answer, name) {
                *field = Some(value);
            }
        }
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

/// Returns a header, unless it is empty.
pub(super) fn header(answer: &Answer, name: &str) -> Option<String> {
    answer.headers.get(name)?.to_str().ok().filter(|value| !value.is_empty()).map(str::to_owned)
}

fn new_client_id() -> String {
    format!("auth-{}", uuid::Uuid::new_v4())
}

/// A session shared by several requests.
pub(crate) struct SharedSession(Mutex<Session>);

impl SharedSession {
    pub(crate) fn new(session: Session) -> Self {
        Self(Mutex::new(session))
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Session> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn get(&self) -> Session {
        self.lock().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first version of the format, which must stay readable.
    const STORED: &str = r#"{
        "version": 1, "account": "someone@example.com", "client": "auth-1", "country": "USA", "token": "secret-token",
        "trust": "secret-trust",
        "cookies": [{ "name": "A", "value": "secret-cookie", "domain": "icloud.com", "alone": false, "path": "/",
                      "until": "2099-10-21T07:28:00.123456789Z" }]
    }"#;

    #[test]
    fn a_stored_session_comes_back() {
        let session = Session::from_json(STORED).unwrap();
        assert_eq!(session.apple_account(), "someone@example.com");
        assert_eq!((session.token(), session.trust_token()), (Some("secret-token"), Some("secret-trust")));
        let cookies = session.cookies().header(&"https://setup.icloud.com/".parse().unwrap(), Timestamp::now());
        assert_eq!(cookies.as_deref(), Some("A=secret-cookie"));

        let json = session.to_json();
        assert!(Session::from_json(&json).unwrap() == session);
        let parse = |json: &str| serde_json::from_str::<serde_json::Value>(json).unwrap();
        assert_eq!(parse(&json), parse(STORED));
        assert_eq!(format!("{session:?}"), "Session { .. }");
    }

    /// Another name can be another account, so the account id is dropped.
    #[test]
    fn another_name_can_be_another_account() {
        let session = Session::from_json(STORED).unwrap().of_account("1");
        assert!(session.clone().belonging_to("2").is_err());
        let renamed = session.renamed("Someone@example.com");
        assert_eq!(renamed.apple_account(), "Someone@example.com");
        assert!(renamed.belonging_to("2").is_ok());
    }

    #[test]
    fn what_is_no_session_is_refused_without_repeating_it() {
        for json in [
            "",
            "secret",
            "[]",
            "null",
            r#"{"account": "secret"}"#,
            r#"{"version": 2, "account": "secret"}"#,
            r#"{"version": "secret", "account": "secret"}"#,
            r#"{"version": 1}"#,
            r#"{"version": 1, "account": "  "}"#,
            r#"{"version": 1, "account": "secret", "token": ["secret"]}"#,
            r#"{"version": 1, "account": "secret", "client": "secret\r\nX: 1"}"#,
            r#"{"version": 1, "account": "secret", "cookies": [{ "name": "secret" }]}"#,
        ] {
            let error = Session::from_json(json).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput, "{json}");
            assert!(!format!("{error} {error:?}").contains("secret"), "{error:?}");
        }
        assert!(!Session::from_json(r#"{"version":1,"account":"a"}"#).unwrap().client_id().is_empty());
    }
}
