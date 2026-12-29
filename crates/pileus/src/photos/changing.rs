//! Changing existing photos: favorites, captions, locations, deleting and moving.

use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};

use super::batch::{Batch, BatchOutcome};
use super::details::{CAPTION, LOCATION, Location, location_value, read_location};
use super::library::{Library, MAX_PHOTOS, not_found, unique_names};
use super::records::{
    ASSET, CAPTURED_AT, IS_DELETED, IS_FAVORITE, PhotoId, STATE_FIELDS, encrypted, is_here, read_text, read_time,
};
use crate::client::Service;
use crate::cloudkit::{Operation, Record, Records};
use crate::error::{Error, ErrorKind, Result, error_code};
use crate::retry::Attempts;

const MOVE: &str = "move photos";

/// How often to retry a move that Apple refused without a reason. Sometimes it does so for all photos, and accepts them
/// seconds later.
const UNEXPLAINED: u32 = 2;

impl Library {
    /// Marks photos as favorites, or unmarks them. In a Shared Library everyone sees this.
    pub async fn set_favorite(&self, ids: &[PhotoId], favorite: bool) -> BatchOutcome {
        let change = if favorite { AssetChange::Favorite } else { AssetChange::NoFavorite };
        self.change_assets("set favorites", ids, &same_for_all(ids, change)).await
    }

    /// Sets the captions of photos. An empty one removes the caption. In a Shared Library everyone sees this.
    ///
    /// If a photo is listed twice, the last caption counts.
    pub async fn set_captions(&self, captions: &[(PhotoId, String)]) -> BatchOutcome {
        let (ids, changes) = one_for_each(captions, |caption| AssetChange::Caption(caption));
        self.change_assets("set captions", &ids, &changes).await
    }

    /// Sets where photos were taken, or removes their location with `None`. In a Shared Library everyone sees this.
    ///
    /// The altitude, speed and direction that a camera recorded are lost. If a photo is listed twice, the last location
    /// counts.
    pub async fn set_locations(&self, locations: &[(PhotoId, Option<Location>)]) -> BatchOutcome {
        let (ids, changes) = one_for_each(locations, |location| AssetChange::Location(*location));
        self.change_assets("set locations", &ids, &changes).await
    }

    /// Moves photos to Recently Deleted. People can restore them for 30 days.
    pub async fn delete(&self, ids: &[PhotoId]) -> BatchOutcome {
        self.change_assets("delete photos", ids, &same_for_all(ids, AssetChange::Delete)).await
    }

    async fn change_assets(
        &self,
        operation: &'static str,
        ids: &[PhotoId],
        changes: &AssetChanges<'_>,
    ) -> BatchOutcome {
        let mut batch = Batch::new(ids);
        let mut broken_off = Ok(());
        for ids in batch.unique().chunks(MAX_PHOTOS) {
            broken_off = self.change_some(operation, ids, changes, &mut batch).await;
            if broken_off.is_err() {
                break;
            }
        }
        batch.finish(broken_off, operation)
    }

    /// Changes up to a hundred photos. Returns an error only if it is not about a single photo.
    async fn change_some<'a>(
        &self,
        operation: &'static str,
        ids: &[&'a PhotoId],
        changes: &AssetChanges<'_>,
        batch: &mut Batch<'a>,
    ) -> Result<()> {
        let mut attempts = self.zone().client().attempts();
        let mut waiting = ids.to_vec();
        while !waiting.is_empty() {
            let results = match self.change_once(operation, &waiting, changes).await {
                Ok(results) => results,
                Err(failed) => {
                    failed.pause(&mut attempts).await?;
                    continue;
                }
            };
            let mut refused_for_now = Vec::new();
            for (id, result) in results {
                match result {
                    Err(error) if error.says_nothing_was_done() => refused_for_now.push((id, error)),
                    result => batch.settle(id, result),
                }
            }
            waiting = wait_with(refused_for_now, &mut attempts, batch).await;
        }
        Ok(())
    }

    /// Looks up photos, and changes those that need it. Holds the lock for changes.
    async fn change_once<'a>(
        &self,
        operation: &'static str,
        ids: &[&'a PhotoId],
        changes: &AssetChanges<'_>,
    ) -> Result<Vec<(&'a PhotoId, Result<()>)>, Failed> {
        let _guard = self.zone().client().changes.lock().await;
        let names = unique_names(ids.iter().map(|id| id.asset_id()));
        let found = self.zone().lookup(operation, &names, &CHANGED_FIELDS).await.map_err(Failed::before_change)?;

        let mut updates = Vec::new();
        for name in &names {
            let change = changes[name];
            if let Ok(Some(record)) = found.find(name)
                && change.is_needed(record) == Some(true)
            {
                updates.push(Operation::update(record, ASSET, &change.fields(record)));
            }
        }
        let updated = if updates.is_empty() {
            None
        } else {
            Some(self.zone().modify(operation, updates, false).await.map_err(Failed::during_change)?)
        };
        let result = |id: &PhotoId| {
            let record = found.find(id.asset_id())?.ok_or_else(|| not_found(operation))?;
            if !changes[id.asset_id()].is_needed(record).ok_or_else(|| not_found(operation))? {
                return Ok(());
            }
            match &updated {
                Some(records) => records.get(id.asset_id()).map(drop),
                None => Ok(()),
            }
        };
        Ok(ids.iter().map(|id| (*id, result(id))).collect())
    }

    /// Moves photos to the other library of the same account, with all their files. They keep their [`PhotoId`]s.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::NotFound`] for a photo that is in neither library. One that is already in the destination counts as
    /// moved.
    pub async fn move_to(&self, destination: &Self, ids: &[PhotoId]) -> BatchOutcome {
        if !self.is_same_account(destination) || self == destination {
            let error = Error::invalid(MOVE, "the destination must be the other library of the same account");
            return BatchOutcome::all_failed(ids, &error);
        }
        let mut batch = Batch::new(ids);
        let mut broken_off = Ok(());
        for ids in batch.unique().chunks(MAX_PHOTOS) {
            broken_off = self.move_some(destination, ids, &mut batch).await;
            if broken_off.is_err() {
                break;
            }
        }
        batch.finish(broken_off, MOVE)
    }

    /// Moves up to a hundred photos. Returns an error only if it is not about a single photo.
    async fn move_some<'a>(&self, destination: &Self, ids: &[&'a PhotoId], batch: &mut Batch<'a>) -> Result<()> {
        let mut refused = Vec::new();
        let broken_off = self.move_most(destination, ids, &mut refused, batch).await;
        // Refusals stay valid even if another error then ends the call.
        self.settle_refused(destination, refused, batch).await;
        broken_off
    }

    /// Moves the photos that Apple accepts, and leaves the others in `refused`.
    async fn move_most<'a>(
        &self,
        destination: &Self,
        ids: &[&'a PhotoId],
        refused: &mut Vec<(&'a PhotoId, Error)>,
        batch: &mut Batch<'a>,
    ) -> Result<()> {
        let mut unexplained = 0;
        let mut groups = VecDeque::from([ids.to_vec()]);
        while let Some(mut waiting) = groups.pop_front() {
            let mut attempts = self.zone().client().attempts();
            while !waiting.is_empty() {
                let results = match self.move_once(destination, &waiting).await {
                    Ok(results) => results,
                    Err(error) if error.says_nothing_was_done() => {
                        attempts.pause(error).await?;
                        continue;
                    }
                    Err(error) if !is_about_the_photos(&error) => return Err(error),
                    // One photo that cannot be moved makes Apple refuse all. Often it was moved before, or is gone.
                    Err(error) if waiting.len() > 1 || unexplained < UNEXPLAINED && gives_no_reason(&error) => {
                        let (there, here) = (destination.look_at(&waiting).await?, self.look_at(&waiting).await?);
                        let asked = waiting.len();
                        waiting.retain(|id| {
                            let settled = if matches!(has_photo(&there, id), Ok(true)) {
                                Ok(())
                            } else if is_gone(&there, id) && is_gone(&here, id) {
                                Err(not_found(MOVE))
                            } else {
                                return true;
                            };
                            batch.settle(id, settled);
                            false
                        });
                        if waiting.len() < asked {
                            continue;
                        }
                        if unexplained < UNEXPLAINED && gives_no_reason(&error) {
                            unexplained += 1;
                            if attempts.pause(error.clone()).await.is_ok() {
                                continue;
                            }
                        }
                        if let [id] = waiting[..] {
                            refused.push((id, error));
                        } else {
                            groups.extend(waiting.iter().map(|id| vec![*id]));
                        }
                        break;
                    }
                    Err(error) => waiting.iter().map(|id| (*id, Err(error.clone()))).collect(),
                };
                let mut refused_for_now = Vec::new();
                for (id, result) in results {
                    match result {
                        Ok(()) => batch.settle(id, Ok(())),
                        Err(error) if error.says_nothing_was_done() => refused_for_now.push((id, error)),
                        Err(error) => refused.push((id, error)),
                    }
                }
                waiting = wait_with(refused_for_now, &mut attempts, batch).await;
            }
        }
        Ok(())
    }

    /// Finds out why Apple refused to move photos. It also refuses those that are already moved, not always with a
    /// reason.
    async fn settle_refused<'a>(&self, destination: &Self, refused: Vec<(&'a PhotoId, Error)>, batch: &mut Batch<'a>) {
        if refused.is_empty() {
            return;
        }
        let ids: Vec<_> = refused.iter().map(|(id, _)| *id).collect();
        let (there, here) = (destination.look_at(&ids).await, self.look_at(&ids).await);
        for (id, refusal) in refused {
            let is_there = there.as_ref().map_err(Clone::clone).and_then(|records| has_photo(records, id));
            let is_gone = |records: &Result<Records>| records.as_ref().is_ok_and(|records| is_gone(records, id));
            let result = match is_there {
                Ok(true) => Ok(()),
                // It is unknown whether this photo was moved, so the caller should try again.
                Err(error) if error.is_transient() => Err(error),
                _ if is_gone(&there) && is_gone(&here) => Err(not_found(MOVE)),
                _ => Err(refusal),
            };
            batch.settle(id, result);
        }
    }

    /// Looks up both records of photos, with the fields that tell whether they are in this library.
    async fn look_at(&self, ids: &[&PhotoId]) -> Result<Records> {
        let names = unique_names(ids.iter().flat_map(|id| [id.master_id(), id.asset_id()]));
        self.zone().read_records(MOVE, &names, &STATE_FIELDS).await
    }

    /// Sends one request to move photos. Returns an error only if it is about all of them.
    async fn move_once<'a>(&self, destination: &Self, ids: &[&'a PhotoId]) -> Result<Vec<(&'a PhotoId, Result<()>)>> {
        let names = unique_names(ids.iter().flat_map(|id| [id.master_id(), id.asset_id()]));
        let operations: Vec<_> = names.iter().map(|name| json!({ "originRecordId": name })).collect();
        let body = json!({
            "originZoneId": self.zone().id, "destinationZoneId": destination.zone().id, "operations": operations,
        });
        let client = self.zone().client();
        let value = {
            let _guard = client.changes.lock().await;
            client.call(MOVE, Service::SharedLibrary, "move", Some(&body)).await?
        };
        let refusal = &value["batchError"];
        if !refusal.is_null() {
            return Err(Error::from_refusal(MOVE, refusal));
        }
        let answers = value["operations"].as_array();
        let answers = answers.ok_or_else(|| Error::unexpected(MOVE, "the photos are missing"))?;
        Ok(ids.iter().map(|id| (*id, read_move(answers, id))).collect())
    }
}

/// Waits until photos that Apple refused temporarily can be retried. After the last try, their errors become final.
async fn wait_with<'a>(
    refused: Vec<(&'a PhotoId, Error)>,
    attempts: &mut Attempts,
    batch: &mut Batch<'a>,
) -> Vec<&'a PhotoId> {
    let longest = refused.iter().map(|(_, error)| error).max_by_key(|error| error.retry_after());
    let Some(error) = longest.cloned() else { return Vec::new() };
    if attempts.pause(error).await.is_ok() {
        return refused.into_iter().map(|(id, _)| id).collect();
    }
    for (id, error) in refused {
        batch.settle(id, Err(error));
    }
    Vec::new()
}

/// Why a change failed, and whether it is safe to retry.
#[derive(Debug)]
pub(super) struct Failed {
    pub error: Error,
    pub repeatable: bool,
}

impl Failed {
    /// No change was sent.
    pub(super) fn before_change(error: Error) -> Self {
        Self { repeatable: error.is_transient(), error }
    }

    /// If the answer was lost, the change may have been made.
    pub(super) fn during_change(error: Error) -> Self {
        Self { repeatable: error.says_nothing_was_done(), error }
    }

    /// Waits until the next try. Returns the error if there is none.
    pub(super) async fn pause(self, attempts: &mut Attempts) -> Result<()> {
        if self.repeatable { attempts.pause(self.error).await } else { Err(self.error) }
    }
}

/// Whether asking for each photo on its own can help.
fn is_about_the_photos(error: &Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::Refused | ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::AlreadyExists
    )
}

/// Whether Apple refused without a known code.
fn gives_no_reason(error: &Error) -> bool {
    error.kind() == ErrorKind::Refused
}

/// The fields that tell whether a change is needed, and what a location needs.
const CHANGED_FIELDS: [&str; STATE_FIELDS.len() + 3] = {
    let [favorite, deleted, expunged, sparse] = STATE_FIELDS;
    [favorite, deleted, expunged, sparse, CAPTION, LOCATION, CAPTURED_AT]
};

/// The change for each asset, by its id.
type AssetChanges<'a> = HashMap<&'a str, AssetChange<'a>>;

fn same_for_all<'a>(ids: &'a [PhotoId], change: AssetChange<'a>) -> AssetChanges<'a> {
    ids.iter().map(|id| (id.asset_id(), change)).collect()
}

fn one_for_each<'a, T>(
    values: &'a [(PhotoId, T)],
    change: impl Fn(&'a T) -> AssetChange<'a>,
) -> (Vec<PhotoId>, AssetChanges<'a>) {
    let ids = values.iter().map(|(id, _)| id.clone()).collect();
    (ids, values.iter().map(|(id, value)| (id.asset_id(), change(value))).collect())
}

/// A change to an asset.
#[derive(Clone, Copy, Debug)]
enum AssetChange<'a> {
    Favorite,
    NoFavorite,
    Delete,
    Caption(&'a str),
    Location(Option<Location>),
}

impl AssetChange<'_> {
    fn fields(self, record: &Record) -> Value {
        match self {
            Self::Favorite => json!({ IS_FAVORITE: { "value": 1 } }),
            Self::NoFavorite => json!({ IS_FAVORITE: { "value": 0 } }),
            Self::Delete => json!({ IS_DELETED: { "value": 1 } }),
            // An empty value is how Photos clears a title.
            Self::Caption(caption) => json!({ CAPTION: encrypted(caption) }),
            Self::Location(location) => {
                json!({ LOCATION: location_value(location, read_time(record.field(CAPTURED_AT))) })
            }
        }
    }

    /// Whether the photo needs the change. `None` if it is not here.
    fn is_needed(self, record: &Record) -> Option<bool> {
        let is_deleted = record.flag(IS_DELETED);
        match self {
            _ if !is_here(record) => None,
            Self::Delete => Some(!is_deleted),
            _ if is_deleted => None,
            Self::Favorite => Some(!record.flag(IS_FAVORITE)),
            Self::NoFavorite => Some(record.flag(IS_FAVORITE)),
            // Also removes what cannot be read.
            Self::Caption("") => Some(record.text(CAPTION).is_some()),
            Self::Location(None) => Some(record.text(LOCATION).is_some()),
            Self::Caption(caption) => Some(read_text(record, CAPTION).as_deref() != Some(caption)),
            Self::Location(location) => Some(read_location(record) != location),
        }
    }
}

/// Whether these records contain the asset, and it is not in Recently Deleted.
fn has_asset(records: &Records, id: &PhotoId) -> Result<bool> {
    Ok(records.find(id.asset_id())?.is_some_and(|record| is_here(record) && !record.flag(IS_DELETED)))
}

/// Whether these records show that the photo is not in the library.
fn is_gone(records: &Records, id: &PhotoId) -> bool {
    matches!(has_asset(records, id), Ok(false))
}

/// Whether these records contain the asset and the master.
fn has_photo(records: &Records, id: &PhotoId) -> Result<bool> {
    Ok(has_asset(records, id)? && records.find(id.master_id())?.is_some_and(is_here))
}

/// A photo was moved if Apple confirms it for both records.
fn read_move(answers: &[Value], id: &PhotoId) -> Result<()> {
    let records = || answers.iter().map(|a| if a["movedRecord"].is_object() { &a["movedRecord"] } else { a });
    let refused = |record: &&Value| error_code(record).is_some();
    let named = |name: &str| records().find(|record| record["recordName"] == name);
    match named(id.asset_id()) {
        Some(record) if refused(&record) => Err(Error::from_refusal(MOVE, record)),
        Some(_) => match named(id.master_id()) {
            Some(record) if refused(&record) => Err(Error::from_refusal(MOVE, record)),
            Some(_) => Ok(()),
            None => Err(Error::unexpected(MOVE, "the master of a photo is missing")),
        },
        None => Err(match records().find(refused) {
            Some(record) => Error::from_refusal(MOVE, record),
            None => Error::unexpected(MOVE, "a photo is missing"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_apple_confirms_was_moved() {
        let answers = [
            json!({ "movedRecord": { "recordName": "M", "recordType": "CPLMaster" } }),
            json!({ "movedRecord": { "recordName": "A", "recordType": "CPLAsset", "serverErrorCode": null } }),
            json!({ "movedRecord": { "recordName": "B", "serverErrorCode": "QUOTA_EXCEEDED" } }),
        ];
        let kind = |answers: &[Value], id: &str| read_move(answers, &PhotoId::new(id, "M")).map_err(|e| e.kind());
        assert_eq!(kind(&answers, "A"), Ok(()));
        assert_eq!(kind(&answers, "B"), Err(ErrorKind::StorageFull));
        assert_eq!(kind(&answers, "C"), Err(ErrorKind::StorageFull));
        assert_eq!(kind(&answers[..1], "A"), Err(ErrorKind::UnexpectedAnswer));
        assert_eq!(kind(&answers[1..2], "A"), Err(ErrorKind::UnexpectedAnswer), "without its master");
        assert_eq!(kind(&[], "A"), Err(ErrorKind::UnexpectedAnswer));
        let without_files = [
            json!({ "movedRecord": { "recordName": "M", "serverErrorCode": "ACCESS_DENIED" } }),
            json!({ "movedRecord": { "recordName": "A", "recordType": "CPLAsset" } }),
        ];
        assert_eq!(kind(&without_files, "A"), Err(ErrorKind::PermissionDenied));
    }
}
