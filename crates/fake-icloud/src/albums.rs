//! Albums: one record per album, and one per photo in it.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State as Extract};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::PERSONAL;
use crate::http::{Refusal, demand, is_from_the_account, json_of, text};
use crate::library::{Record, int};
use crate::records::{Write, library_of, refused};
use crate::server::Server;
use crate::state::State;

pub(crate) const ALBUM: &str = "CPLAlbum";
pub(crate) const IN_ALBUM: &str = "CPLContainerRelation";
/// The fields that add a photo to an album.
const PLACE: [&str; 3] = ["itemId", "containerId", "position"];
/// The folders that contain all others. Every personal library has them.
const ROOT_FOLDERS: [&str; 2] = ["----Project-Root-Folder----", "----Root-Folder----"];
const FOLDER: i64 = 3;
/// The highest position in a list.
const LAST: i64 = 1 << 53;

/// A visible album.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Album {
    /// Its record name.
    pub id: String,
    /// Its title.
    pub name: String,
    /// The asset ids of its photos, in order.
    pub photos: Vec<String>,
}

fn number(record: &Record, field: &str) -> i64 {
    record.fields.get(field).and_then(|f| f["value"].as_i64()).unwrap_or(0)
}

fn value<'a>(record: &'a Record, field: &str) -> &'a str {
    record.fields.get(field).and_then(|f| f["value"].as_str()).unwrap_or("")
}

fn is_there(record: &Record) -> bool {
    !record.is_set("isDeleted") && !record.is_set("isExpunged")
}

impl State {
    pub(crate) fn add_root_folders(&mut self) {
        let fields = Map::from_iter([("albumType".into(), int(FOLDER)), ("position".into(), int(0))]);
        for name in ROOT_FOLDERS {
            // The personal library always exists.
            let _ = self.write(PERSONAL, name, ALBUM, fields.clone());
        }
    }

    /// The records of one type in the personal library, by position.
    fn in_order(&self, kind: &str) -> Vec<(&str, &Record)> {
        let records = self.library(PERSONAL).into_iter().flat_map(crate::library::Library::records);
        let mut records: Vec<_> = records.filter(|(_, record)| record.kind == kind && is_there(record)).collect();
        records.sort_by_key(|(_, record)| number(record, "position"));
        records
    }

    pub(crate) fn albums(&self) -> Vec<Album> {
        let photos = self.in_order(IN_ALBUM);
        let photos_of = |album: &str| {
            let inside = photos.iter().filter(|(_, photo)| value(photo, "containerId") == album);
            inside.map(|(_, photo)| value(photo, "itemId").to_owned()).collect()
        };
        let album = |(id, record): (&str, &Record)| {
            let name = BASE64.decode(value(record, "albumNameEnc")).unwrap_or_default();
            Album { id: id.into(), name: String::from_utf8_lossy(&name).into_owned(), photos: photos_of(id) }
        };
        let albums = self.in_order(ALBUM).into_iter().filter(|(_, record)| number(record, "albumType") != FOLDER);
        albums.map(album).collect()
    }
}

pub(crate) async fn query(
    Extract(server): Extract<Arc<Server>>,
    Path(database): Path<String>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    let state = server.state();
    is_from_the_account(&state, &headers, &query)?;
    let body = json_of(&body)?;
    let library = library_of(&state, &database, &body["zoneID"])?;
    demand!(library == PERSONAL, "there are albums in {PERSONAL} only");
    demand!(body["query"] == json!({ "recordType": "CPLAlbumByPositionLive" }), "unknown query: {}", body["query"]);
    let limit = body["resultsLimit"].as_u64().filter(|limit| (1..=200).contains(limit));
    let limit = limit.ok_or_else(|| Refusal::Complaint(format!("resultsLimit is {}", body["resultsLimit"])))?;
    let albums = state.in_order(ALBUM).into_iter().take(usize::try_from(limit).unwrap_or(200));
    let albums = albums.map(|(name, album)| album.to_json(name, &body["zoneID"], &body["desiredKeys"]));
    Ok(Json(json!({ "records": albums.collect::<Vec<_>>() })).into_response())
}

/// Creates an album, or adds a photo to one.
pub(crate) fn create(state: &State, library: &str, record: &Value) -> Result<Result<Write, Value>, Refusal> {
    demand!(library == PERSONAL, "there are albums in {PERSONAL} only");
    let (name, kind) = (text(record, "recordName")?, text(record, "recordType")?);
    let fields = record["fields"].as_object();
    let fields = fields.ok_or_else(|| Refusal::Complaint(format!("{name} has no fields")))?;
    demand!(record["recordChangeTag"].is_null(), "{name} is new, but has a change tag");
    match kind {
        ALBUM => check_album(name, fields)?,
        IN_ALBUM => {
            has_fields(name, fields, &PLACE)?;
            check_photo(state, name, fields)?;
        }
        _ => return Err(Refusal::Complaint(format!("clients don't create records of type {kind}"))),
    }
    if state.library(library).is_ok_and(|records| records.get(name).is_some()) {
        return Ok(Err(refused(name, "CONFLICT", "record to insert already exists")));
    }
    Ok(Ok(Write::Create { kind: kind.into(), fields: fields.clone() }))
}

fn position(name: &str, fields: &Map<String, Value>) -> Result<(), Refusal> {
    let position = &fields["position"];
    let is_one = position["value"].as_i64().is_some_and(|place| (0..LAST).contains(&place));
    demand!(is_one && position["type"] == "INT64", "the position of {name} is {position}");
    Ok(())
}

fn has_fields(name: &str, fields: &Map<String, Value>, expected: &[&str]) -> Result<(), Refusal> {
    let is_so = fields.len() == expected.len() && expected.iter().all(|field| fields.contains_key(*field));
    demand!(is_so, "{name} has {:?}, not {expected:?}", fields.keys().collect::<Vec<_>>());
    Ok(())
}

fn check_album(name: &str, fields: &Map<String, Value>) -> Result<(), Refusal> {
    let numbers = [("albumType", 0), ("isDeleted", 0), ("isExpunged", 0), ("sortAscending", 1), ("sortType", 1)];
    let expected: Vec<_> = numbers.iter().map(|(field, _)| *field).chain(["albumNameEnc", "position"]).collect();
    has_fields(name, fields, &expected)?;
    for (field, number) in numbers {
        demand!(fields[field] == json!({ "value": number, "type": "INT64" }), "{field} is {}", fields[field]);
    }
    demand!(is_name(&fields["albumNameEnc"]), "the album's name is {}", fields["albumNameEnc"]);
    position(name, fields)
}

fn is_name(called: &Value) -> bool {
    let is_text = |bytes: Vec<u8>| String::from_utf8(bytes).is_ok_and(|name| !name.is_empty());
    let is_text = called["value"].as_str().and_then(|name| BASE64.decode(name).ok()).is_some_and(is_text);
    is_text && called["type"] == "ENCRYPTED_BYTES"
}

fn check_photo(state: &State, name: &str, fields: &Map<String, Value>) -> Result<(), Refusal> {
    let (photo, album) = (text(&fields["itemId"], "value")?, text(&fields["containerId"], "value")?);
    demand!(name == format!("{photo}-IN-{album}"), "{name} puts {photo} into {album}");
    demand!(["itemId", "containerId"].iter().all(|f| fields[*f]["type"] == "STRING"), "{name} has fields of no type");
    let is_photo = |library: &crate::library::Library| library.get(photo).is_some_and(Record::is_a_photo_here);
    demand!(state.libraries.values().any(is_photo), "{photo} is in neither library");
    let album = state.library(PERSONAL).ok().and_then(|library| library.get(album));
    demand!(album.is_some_and(|r| r.kind == ALBUM && is_there(r)), "the album of {name} doesn't exist");
    position(name, fields)
}

/// Clients can rename and delete an album, and record that it changed.
pub(crate) fn change(name: &str, fields: &Map<String, Value>) -> Result<Map<String, Value>, Refusal> {
    for (field, value) in fields {
        let is_fine = match field.as_str() {
            "albumNameEnc" => is_name(value),
            "isDeleted" => *value == json!({ "value": 1, "type": "INT64" }),
            "userModificationDate" => value["value"].is_i64() && value["type"] == "TIMESTAMP",
            _ => false,
        };
        demand!(is_fine, "clients don't set {field} of the album {name} to {value}");
    }
    Ok(fields.clone())
}

/// Adds a photo back to an album it was removed from.
pub(crate) fn put_back(state: &State, name: &str, fields: &Map<String, Value>) -> Result<Map<String, Value>, Refusal> {
    has_fields(name, fields, &[&PLACE[..], &["isDeleted", "isExpunged"]].concat())?;
    let is_back = ["isDeleted", "isExpunged"].iter().all(|f| fields[*f] == json!({ "value": 0, "type": "INT64" }));
    demand!(is_back, "{name} is changed and still deleted");
    check_photo(state, name, fields)?;
    Ok(fields.clone())
}

/// Removes a photo from an album. Clients permanently delete no other records.
pub(crate) fn remove(state: &State, library: &str, name: &str) -> Result<Write, Refusal> {
    demand!(library == PERSONAL, "there are albums in {PERSONAL} only");
    let record = state.library(library).ok().and_then(|records| records.get(name));
    demand!(record.is_none_or(|record| record.kind == IN_ALBUM), "{name} is not a photo in an album");
    Ok(Write::Remove)
}
