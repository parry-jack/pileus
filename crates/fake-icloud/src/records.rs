//! CloudKit's view of the libraries: zones, records, changes and moves.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State as Extract};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value, json};

use crate::albums;
use crate::details::{self, CAPTION, LOCATION};
use crate::http::{Refusal, demand, is_from_the_account, json_of, list, text};
use crate::library::{SPARSE, int, string};
use crate::server::Server;
use crate::state::State;
use crate::transfers::RAW_FIELD;

/// CloudKit's maximum number of records per request.
const MOST_AT_ONCE: usize = 200;

type Answer = Result<Response, Refusal>;
type Asked = Query<BTreeMap<String, String>>;

/// The library named in a request. Clients must send the complete zone id.
pub(crate) fn library_of(state: &State, database: &str, zone: &Value) -> Result<String, Refusal> {
    demand!(["private", "shared"].contains(&database), "there is no database {database}");
    let name = text(zone, "zoneName")?;
    let Some(whole) = state.zones(database).into_iter().find(|z| z["zoneName"] == name) else {
        return Err(Refusal::cloudkit(404, "ZONE_NOT_FOUND", "Zone does not exist"));
    };
    demand!(*zone == whole, "the zone is {zone}, not the complete zone id {whole}");
    Ok(name.into())
}

pub(crate) async fn zones(
    Extract(server): Extract<Arc<Server>>,
    Path(database): Path<String>,
    Query(query): Asked,
    headers: HeaderMap,
) -> Answer {
    let state = server.state();
    is_from_the_account(&state, &headers, &query)?;
    demand!(["private", "shared"].contains(&database.as_str()), "there is no database {database}");
    let mut zones: Vec<_> = state.zones(&database).into_iter().map(|zone| json!({ "zoneID": zone })).collect();
    for zone in &mut zones {
        zone["syncToken"] = json!("not a token for changes/zone");
        zone["atomic"] = json!(true);
    }
    if database == "private" {
        // A Shared Library that no longer exists.
        let old =
            json!({ "zoneName": "SharedSync-0", "ownerRecordName": crate::OWNER, "zoneType": "REGULAR_CUSTOM_ZONE" });
        zones.insert(0, json!({ "zoneID": old, "deleted": true }));
    }
    Ok(Json(json!({ "zones": zones })).into_response())
}

pub(crate) async fn lookup(
    Extract(server): Extract<Arc<Server>>,
    Path(database): Path<String>,
    Query(query): Asked,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let mut state = server.state();
    is_from_the_account(&state, &headers, &query)?;
    let body = json_of(&body)?;
    let zone = &body["zoneID"];
    let library = library_of(&state, &database, zone)?;
    let asked = list(&body, "records")?;
    demand!(asked.len() <= MOST_AT_ONCE, "{} records in one request, CloudKit allows {MOST_AT_ONCE}", asked.len());
    let names = asked.iter().map(|r| text(r, "recordName")).collect::<Result<Vec<_>, _>>()?;

    let records = state.libraries.get(&library);
    let find = |name: &&str| match records.and_then(|records| records.get(name)) {
        Some(record) => record.to_json(name, zone, &body["desiredKeys"]),
        None => json!({ "recordName": name, "reason": "Record not found", "serverErrorCode": "NOT_FOUND" }),
    };
    let found: Vec<_> = names.iter().map(find).collect();

    if state.switches.stale_lookups > 0 {
        state.switches.stale_lookups -= 1;
        for name in names {
            // Missing records have no change tag to make stale.
            let _ = state.change(&library, name, &Map::new());
        }
    }
    Ok(Json(json!({ "records": found })).into_response())
}

/// A change in progress. Dropping it ends the change, also when the client disconnects.
pub(crate) struct Turn {
    server: Arc<Server>,
    /// Whether another change was in progress at the start.
    clashes: bool,
}

impl Turn {
    pub(crate) async fn take(server: &Arc<Server>) -> Self {
        let (turn, takes) = {
            let mut state = server.state();
            let clashes = state.changing > 0;
            state.changing += 1;
            state.clashes += u32::from(clashes);
            (Self { server: Arc::clone(server), clashes }, state.switches.change_ms)
        };
        tokio::time::sleep(Duration::from_millis(takes)).await;
        turn
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut state = self.server.state();
        state.changing = state.changing.saturating_sub(1);
    }
}

pub(crate) fn refused(name: &str, code: &str, reason: &str) -> Value {
    json!({ "recordName": name, "serverErrorCode": code, "reason": reason })
}

/// What an operation does to a record.
pub(crate) enum Write {
    Create { kind: String, fields: Map<String, Value> },
    Change(Map<String, Value>),
    Remove,
}

pub(crate) async fn modify(
    Extract(server): Extract<Arc<Server>>,
    Path(database): Path<String>,
    Query(query): Asked,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let turn = Turn::take(&server).await;
    let mut state = server.state();
    is_from_the_account(&state, &headers, &query)?;
    let body = json_of(&body)?;
    let zone = &body["zoneID"];
    let library = library_of(&state, &database, zone)?;
    let operations = list(&body, "operations")?;
    demand!(
        operations.len() <= MOST_AT_ONCE,
        "{} operations in one request, CloudKit allows {MOST_AT_ONCE}",
        operations.len()
    );

    let mut changes = Vec::new();
    let mut names = BTreeSet::new();
    for operation in operations {
        let record = &operation["record"];
        let name = text(record, "recordName")?;
        demand!(names.insert(name), "{name} is listed twice");
        let write = if let Some(code) = state.switches.refused_records.get(name) {
            Err(refused(name, code, "refused by refused_records"))
        } else {
            match text(operation, "operationType")? {
                "update" => check(&state, &library, record)?.map(Write::Change),
                "create" => albums::create(&state, &library, record)?,
                "forceDelete" => Ok(albums::remove(&state, &library, name)?),
                other => return Err(Refusal::Complaint(format!("operationType is {other}"))),
            }
        };
        changes.push((name, write));
    }

    let busy = state.switches.busy_changes > 0;
    state.switches.busy_changes = state.switches.busy_changes.saturating_sub(1);
    let one_refused = changes.iter().any(|(_, change)| change.is_err());
    let all_or_nothing = body["atomic"] != false;
    let mut answers = Vec::new();
    for (name, change) in changes {
        answers.push(match change {
            _ if busy || turn.clashes => refused(name, "ATOMIC_ERROR", "atomic batch failed"),
            Err(no) => no,
            Ok(_) if one_refused && all_or_nothing => {
                refused(name, "ATOMIC_ERROR", "Record was not saved, as another one of the atomic batch failed")
            }
            Ok(Write::Create { kind, fields }) => {
                state.write(&library, name, &kind, fields).map_err(Refusal::Complaint)?;
                state.record(&library, name).unwrap_or_default()
            }
            Ok(Write::Change(fields)) => {
                state.change(&library, name, &fields).map_err(Refusal::Complaint)?;
                state.record(&library, name).unwrap_or_default()
            }
            Ok(Write::Remove) => {
                // Deleting a missing record succeeds.
                let _ = state.remove(&library, name);
                json!({ "recordName": name, "deleted": true })
            }
        });
    }
    Ok(Json(json!({ "records": answers })).into_response())
}

/// Validates an update. The inner error refuses only this record.
fn check(state: &State, library: &str, change: &Value) -> Result<Result<Map<String, Value>, Value>, Refusal> {
    let name = text(change, "recordName")?;
    let kind = text(change, "recordType")?;
    let tag = text(change, "recordChangeTag")?;
    let fields = change["fields"].as_object().filter(|fields| !fields.is_empty());
    let fields = fields.ok_or_else(|| Refusal::Complaint(format!("{name} has no fields")))?;
    let Some(record) = state.libraries.get(library).and_then(|records| records.get(name)) else {
        return Ok(Err(refused(name, "NOT_FOUND", "record not found")));
    };
    demand!(record.kind == kind, "{name} is a {}, not a {kind}", record.kind);
    if record.tag != tag {
        let mut no = refused(name, "CONFLICT", "client oplock error updating record");
        no["serverRecord"] = state.record(library, name).unwrap_or_default();
        return Ok(Err(no));
    }
    demand!(!record.is_set(SPARSE), "{name} is changed here, but has moved to another library");
    match kind {
        "CPLMaster" => raw_fields(state, library, name, fields).map(Ok),
        "CPLAsset" => seen_fields(name, fields).map(Ok),
        albums::ALBUM => albums::change(name, fields).map(Ok),
        albums::IN_ALBUM => albums::put_back(state, name, fields).map(Ok),
        _ => Err(Refusal::Complaint(format!("clients don't change records of type {kind}"))),
    }
}

/// Clients can set the favorite and Recently Deleted flags of an asset, its caption and its location.
fn seen_fields(name: &str, fields: &Map<String, Value>) -> Result<Map<String, Value>, Refusal> {
    let mut new = Map::new();
    for (field, value) in fields {
        if [CAPTION, LOCATION].contains(&field.as_str()) {
            new.insert(field.clone(), details::check(name, field, value)?);
            continue;
        }
        demand!(["isFavorite", "isDeleted"].contains(&field.as_str()), "clients don't change {field} of {name}");
        let set = value["value"].as_i64().filter(|set| [0, 1].contains(set));
        let set = set.ok_or_else(|| Refusal::Complaint(format!("{field} of {name} is {value}, not 0 or 1")))?;
        new.insert(field.clone(), int(set));
    }
    Ok(new)
}

/// Attaching a RAW needs all of its fields, and the receipt of a file uploaded for this record.
fn raw_fields(
    state: &State,
    library: &str,
    name: &str,
    fields: &Map<String, Value>,
) -> Result<Map<String, Value>, Refusal> {
    const PARTS: [&str; 6] = ["FileType", "FileSize", "Fingerprint", "Width", "Height", "Res"];
    let names = PARTS.map(|part| format!("resOriginalAlt{part}"));
    let same = fields.len() == names.len() && names.iter().all(|field| fields.contains_key(field));
    demand!(same, "{name} gets {:?}, not {names:?}", fields.keys().collect::<Vec<_>>());
    let [kind, size, print, width, height, resource] = names.each_ref().map(|field| &fields[field]["value"]);

    let type_id = kind.as_str().filter(|kind| kind.ends_with("raw-image"));
    let type_id = type_id.ok_or_else(|| Refusal::Complaint(format!("{kind} is not a RAW type")))?;
    let side = |value: &Value| {
        let side = value.as_i64().filter(|side| *side > 0);
        side.ok_or_else(|| Refusal::Complaint(format!("the width or height of the RAW in {name} is {value}")))
    };
    let receipt = state.receipt(resource)?;
    let meant = Some((library, name));
    let was_for = receipt.record.as_ref().map(|(library, name)| (library.as_str(), name.as_str()));
    demand!(was_for == meant, "the file for {name} was sent for {was_for:?}");
    demand!(*print == receipt.fingerprint, "the fingerprint of the RAW is {print}, not {}", receipt.fingerprint);
    demand!(*size == receipt.size, "the size of the RAW is {size}, not {}", receipt.size);

    let values = [
        string(type_id),
        int(i64::try_from(receipt.size).unwrap_or(i64::MAX)),
        string(&receipt.fingerprint),
        int(side(width)?),
        int(side(height)?),
        state.resource(&receipt.file, &receipt.fingerprint, receipt.size),
    ];
    Ok(names.into_iter().zip(values).collect())
}

/// Creates upload URLs for files that belong in a record.
pub(crate) async fn place(
    Extract(server): Extract<Arc<Server>>,
    Path(database): Path<String>,
    Query(query): Asked,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let mut state = server.state();
    is_from_the_account(&state, &headers, &query)?;
    let body = json_of(&body)?;
    let library = library_of(&state, &database, &body["zoneID"])?;
    if state.switches.storage_full {
        return Err(Refusal::cloudkit(400, "QUOTA_EXCEEDED", "Quota exceeded"));
    }
    let mut places = Vec::new();
    for token in list(&body, "tokens")? {
        let (kind, name, field) = (text(token, "recordType")?, text(token, "recordName")?, text(token, "fieldName")?);
        demand!((kind, field) == ("CPLMaster", RAW_FIELD), "a file for {field} of a {kind}");
        let url = state.slot(None, Some((library.clone(), name.to_owned())));
        places.push(json!({ "recordName": name, "fieldName": field, "url": url }));
    }
    Ok(Json(json!({ "tokens": places })).into_response())
}

/// A sync token: library, token generation, log position, and the position where the client started.
fn sync_token(library: &str, generation: u32, place: usize, new_since: usize) -> String {
    BASE64.encode(format!("{library} {generation} {place} {new_since}"))
}

/// The log position and where the client started. None for an unknown token.
fn read_sync_token(state: &State, library: &str, token: &str) -> Option<(usize, usize)> {
    let token = String::from_utf8(BASE64.decode(token).ok()?).ok()?;
    let [of, generation, place, new_since] = token.split(' ').collect::<Vec<_>>().try_into().ok()?;
    let (place, new_since): (usize, usize) = (place.parse().ok()?, new_since.parse().ok()?);
    let known = of == library && generation.parse() == Ok(state.token_generation);
    (known && place <= state.libraries.get(library)?.length()).then_some((place, new_since))
}

pub(crate) async fn changes(
    Extract(server): Extract<Arc<Server>>,
    Path(database): Path<String>,
    Query(query): Asked,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let state = server.state();
    is_from_the_account(&state, &headers, &query)?;
    let mut answers = Vec::new();
    for asked in list(&json_of(&body)?, "zones")? {
        let zone = &asked["zoneID"];
        let library = library_of(&state, &database, zone)?;
        let records = state.library(&library).map_err(Refusal::Complaint)?;
        let start = match &asked["syncToken"] {
            Value::Null => Some((0, records.length())),
            token => read_sync_token(&state, &library, token.as_str().unwrap_or_default()),
        };
        let Some((from, new_since)) = start else {
            // Apple reports an expired token, or one of another zone, with an error code that looks retryable.
            let (code, reason) = match asked["syncToken"].as_str().and_then(|token| BASE64.decode(token).ok()) {
                Some(_) => ("TRY_AGAIN_LATER", "client knowledge differs from server knowledge"),
                None => ("BAD_REQUEST", "Unknown sync continuation type"),
            };
            answers.push(json!({ "zoneID": zone, "serverErrorCode": code, "reason": reason }));
            continue;
        };
        let page = records.changes(from, new_since, state.switches.page_size);
        let kinds = asked["desiredRecordTypes"].as_array();
        // Count omitted records too: a page can be empty and still have more after it.
        let changed = page.changes.iter().filter_map(|(name, record)| match record {
            Some(record) if kinds.is_some_and(|kinds| !kinds.iter().any(|kind| *kind == record.kind)) => None,
            Some(record) => Some(record.to_json(name, zone, &asked["desiredKeys"])),
            None => Some(json!({ "recordName": name, "deleted": true })),
        });
        answers.push(json!({
            "zoneID": zone,
            "records": changed.collect::<Vec<_>>(),
            "syncToken": sync_token(&library, state.token_generation, page.next, new_since),
            "moreComing": page.next < records.length(),
        }));
    }
    Ok(Json(json!({ "zones": answers })).into_response())
}

/// The library at one end of a move. The owner's name determines the database.
fn end_of_a_move(state: &State, zone: &Value) -> Result<String, Refusal> {
    let is_there = |database: &&str| state.zones(database).iter().any(|z| z["zoneName"] == zone["zoneName"]);
    library_of(state, ["private", "shared"].into_iter().find(is_there).unwrap_or("private"), zone)
}

pub(crate) async fn move_photos(
    Extract(server): Extract<Arc<Server>>,
    Query(query): Asked,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let turn = Turn::take(&server).await;
    let mut state = server.state();
    is_from_the_account(&state, &headers, &query)?;
    let body = json_of(&body)?;
    let from = end_of_a_move(&state, &body["originZoneId"])?;
    let to = end_of_a_move(&state, &body["destinationZoneId"])?;
    demand!(from != to, "a move from {from} to itself");
    let operations = list(&body, "operations")?;
    demand!(
        operations.len() <= MOST_AT_ONCE,
        "{} operations in one request, Apple allows {MOST_AT_ONCE}",
        operations.len()
    );
    let names = operations.iter().map(|o| text(o, "originRecordId")).collect::<Result<Vec<_>, _>>()?;
    let different: BTreeSet<_> = names.iter().copied().collect();
    demand!(different.len() == names.len(), "a record is listed twice: {names:?}");

    let all_refused = |why: &Value| Ok(Json(json!({ "batchError": why, "operations": [] })).into_response());
    if turn.clashes {
        return all_refused(&json!({ "serverErrorCode": "ATOMIC_ERROR", "message": "atomic batch failed" }));
    }
    if let Some(why) = &state.switches.move_refusal {
        return all_refused(why);
    }

    let (masters, assets) = sort_out(&state, &from, &names)?;
    let gone = |asset: &&str| {
        let record = state.libraries.get(&from).and_then(|records| records.get(asset));
        !record.is_some_and(|record| record.is_a_photo_here())
    };
    if assets.len() > 1 && assets.iter().any(gone) {
        return all_refused(&json!({ "message": "One of the records cannot be moved" }));
    }

    let answer = |name: &str, kind: &str, no: Option<&str>| json!({ "movedRecord": { "recordName": name, "recordType": kind, "serverErrorCode": no } });
    let mut answers: Vec<_> = masters.iter().map(|name| answer(name, "CPLMaster", None)).collect();
    for asset in assets {
        let no = match state.switches.refused_records.get(asset) {
            Some(code) => Some(code.clone()),
            None => state.move_photo(&from, &to, asset).err().map(|_| "NOT_FOUND".into()),
        };
        answers.push(answer(asset, "CPLAsset", no.as_deref()));
    }
    Ok(Json(json!({ "operations": answers })).into_response())
}

/// Separates masters from assets, and complains if only one half of a photo is to move. A record that isn't here is
/// taken for a master if its name looks like one.
fn sort_out<'a>(state: &State, from: &str, names: &[&'a str]) -> Result<(Vec<&'a str>, Vec<&'a str>), Refusal> {
    let records = state.library(from).map_err(Refusal::Complaint)?;
    let is_master = |name: &&str| records.get(name).map_or(name.starts_with("m-"), |record| record.kind == "CPLMaster");
    let (masters, assets): (Vec<_>, Vec<_>) = names.iter().copied().partition(is_master);
    demand!(!assets.is_empty(), "a move of masters without their assets: {masters:?}");
    let master_of = |asset: &&str| records.get(asset).and_then(|record| record.master());
    for asset in &assets {
        let left_out = master_of(asset).filter(|master| !masters.contains(master));
        demand!(left_out.is_none(), "{asset} is moved without its master {left_out:?}");
    }
    let known = masters.iter().filter(|master| records.get(master).is_some());
    for master in known {
        demand!(assets.iter().any(|asset| master_of(asset) == Some(master)), "{master} is moved without its asset");
    }
    Ok((masters, assets))
}
