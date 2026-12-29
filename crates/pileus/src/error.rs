//! Errors, and how Apple's refusals are classified.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

/// The result type of this library.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The maximum length of a message quoted from Apple, in characters.
const MAX_WORDS: usize = 300;

/// The error type of this library. Cheap to clone.
///
/// [`kind`](Self::kind) says what happened, and [`is_transient`](Self::is_transient) whether the same call can succeed
/// later. Errors can be logged: they contain no URL, account name or credentials.
///
/// ```
/// use pileus::{ErrorKind, Session};
///
/// let error = Session::from_json("{}").unwrap_err();
/// assert_eq!(error.kind(), ErrorKind::InvalidInput);
/// assert!(!error.is_transient());
/// ```
#[derive(Clone)]
pub struct Error(Arc<Inner>);

#[derive(Clone)]
struct Inner {
    kind: ErrorKind,
    operation: &'static str,
    status: Option<u16>,
    detail: Option<String>,
    retry_after: Option<Duration>,
    source: Option<Arc<dyn std::error::Error + Send + Sync>>,
    /// The request was not sent, because of an error before it.
    is_unsent: bool,
}

/// The kind of an [`Error`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The Apple Account or the password is wrong.
    WrongPassword,
    /// The code is wrong. Submit another one to the same challenge.
    WrongCode,
    /// Apple rejected the signature of the security key.
    SecurityKeyRejected,
    /// Too many wrong passwords or codes in a row. This one was not sent, so that Apple does not lock the account.
    /// [`Error::retry_after`] says when the next attempt is possible.
    TooManyTries,
    /// Apple has locked the account. The person can unlock it at <https://iforgot.apple.com>.
    AccountLocked,
    /// The account is on the servers of another region, such as mainland China. See [`Error::domain`].
    OtherRegion,
    /// The session has ended. A person has to sign in again.
    SignedOut,
    /// The account has no iCloud Photos, or iCloud on the web is turned off. See
    /// [`ICloud::web_access`](crate::ICloud::web_access).
    ServiceClosed,
    /// Not allowed for this photo or library.
    PermissionDenied,
    /// The photo, file, album or library does not exist.
    NotFound,
    /// The photo already has another RAW, the file exists, or the album with this id was deleted.
    AlreadyExists,
    /// Apple no longer accepts this sync token. Start again without one.
    SyncTokenExpired,
    /// The iCloud storage of the account is full.
    StorageFull,
    /// Apple does not accept this kind of file.
    UnsupportedFile,
    /// Apple received the file but could not make a photo of it.
    ProcessingFailed,
    /// Too many requests, or a problem at Apple. Transient.
    Busy,
    /// Something else kept changing the same record. Transient.
    Conflict,
    /// No connection, or a broken one. Transient.
    Network,
    /// No response in time, or a stalled transfer. Transient.
    Timeout,
    /// A file arrived incomplete or damaged. Transient.
    Incomplete,
    /// Reading or writing a local file failed. The [`std::io::Error`] is the source of this error.
    Io,
    /// The file does not match the expected fingerprint.
    FingerprintMismatch,
    /// Invalid arguments, such as an upload to the Shared Library.
    InvalidInput,
    /// Apple refused the request for a reason that this library does not know.
    Refused,
    /// Apple's response has an unknown format. Look for a newer version of this library.
    UnexpectedAnswer,
}

impl ErrorKind {
    fn description(self) -> &'static str {
        match self {
            Self::WrongPassword => "wrong Apple Account or password",
            Self::WrongCode => "wrong code",
            Self::SecurityKeyRejected => "Apple rejected the signature of the security key",
            Self::TooManyTries => "too many wrong tries",
            Self::AccountLocked => "Apple has locked the account: unlock it at iforgot.apple.com",
            Self::OtherRegion => "the account is on the servers of another region",
            Self::SignedOut => "signed out of iCloud",
            Self::ServiceClosed => "the account has no iCloud Photos, or iCloud on the web is turned off",
            Self::PermissionDenied => "permission denied",
            Self::NotFound => "not found",
            Self::AlreadyExists => "it already exists",
            Self::SyncTokenExpired => "the sync token has expired",
            Self::StorageFull => "the iCloud storage is full",
            Self::UnsupportedFile => "Apple does not accept this kind of file",
            Self::ProcessingFailed => "Apple could not process the file",
            Self::Busy => "Apple is busy",
            Self::Conflict => "something else changed the same record",
            Self::Network => "no connection to Apple",
            Self::Timeout => "timed out",
            Self::Incomplete => "the file arrived incomplete or damaged",
            Self::Io => "a local file could not be read or written",
            Self::FingerprintMismatch => "the file does not match the expected fingerprint",
            Self::InvalidInput => "invalid input",
            Self::Refused => "Apple refused",
            Self::UnexpectedAnswer => "Apple's answer has an unknown format",
        }
    }
}

impl Error {
    /// What happened.
    pub fn kind(&self) -> ErrorKind {
        self.0.kind
    }

    /// Whether the same call can succeed later.
    pub fn is_transient(&self) -> bool {
        matches!(
            self.0.kind,
            ErrorKind::Busy | ErrorKind::Conflict | ErrorKind::Network | ErrorKind::Timeout | ErrorKind::Incomplete
        )
    }

    /// What failed, such as "move photos".
    pub fn operation(&self) -> &'static str {
        self.0.operation
    }

    /// The HTTP status of the response. `None` if there was none, or if Apple reported the error in a successful one.
    pub fn status(&self) -> Option<u16> {
        self.0.status
    }

    /// How long to wait before the next call, if Apple gave a time. Until then, this process sends nothing for the
    /// account. This does not apply to other processes. Asking earlier makes the next wait longer.
    ///
    /// For [`ErrorKind::TooManyTries`], the delay is set by this library.
    pub fn retry_after(&self) -> Option<Duration> {
        self.0.retry_after
    }

    /// The domain of the account's region, for [`ErrorKind::OtherRegion`].
    pub fn domain(&self) -> Option<&str> {
        self.0.detail.as_deref().filter(|_| self.0.kind == ErrorKind::OtherRegion)
    }

    pub(crate) fn new(kind: ErrorKind, operation: &'static str) -> Self {
        let inner =
            Inner { kind, operation, status: None, detail: None, retry_after: None, source: None, is_unsent: false };
        Self(Arc::new(inner))
    }

    pub(crate) fn invalid(operation: &'static str, why: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidInput, operation).with_detail(why)
    }

    /// `missing` describes what is wrong with the answer. It never quotes Apple.
    pub(crate) fn unexpected(operation: &'static str, missing: &'static str) -> Self {
        Self::new(ErrorKind::UnexpectedAnswer, operation).with_detail(missing)
    }

    /// Wraps an I/O error. If it contains an error of this library, that one is returned: `copy_raw` uses a download as
    /// the body of an upload.
    pub(crate) fn io(operation: &'static str, error: std::io::Error) -> Self {
        if let Some(own) = error.get_ref().and_then(|e| e.downcast_ref::<Self>()) {
            return own.clone();
        }
        Self::new(ErrorKind::Io, operation).with_source(error)
    }

    pub(crate) fn with_detail(mut self, detail: impl Into<String>) -> Self {
        Arc::make_mut(&mut self.0).detail = Some(detail.into());
        self
    }

    /// If there is a wait already, the longer one is kept.
    pub(crate) fn with_retry_after(mut self, wait: Option<Duration>) -> Self {
        let inner = Arc::make_mut(&mut self.0);
        inner.retry_after = inner.retry_after.max(wait);
        self
    }

    pub(crate) fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Arc::make_mut(&mut self.0).source = Some(Arc::new(source));
        self
    }

    /// Replaces the operation by the one that the caller asked for.
    pub(crate) fn with_operation(mut self, operation: &'static str) -> Self {
        Arc::make_mut(&mut self.0).operation = operation;
        self
    }

    /// Marks an error that prevented a request from being sent.
    pub(crate) fn before_sending(mut self) -> Self {
        Arc::make_mut(&mut self.0).is_unsent = true;
        self
    }

    /// Whether the request was not sent, and may succeed later.
    pub(crate) fn is_worth_sending(&self) -> bool {
        self.0.is_unsent && self.is_transient()
    }

    /// Whether a change was certainly not made. After a lost answer that is unknown.
    pub(crate) fn says_nothing_was_done(&self) -> bool {
        matches!(self.kind(), ErrorKind::Busy | ErrorKind::Conflict) || self.is_worth_sending()
    }

    /// Replaces the kind, where the context gives a refusal another meaning.
    pub(crate) fn with_kind(mut self, kind: ErrorKind) -> Self {
        Arc::make_mut(&mut self.0).kind = kind;
        self
    }

    /// Classifies an answer with an error status.
    pub(crate) fn from_status(operation: &'static str, status: u16, body: &str) -> Self {
        let value = serde_json::from_str(body).unwrap_or(Value::Null);
        let mut error = Self::classify(operation, status, &value, body);
        Arc::make_mut(&mut error.0).status = Some(status);
        error
    }

    /// Classifies a refusal in an answer with status 200, which CloudKit uses for some.
    pub(crate) fn from_refusal(operation: &'static str, value: &Value) -> Self {
        Self::classify(operation, 200, value, &value.to_string())
    }

    fn classify(operation: &'static str, status: u16, value: &Value, text: &str) -> Self {
        let code = error_code(value).unwrap_or("");
        let reason = value["reason"].as_str().unwrap_or("");
        let kind = match (status, code) {
            _ if text.contains("QUOTA_EXCEEDED") => ErrorKind::StorageFull,
            (507, _) => ErrorKind::StorageFull,
            (_, "AUTHENTICATION_FAILED" | "AUTHENTICATION_REQUIRED") | (401 | 421 | 450, _) => ErrorKind::SignedOut,
            (_, "CONFLICT" | "ATOMIC_ERROR") => ErrorKind::Conflict,
            // CloudKit's answer to an expired sync token. The code asks to try again, but that never helps.
            _ if reason.contains("client knowledge differs") => ErrorKind::SyncTokenExpired,
            _ if reason.contains("atomic batch") => ErrorKind::Conflict,
            (_, "THROTTLED" | "TRY_AGAIN_LATER" | "ZONE_BUSY" | "INTERNAL_ERROR" | "SERVICE_UNAVAILABLE")
            | (408 | 429 | 500 | 502..=504, _) => ErrorKind::Busy,
            (_, "ACCESS_DENIED") => ErrorKind::PermissionDenied,
            (_, "ZONE_NOT_FOUND" | "NOT_FOUND") => ErrorKind::NotFound,
            (_, "EXISTS") => ErrorKind::AlreadyExists,
            _ => ErrorKind::Refused,
        };
        let error = Self::new(kind, operation).with_retry_after(seconds(&value["retryAfter"]));
        match apple_words(value) {
            Some(words) => error.with_detail(words),
            None => error,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Inner { kind, operation, status, detail, .. } = &*self.0;
        write!(f, "cannot {operation}: {}", kind.description())?;
        if let Some(status) = status {
            write!(f, " (status {status})")?;
        }
        if let Some(detail) = detail {
            write!(f, ": {detail}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Inner { kind, operation, status, detail, retry_after, source, .. } = &*self.0;
        let mut out = f.debug_struct("Error");
        out.field("kind", kind).field("operation", operation);
        if let Some(status) = status {
            out.field("status", status);
        }
        if let Some(detail) = detail {
            out.field("detail", detail);
        }
        if let Some(wait) = retry_after {
            out.field("retry_after", wait);
        }
        if let Some(source) = source {
            out.field("source", source);
        }
        out.finish()
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source.as_deref().map(|e| e as _)
    }
}

/// The text of an error of the HTTP client, which is not part of the public API.
#[derive(Debug)]
pub(crate) struct Cause(pub String);

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Cause {}

/// The error code of a refusal. The service that moves photos uses other keys than CloudKit.
pub(crate) fn error_code(value: &Value) -> Option<&str> {
    ["serverErrorCode", "errorCode", "code"].iter().find_map(|key| value[key].as_str()).or_else(|| value.as_str())
}

/// Reads `retryAfter` of CloudKit. Apple's web documentation gives no unit, but the SDK does: seconds.
fn seconds(value: &Value) -> Option<Duration> {
    let seconds = value.as_f64().or_else(|| value.as_str()?.trim().parse().ok())?;
    Duration::try_from_secs_f64(seconds).ok()
}

/// Apple's message in a refusal.
fn apple_words(value: &Value) -> Option<String> {
    let first = |key: &str| value[key][0]["message"].as_str();
    let words = first("serviceErrors").or_else(|| first("service_errors")).or_else(|| {
        ["reason", "errorMessage", "errorReason", "message", "error"].iter().find_map(|key| value[key].as_str())
    });
    let code = error_code(value);
    let all = match (words, code) {
        (Some(words), Some(code)) if words != code => format!("{words} ({code})"),
        (Some(words), _) => words.to_owned(),
        (None, code) => code?.to_owned(),
    };
    Some(harmless(&all))
}

/// Shortens a message of Apple, and replaces words that could be a URL, an account or a key.
pub(crate) fn harmless(words: &str) -> String {
    let words = words.split(|c: char| c.is_whitespace() || c.is_control()).filter(|word| !word.is_empty());
    let words: Vec<_> = words.map(|word| if tells_too_much(word) { "…" } else { word }).collect();
    words.join(" ").chars().take(MAX_WORDS).collect()
}

fn tells_too_much(word: &str) -> bool {
    // Apple's own error codes have at most six digits.
    let has_number = word.split(|c: char| !c.is_ascii_digit()).any(|digits| digits.len() > 6);
    has_number || word.len() > 48 || ["@", "//", "www."].iter().any(|part| word.contains(part))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn kind(status: u16, body: &str) -> ErrorKind {
        Error::from_status("test", status, body).kind()
    }

    #[test]
    fn statuses() {
        for (status, expected) in [
            (507, ErrorKind::StorageFull),
            (401, ErrorKind::SignedOut),
            (421, ErrorKind::SignedOut),
            (450, ErrorKind::SignedOut),
            (408, ErrorKind::Busy),
            (429, ErrorKind::Busy),
            (500, ErrorKind::Busy),
            (502, ErrorKind::Busy),
            (503, ErrorKind::Busy),
            (504, ErrorKind::Busy),
            (400, ErrorKind::Refused),
            (404, ErrorKind::Refused),
            (302, ErrorKind::Refused),
        ] {
            assert_eq!(kind(status, "<html>"), expected, "{status}");
            assert_eq!(Error::from_status("test", status, "").status(), Some(status));
        }
    }

    #[test]
    fn codes() {
        for (code, expected) in [
            ("QUOTA_EXCEEDED", ErrorKind::StorageFull),
            ("AUTHENTICATION_FAILED", ErrorKind::SignedOut),
            ("AUTHENTICATION_REQUIRED", ErrorKind::SignedOut),
            ("CONFLICT", ErrorKind::Conflict),
            ("ATOMIC_ERROR", ErrorKind::Conflict),
            ("THROTTLED", ErrorKind::Busy),
            ("TRY_AGAIN_LATER", ErrorKind::Busy),
            ("ZONE_BUSY", ErrorKind::Busy),
            ("INTERNAL_ERROR", ErrorKind::Busy),
            ("SERVICE_UNAVAILABLE", ErrorKind::Busy),
            ("ACCESS_DENIED", ErrorKind::PermissionDenied),
            ("ZONE_NOT_FOUND", ErrorKind::NotFound),
            ("NOT_FOUND", ErrorKind::NotFound),
            ("EXISTS", ErrorKind::AlreadyExists),
            ("BAD_REQUEST", ErrorKind::Refused),
        ] {
            let error = Error::from_refusal("test", &json!({ "serverErrorCode": code }));
            assert_eq!((error.kind(), error.status()), (expected, None), "{code}");
        }
        assert_eq!(kind(413, "error QUOTA_EXCEEDED"), ErrorKind::StorageFull);
        assert_eq!(kind(200, r#"{"reason":"atomic batch failed"}"#), ErrorKind::Conflict);
        assert_eq!(Error::from_refusal("test", &json!("CONFLICT")).kind(), ErrorKind::Conflict);
        let old_token =
            json!({ "serverErrorCode": "TRY_AGAIN_LATER", "reason": "client knowledge differs from server knowledge" });
        assert_eq!(Error::from_refusal("test", &old_token).kind(), ErrorKind::SyncTokenExpired);
    }

    #[test]
    fn pauses() {
        let pause = |value: Value| Error::from_refusal("test", &json!({ "retryAfter": value })).retry_after();
        // A header and a body: the longer wait counts.
        for (header, longest) in [(7, 30), (60, 60)] {
            let error = Error::from_refusal("test", &json!({ "retryAfter": 30 }));
            let error = error.with_retry_after(Some(Duration::from_secs(header)));
            assert_eq!(error.retry_after(), Some(Duration::from_secs(longest)));
        }
        assert_eq!(pause(json!(30)), Some(Duration::from_secs(30)));
        assert_eq!(pause(json!(1.5)), Some(Duration::from_millis(1500)));
        assert_eq!(pause(json!("7")), Some(Duration::from_secs(7)));
        for nonsense in [json!(null), json!(-1), json!(1e300), json!("soon"), json!([])] {
            assert_eq!(pause(nonsense), None);
        }
        let error = Error::from_status("test", 429, r#"{"retryAfter":30}"#);
        assert_eq!(error.clone().with_retry_after(None).retry_after(), Some(Duration::from_secs(30)));
        assert_eq!(error.with_retry_after(Some(Duration::from_secs(60))).retry_after(), Some(Duration::from_secs(60)));
    }

    #[test]
    fn words_are_kept_and_cut() {
        let error = Error::from_status("move photos", 400, r#"{"reason":"no\nway"}"#);
        assert_eq!(error.to_string(), "cannot move photos: Apple refused (status 400): no way");
        let error = Error::from_refusal("test", &json!({ "reason": "no", "serverErrorCode": "BAD_REQUEST" }));
        assert_eq!(error.to_string(), "cannot test: Apple refused: no (BAD_REQUEST)");
        let long = Error::from_refusal("test", &json!({ "reason": "ü ".repeat(5000) }));
        assert!((300..350).contains(&long.to_string().chars().count()));
    }

    #[test]
    fn words_that_tell_who_somebody_is_are_left_out() {
        for (words, expected) in [
            ("The account someone@example.com needs attention.", "The account … needs attention."),
            ("see https://cvws.icloud-content.com/B/x?o=key, or www.example.com/x", "see … or …"),
            ("owner 12345678901 of zone_1", "owner … of zone_1"),
            ("key AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==", "key …"),
            ("try again (-900007)", "try again (-900007)"),
        ] {
            assert_eq!(harmless(words), expected);
        }
        let error = Error::from_refusal("test", &json!({ "serverErrorCode": "someone@example.com" }));
        assert_eq!(error.to_string(), "cannot test: Apple refused: …");
    }

    #[test]
    fn an_error_inside_of_an_io_error_comes_out_again() {
        let inner = Error::new(ErrorKind::Incomplete, "download a file");
        let outer = Error::io("attach a RAW", std::io::Error::other(inner));
        assert_eq!((outer.kind(), outer.operation()), (ErrorKind::Incomplete, "download a file"));
        let own = Error::io("upload a file", std::io::Error::other("mine"));
        assert_eq!(own.kind(), ErrorKind::Io);
        let source = std::error::Error::source(&own).and_then(|e| e.downcast_ref::<std::io::Error>());
        assert_eq!(source.map(ToString::to_string).as_deref(), Some("mine"));
    }
}
