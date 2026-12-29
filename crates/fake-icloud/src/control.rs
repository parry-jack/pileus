//! The control interface: the Rust API as HTTP with JSON.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State as Extract;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::library::PhotoFile;
use crate::server::Server;
use crate::sign_in::sign_with_key;
use crate::state::{PERSONAL, Planned, SHARED, State, Switches};

/// A mistake of the test.
struct Wrong(String);

impl From<String> for Wrong {
    fn from(words: String) -> Self {
        Self(words)
    }
}

impl IntoResponse for Wrong {
    fn into_response(self) -> Response {
        (StatusCode::BAD_REQUEST, Json(json!({ "error": self.0 }))).into_response()
    }
}

type Answer = Result<Json<Value>, Wrong>;

pub(crate) fn router() -> Router<Arc<Server>> {
    Router::new()
        .route("/state", get(state))
        .route("/photo", post(photo))
        .route("/file", post(file))
        .route("/record", post(record))
        .route("/change", post(change))
        .route("/caption", post(caption))
        .route("/location", post(location))
        .route("/remove", post(remove))
        .route("/move", post(move_photo))
        .route("/switches", post(switches))
        .route("/fail", post(fail))
        .route("/lose", post(lose))
        .route("/stall", post(stall))
        .route("/end-sessions", post(end_sessions))
        .route("/sign-out", post(sign_out))
        .route("/expire-tokens", post(expire_tokens))
        .route("/sign-with-key", post(sign))
        .route("/reset", post(reset))
}

fn read<T: DeserializeOwned>(body: &[u8]) -> Result<T, Wrong> {
    serde_json::from_slice(body).map_err(|e| Wrong(e.to_string()))
}

fn bytes_of(text: &str) -> Result<Vec<u8>, Wrong> {
    BASE64.decode(text).map_err(|e| Wrong(format!("not Base64: {e}")))
}

fn done() -> Answer {
    Ok(Json(json!({})))
}

async fn state(Extract(server): Extract<Arc<Server>>) -> Answer {
    let state = server.state();
    let mut counts = BTreeMap::<&str, u32>::new();
    for operation in &state.requests {
        *counts.entry(operation).or_default() += 1;
    }
    let mut libraries = serde_json::Map::new();
    for name in [PERSONAL, SHARED] {
        let library = state.library(name)?;
        let records: Vec<_> = library.records().filter_map(|(record, _)| state.record(name, record)).collect();
        let captions: BTreeMap<_, _> = library.records().filter_map(|(name, r)| Some((name, r.caption()?))).collect();
        let locations: BTreeMap<_, _> = library.records().filter_map(|(name, r)| Some((name, r.location()?))).collect();
        let photos = state.photos(name)?;
        libraries.insert(
            name.into(),
            json!({ "photos": photos, "records": records, "captions": captions, "locations": locations }),
        );
    }
    Ok(Json(json!({
        "switches": state.switches, "complaints": state.complaints, "requests": state.requests, "counts": counts,
        "sessions": state.sessions, "codes_requested": state.codes_requested, "texts_sent": state.texts_sent,
        "clashes": state.clashes, "most_uploads": state.most_uploads, "uploads": state.uploads, "libraries": libraries,
        "albums": state.albums(),
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutPhoto {
    library: String,
    name: String,
    #[serde(default)]
    file: PhotoFile,
    bytes: String,
}

async fn photo(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let new: PutPhoto = read(&body)?;
    let bytes = bytes_of(&new.bytes)?;
    server.state().put(&new.library, &new.name, new.file, bytes.into())?;
    done()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetFile {
    library: String,
    name: String,
    #[serde(default)]
    file: PhotoFile,
}

async fn file(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let wanted: GetFile = read(&body)?;
    let bytes = server.state().file(&wanted.library, &wanted.name, wanted.file);
    Ok(Json(json!({ "bytes": bytes.map(|bytes| BASE64.encode(bytes)) })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutRecord {
    library: String,
    record: Value,
}

async fn record(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let new: PutRecord = read(&body)?;
    server.state().put_record(&new.library, &new.record)?;
    done()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    library: String,
    name: String,
    fields: serde_json::Map<String, Value>,
}

async fn change(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let new: Change = read(&body)?;
    server.state().change(&new.library, &new.name, &new.fields)?;
    done()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetCaption {
    library: String,
    name: String,
    caption: String,
}

async fn caption(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let new: SetCaption = read(&body)?;
    server.state().set_caption(&new.library, &new.name, &new.caption)?;
    done()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetLocation {
    library: String,
    name: String,
    location: Option<(f64, f64)>,
}

async fn location(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let new: SetLocation = read(&body)?;
    server.state().set_location(&new.library, &new.name, new.location)?;
    done()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remove {
    library: String,
    name: String,
}

async fn remove(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let gone: Remove = read(&body)?;
    server.state().remove(&gone.library, &gone.name)?;
    done()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Move {
    from: String,
    to: String,
    name: String,
}

async fn move_photo(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let one: Move = read(&body)?;
    server.state().move_photo(&one.from, &one.to, &one.name)?;
    done()
}

/// Sets the given switches and keeps the others.
async fn switches(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let new: serde_json::Map<String, Value> = read(&body)?;
    let mut state = server.state();
    let mut all = json!(state.switches);
    for (name, value) in new {
        all[name] = value;
    }
    state.switches = serde_json::from_value::<Switches>(all).map_err(|e| Wrong(e.to_string()))?;
    Ok(Json(json!(state.switches)))
}

fn once() -> u32 {
    1
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fail {
    operation: String,
    #[serde(default = "once")]
    times: u32,
    status: u16,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Value,
}

async fn fail(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let Fail { operation, times, status, headers, body } = read(&body)?;
    let planned = Planned::Answer { status, headers: headers.into_iter().collect(), body };
    server.state().plan(&operation, times, planned)?;
    done()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Next {
    operation: String,
    #[serde(default = "once")]
    times: u32,
}

async fn lose(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let next: Next = read(&body)?;
    server.state().plan(&next.operation, next.times, Planned::Lose)?;
    done()
}

async fn stall(Extract(server): Extract<Arc<Server>>, body: Bytes) -> Answer {
    let next: Next = read(&body)?;
    server.state().plan(&next.operation, next.times, Planned::Stall)?;
    done()
}

async fn end_sessions(Extract(server): Extract<Arc<Server>>) -> Answer {
    server.state().end_sessions();
    done()
}

async fn sign_out(Extract(server): Extract<Arc<Server>>) -> Answer {
    server.state().sign_out();
    done()
}

async fn expire_tokens(Extract(server): Extract<Arc<Server>>) -> Answer {
    server.state().token_generation += 1;
    done()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToSign {
    authenticator_data: String,
    client_data_hash: String,
}

async fn sign(body: Bytes) -> Answer {
    let asked: ToSign = read(&body)?;
    let signature = sign_with_key(&bytes_of(&asked.authenticator_data)?, &bytes_of(&asked.client_data_hash)?);
    Ok(Json(json!({ "signature": BASE64.encode(signature) })))
}

async fn reset(Extract(server): Extract<Arc<Server>>) -> Answer {
    let mut state = server.state();
    *state = State::new(state.root.clone(), state.home.clone());
    done()
}
