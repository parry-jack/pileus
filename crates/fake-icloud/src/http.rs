//! Shared by all endpoints: errors, and the checks on every request.

use std::collections::BTreeMap;

use axum::Json;
use axum::http::header::COOKIE;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::PASSWORD;
use crate::state::State;

/// The session cookie.
pub(crate) const SESSION_COOKIE: &str = "X-APPLE-WEBAUTH-TOKEN";

/// Why a request fails.
#[derive(Debug)]
pub(crate) enum Refusal {
    /// An invalid request. It is recorded and should fail the test.
    Complaint(String),
    /// An error that Apple also returns to well-behaved clients.
    Answer(u16, Value),
}

impl Refusal {
    /// An error in CloudKit's format.
    pub(crate) fn cloudkit(status: u16, code: &str, reason: &str) -> Self {
        Self::Answer(status, json!({ "serverErrorCode": code, "reason": reason }))
    }
}

/// Marks a response so that the server records the complaint.
#[derive(Clone)]
pub(crate) struct Complained(pub(crate) String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Self::Answer(code, body) => (status(code), Json(body)).into_response(),
            Self::Complaint(words) => {
                let body = Json(json!({ "reason": format!("fake-icloud: {words}") }));
                let mut response = (StatusCode::BAD_REQUEST, body).into_response();
                response.extensions_mut().insert(Complained(words));
                response
            }
        }
    }
}

/// Returns a complaint unless the condition holds.
macro_rules! demand {
    ($so:expr, $($words:tt)+) => {
        if !$so {
            return Err($crate::http::Refusal::Complaint(format!($($words)+)));
        }
    };
}
pub(crate) use demand;

pub(crate) fn status(code: u16) -> StatusCode {
    StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

pub(crate) fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// Parses a JSON body, which must never contain the password.
pub(crate) fn json_of(body: &[u8]) -> Result<Value, Refusal> {
    let text = std::str::from_utf8(body).map_err(|_| Refusal::Complaint("the body is not text".into()))?;
    demand!(!text.contains(PASSWORD), "the password itself was sent");
    serde_json::from_str(text).map_err(|e| Refusal::Complaint(format!("the body is not JSON: {e}")))
}

/// A required string.
pub(crate) fn text<'a>(value: &'a Value, name: &str) -> Result<&'a str, Refusal> {
    let found = value[name].as_str().filter(|text| !text.is_empty());
    found.ok_or_else(|| Refusal::Complaint(format!("{name} is missing or not a string: {}", value[name])))
}

/// A required, non-empty list.
pub(crate) fn list<'a>(value: &'a Value, name: &str) -> Result<&'a [Value], Refusal> {
    let found = value[name].as_array().filter(|list| !list.is_empty());
    found.map(Vec::as_slice).ok_or_else(|| Refusal::Complaint(format!("{name} is missing or empty")))
}

/// Checks the headers with which a browser names the requesting page.
pub(crate) fn comes_from(headers: &HeaderMap, page: &str) -> Result<(), Refusal> {
    let (origin, referer) = (header(headers, "origin"), header(headers, "referer"));
    demand!(origin == Some(page), "Origin is {origin:?}, not {page}");
    demand!(referer == Some(&format!("{page}/")), "Referer is {referer:?}, not {page}/");
    Ok(())
}

/// The request's cookies.
pub(crate) fn cookies(headers: &HeaderMap) -> Vec<(&str, &str)> {
    let lines = headers.get_all(COOKIE).iter().filter_map(|value| value.to_str().ok());
    lines.flat_map(|line| line.split(';')).filter_map(|cookie| cookie.trim().split_once('=')).collect()
}

/// Whether the request has a valid session cookie.
pub(crate) fn has_session(state: &State, headers: &HeaderMap) -> Result<bool, Refusal> {
    let Some((_, value)) = cookies(headers).into_iter().find(|(name, _)| *name == SESSION_COOKIE) else {
        return Ok(false);
    };
    demand!(state.was_session(value), "unknown session cookie: {value}");
    Ok(state.is_session(value))
}

/// Checks what every request to a service of the account needs.
pub(crate) fn is_from_the_account(
    state: &State,
    headers: &HeaderMap,
    query: &BTreeMap<String, String>,
) -> Result<(), Refusal> {
    demand!(cookies(headers).iter().any(|(name, _)| *name == SESSION_COOKIE), "no session cookie was sent");
    comes_from(headers, &state.home)?;
    let dsid = query.get("dsid").map(String::as_str);
    let expected = &state.switches.account_id;
    demand!(dsid == Some(expected), "dsid is {dsid:?}, not {expected}");
    if has_session(state, headers)? {
        return Ok(());
    }
    Err(Refusal::cloudkit(421, "AUTHENTICATION_FAILED", "the session ended"))
}
