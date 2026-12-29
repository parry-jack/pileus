//! The web API of CloudKit, for any iCloud service.
//!
//! A container has a private database, with the zones of the account, and a shared one, with zones that others share. A
//! record has a name, a type, a change tag that is new after each change, and fields.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::client::{Client, Service};
use crate::error::{Error, ErrorKind, Result};

/// The maximum number of records in one request.
pub(crate) const MAX_RECORDS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Database {
    Private,
    Shared,
}

impl Database {
    fn path(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Shared => "shared",
        }
    }
}

/// A zone, and the client to access it.
pub(crate) struct Zone {
    client: Arc<Client>,
    container: &'static str,
    pub database: Database,
    /// Unchanged from Apple's answer, since requests need it in the same form.
    pub id: Value,
}

/// Lists all zones of a database.
pub(crate) async fn list_zones(
    client: &Arc<Client>,
    operation: &'static str,
    container: &'static str,
    database: Database,
) -> Result<Vec<Zone>> {
    let path = path(container, database, "zones/list");
    let value = client.read(operation, Service::Database, &path, None).await?;
    let zones = value["zones"].as_array().ok_or_else(|| Error::unexpected(operation, "the zones are missing"))?;
    let zones = zones.iter().filter(|zone| zone["deleted"] != true).map(|zone| {
        let mut id = zone["zoneID"].clone();
        // Keep only the fields that identify the zone.
        if let Some(id) = id.as_object_mut() {
            id.retain(|key, _| matches!(key.as_str(), "zoneName" | "ownerRecordName" | "zoneType"));
        }
        Zone { client: client.clone(), container, database, id }
    });
    Ok(zones.collect())
}

fn path(container: &str, database: Database, what: &str) -> String {
    format!("database/1/{container}/production/{}/{what}", database.path())
}

/// A page of changes in a zone.
pub(crate) struct ZoneChanges {
    pub records: Vec<Record>,
    pub token: String,
    pub has_more: bool,
}

/// One operation of a request to change records.
#[derive(Debug)]
pub(crate) struct Operation(Value);

impl Operation {
    /// Creates a record. The caller chooses the name, so repeating this cannot create a second one.
    pub(crate) fn create(record_type: &str, name: &str, fields: &Value) -> Self {
        let record = json!({ "recordName": name, "recordType": record_type, "fields": fields });
        Self(json!({ "operationType": "create", "record": record }))
    }

    /// Changes some fields of a record. Fails if the record has changed since it was read.
    pub(crate) fn update(record: &Record, record_type: &str, fields: &Value) -> Self {
        let record = json!({
            "recordName": record.name(), "recordType": record_type,
            "recordChangeTag": record.0["recordChangeTag"], "fields": fields,
        });
        Self(json!({ "operationType": "update", "record": record }))
    }

    /// Deletes a record, even if it has changed since it was read.
    pub(crate) fn delete(name: &str) -> Self {
        Self(json!({ "operationType": "forceDelete", "record": { "recordName": name } }))
    }

    /// The name of the record.
    pub(crate) fn record_name(&self) -> &str {
        self.0["record"]["recordName"].as_str().unwrap_or("")
    }
}

impl Zone {
    pub(crate) fn name(&self) -> &str {
        self.id["zoneName"].as_str().unwrap_or("")
    }

    pub(crate) fn owner(&self) -> &str {
        self.id["ownerRecordName"].as_str().unwrap_or("")
    }

    pub(crate) fn client(&self) -> &Arc<Client> {
        &self.client
    }

    fn path(&self, what: &str) -> String {
        path(self.container, self.database, what)
    }

    /// Fetches a page of about two hundred changes since a token, or of all records without one.
    pub(crate) async fn changes(
        &self,
        operation: &'static str,
        since: Option<&str>,
        record_types: &[&str],
        fields: &[&str],
    ) -> Result<ZoneChanges> {
        let mut zone = json!({
            "zoneID": self.id, "desiredKeys": fields, "desiredRecordTypes": record_types,
        });
        if let Some(since) = since {
            zone["syncToken"] = json!(since);
        }
        let body = json!({ "zones": [zone] });
        let mut attempts = self.client.attempts();
        loop {
            let value = self.client.read(operation, Service::Database, &self.path("changes/zone"), Some(&body)).await?;
            let zone = &value["zones"][0];
            if zone["serverErrorCode"].is_string() {
                let error = Error::from_refusal(operation, zone);
                if error.is_transient() {
                    attempts.pause(error).await?;
                    continue;
                }
                return Err(error);
            }
            let token =
                zone["syncToken"].as_str().ok_or_else(|| Error::unexpected(operation, "the sync token is missing"))?;
            let records =
                zone["records"].as_array().ok_or_else(|| Error::unexpected(operation, "the records are missing"))?;
            let has_more = zone["moreComing"] == true;
            if has_more && since == Some(token) {
                // Otherwise a caller that reads all pages would never finish.
                return Err(Error::unexpected(operation, "the next page is the same one"));
            }
            return Ok(ZoneChanges {
                records: records.iter().cloned().map(Record).collect(),
                token: token.to_owned(),
                has_more,
            });
        }
    }

    /// Looks up records, and retries after every transient error.
    pub(crate) async fn read_records(
        &self,
        operation: &'static str,
        names: &[&str],
        fields: &[&str],
    ) -> Result<Records> {
        let mut attempts = self.client.attempts();
        loop {
            // For retries, a transient error of one record counts as one of the whole answer.
            let result = self.lookup(operation, names, fields).await;
            let error = match &result {
                Err(error) => error,
                Ok(records) => match records.transient_error() {
                    Some(error) => error,
                    None => return result,
                },
            };
            if !error.is_transient() {
                return result;
            }
            if attempts.pause(error.clone()).await.is_err() {
                return result;
            }
        }
    }

    /// Looks up records, without retries.
    pub(crate) async fn lookup(&self, operation: &'static str, names: &[&str], fields: &[&str]) -> Result<Records> {
        let names: Vec<_> = names.iter().map(|name| json!({ "recordName": name })).collect();
        let body = json!({ "records": names, "zoneID": self.id, "desiredKeys": fields });
        let value = self.client.call(operation, Service::Database, &self.path("records/lookup"), Some(&body)).await?;
        Records::read(operation, &value)
    }

    /// Changes records: each on its own, or all or none if `atomic`.
    pub(crate) async fn modify(
        &self,
        operation: &'static str,
        operations: Vec<Operation>,
        atomic: bool,
    ) -> Result<Records> {
        let operations: Vec<_> = operations.into_iter().map(|operation| operation.0).collect();
        let body = json!({ "operations": operations, "zoneID": self.id, "atomic": atomic });
        let value = self.client.call(operation, Service::Database, &self.path("records/modify"), Some(&body)).await?;
        Records::read(operation, &value)
    }

    /// Reads the first records of an index, without retries.
    pub(crate) async fn query(
        &self,
        operation: &'static str,
        index: &str,
        limit: usize,
        fields: &[&str],
    ) -> Result<Vec<Record>> {
        let body = json!({
            "query": { "recordType": index }, "resultsLimit": limit, "zoneID": self.id, "desiredKeys": fields,
        });
        let value = self.client.call(operation, Service::Database, &self.path("records/query"), Some(&body)).await?;
        let records =
            value["records"].as_array().ok_or_else(|| Error::unexpected(operation, "the records are missing"))?;
        Ok(records.iter().cloned().map(Record).collect())
    }

    /// Gets a URL to upload a file that becomes a field of a record.
    pub(crate) async fn upload_url(
        &self,
        operation: &'static str,
        record_type: &str,
        record_name: &str,
        field: &str,
    ) -> Result<String> {
        let token = json!({ "recordType": record_type, "recordName": record_name, "fieldName": field });
        let body = json!({ "tokens": [token], "zoneID": self.id });
        let value = self.client.read(operation, Service::Database, &self.path("assets/upload"), Some(&body)).await?;
        let url = value["tokens"][0]["url"].as_str();
        url.map(str::to_owned).ok_or_else(|| Error::unexpected(operation, "the upload URL is missing"))
    }
}

/// Apple's answer for each of several records.
#[derive(Debug)]
pub(crate) struct Records {
    operation: &'static str,
    results: HashMap<String, Result<Record>>,
}

impl Records {
    fn read(operation: &'static str, value: &Value) -> Result<Self> {
        let records =
            value["records"].as_array().ok_or_else(|| Error::unexpected(operation, "the records are missing"))?;
        // The zone is gone. That must not look as if each record were gone.
        if let Some(record) = records.iter().find(|record| record["serverErrorCode"] == "ZONE_NOT_FOUND") {
            return Err(Error::from_refusal(operation, record));
        }
        let named = |record: &Value| {
            let name = record["recordName"].as_str()?.to_owned();
            let refused = record["serverErrorCode"].is_string();
            let result = if refused { Err(Error::from_refusal(operation, record)) } else { Ok(Record(record.clone())) };
            Some((name, result))
        };
        Ok(Self { operation, results: records.iter().filter_map(named).collect() })
    }

    /// Returns the answer for one record. A missing answer is an error, so that it does not look as if the record were
    /// gone.
    pub(crate) fn get(&self, name: &str) -> Result<&Record> {
        match self.results.get(name) {
            Some(result) => result.as_ref().map_err(Clone::clone),
            None => Err(Error::unexpected(self.operation, "a record is missing")),
        }
    }

    /// Returns a record, or `None` if it does not exist or was deleted.
    pub(crate) fn find(&self, name: &str) -> Result<Option<&Record>> {
        match self.get(name) {
            Ok(record) => Ok(Some(record).filter(|record| !record.is_deleted())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Whether an atomic change was made. If not, returns the error that caused it, not those of the records that
    /// failed with it.
    pub(crate) fn all_or_none(&self, names: &[String]) -> Result<()> {
        let mut errors: Vec<_> = names.iter().filter_map(|name| self.get(name).err()).collect();
        errors.sort_by_key(|error| error.kind() == ErrorKind::Conflict);
        errors.into_iter().next().map_or(Ok(()), Err)
    }

    fn transient_error(&self) -> Option<&Error> {
        self.results.values().filter_map(|result| result.as_ref().err()).find(|error| error.is_transient())
    }
}

/// A record from Apple's answer.
#[derive(Clone, Debug)]
pub(crate) struct Record(Value);

impl Record {
    #[cfg(test)]
    pub(crate) fn from_json(value: Value) -> Self {
        Self(value)
    }

    pub(crate) fn name(&self) -> &str {
        self.0["recordName"].as_str().unwrap_or("")
    }

    pub(crate) fn record_type(&self) -> Option<&str> {
        self.0["recordType"].as_str()
    }

    pub(crate) fn is_deleted(&self) -> bool {
        self.0["deleted"] == true
    }

    pub(crate) fn field(&self, name: &str) -> &Value {
        &self.0["fields"][name]["value"]
    }

    /// The type of a field, such as `STRING` or `ENCRYPTED_BYTES`. Apple sometimes leaves it out.
    pub(crate) fn field_type(&self, name: &str) -> Option<&str> {
        self.0["fields"][name]["type"].as_str()
    }

    pub(crate) fn text(&self, name: &str) -> Option<&str> {
        self.field(name).as_str().filter(|text| !text.is_empty())
    }

    /// Booleans are numbers.
    pub(crate) fn flag(&self, name: &str) -> bool {
        self.field(name).as_i64().unwrap_or(0) != 0
    }
}
