//! Albums. They are in the personal library, and hold photos of both. Each photo in an album is a record named after
//! the photo and the album. The requests are those of icloud.com.

use std::collections::HashSet;
use std::fmt;
use std::hash::{Hash, Hasher};

use jiff::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;
use uuid::fmt::Hyphenated;

use super::Photos;
use super::changing::Failed;
use super::library::{Library, MAX_PHOTOS, not_found, unique_names};
use super::records::{IS_DELETED, IS_EXPUNGED, PhotoId, encrypted, read_text};
use crate::cloudkit::{Operation, Record, Records};
use crate::error::{Error, ErrorKind, Result};

pub(super) const ALBUM: &str = "CPLAlbum";
pub(super) const IN_ALBUM: &str = "CPLContainerRelation";
/// The index of all albums in display order, except those in folders.
const ALBUMS_BY_POSITION: &str = "CPLAlbumByPositionLive";
pub(super) const NAME: &str = "albumNameEnc";
const POSITION: &str = "position";
/// Other devices notice a change by this time.
const CHANGED_AT: &str = "userModificationDate";
const ALBUM_FIELDS: [&str; 3] = [NAME, IS_DELETED, IS_EXPUNGED];

/// The position of the last item of a list, as on icloud.com, and the distance between two albums.
const LAST: i64 = (1 << 53) - 1 - 1024;
const BETWEEN_ALBUMS: i64 = 2;
/// The distance between two photos.
const BETWEEN_PHOTOS: i64 = 1024;
/// Sorted by the date they were taken.
const BY_DATE: i64 = 1;

const CREATE: &str = "create an album";
const FIND: &str = "look up an album";
const ADD: &str = "add photos to an album";
const REMOVE: &str = "remove photos from an album";
const LOOK: &str = "look up photos in an album";
const RENAME: &str = "rename an album";
const DELETE: &str = "delete an album";

/// The id of an album. The caller chooses it, so repeating [`Photos::create_album`] does not create a second one. Store
/// it before that call.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AlbumId(String);

impl AlbumId {
    /// Generates a new id.
    pub fn random() -> Self {
        Self(Uuid::new_v4().to_string().to_uppercase())
    }

    /// Reads an id returned by [`as_str`](Self::as_str).
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The id as text, to store it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An album, from [`Photos::create_album`] or [`Photos::album`].
///
/// An album can hold photos of both libraries. It belongs to the personal library, so others in a Shared Library do not
/// see it. This is a handle, cheap to clone. Two of them are equal if they are the same album of the same account.
#[derive(Clone)]
pub struct Album {
    /// The personal library.
    library: Library,
    id: AlbumId,
    name: Option<String>,
}

impl PartialEq for Album {
    fn eq(&self, other: &Self) -> bool {
        self.library == other.library && self.id == other.id
    }
}

impl Eq for Album {}

impl Hash for Album {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.library.hash(state);
        self.id.hash(state);
    }
}

/// Without the name, which is private.
impl fmt::Debug for Album {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Album").field("id", &self.id).finish_non_exhaustive()
    }
}

impl Photos {
    /// Creates an album, which shows its photos by date. If an album with this id exists, it is returned unchanged.
    ///
    /// The new album is listed first, unless another one is already at position 0, the lowest that Pileus uses. The
    /// order of albums at the same position is undefined.
    ///
    /// ```no_run
    /// # async fn example(photos: pileus::photos::Photos, ids: &[pileus::photos::PhotoId])
    /// #     -> pileus::Result<()> {
    /// use pileus::photos::AlbumId;
    ///
    /// let id = AlbumId::random(); // store it before the call
    /// let album = photos.create_album(&id, "Holiday").await?;
    /// album.add(ids).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidInput`] if the name is empty or the id does not come from [`AlbumId::random`],
    /// [`ErrorKind::AlreadyExists`] if the album with this id was deleted, and [`ErrorKind::ServiceClosed`] if the
    /// account has no iCloud Photos.
    pub async fn create_album(&self, id: &AlbumId, name: &str) -> Result<Album> {
        if name.is_empty() {
            return Err(Error::invalid(CREATE, "an album needs a name"));
        }
        // Other ids might confuse Apple's own apps.
        if id.0.len() != Hyphenated::LENGTH || Uuid::try_parse(&id.0).is_err() {
            return Err(Error::invalid(CREATE, "the id of a new album must come from AlbumId::random"));
        }
        let library = self.personal_library().await?;
        let mut attempts = library.zone().client().attempts();
        loop {
            match create(&library, id, name).await {
                Ok(album) => return Ok(album),
                Err(failed) => failed.pause(&mut attempts).await?,
            }
        }
    }

    /// Looks up an album. Returns `None` if there is none with this id, or if it was deleted.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::ServiceClosed`] if this account has no iCloud Photos.
    pub async fn album(&self, id: &AlbumId) -> Result<Option<Album>> {
        let library = self.personal_library().await?;
        let records = library.zone().read_records(FIND, &[id.as_str()], &ALBUM_FIELDS).await?;
        let name = records.find(id.as_str())?.filter(|record| is_there(record)).map(|record| read_text(record, NAME));
        Ok(name.map(|name| Album { library, id: id.clone(), name }))
    }
}

impl Album {
    /// The id of the album.
    pub fn id(&self) -> &AlbumId {
        &self.id
    }

    /// The name when this handle was created. `None` if it could not be read.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Adds photos of either library. Photos that are already in the album keep their place. This does not check
    /// whether the photos exist.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::NotFound`] if the album is gone. Photos are sent in groups of 100. After an error, the groups
    /// before it are in the album; repeat the call to add the rest.
    pub async fn add(&self, photos: &[PhotoId]) -> Result<()> {
        self.change_photos(ADD, photos).await
    }

    /// Removes photos from the album. They stay in their library.
    ///
    /// # Errors
    ///
    /// The same as [`add`](Self::add).
    pub async fn remove(&self, photos: &[PhotoId]) -> Result<()> {
        self.change_photos(REMOVE, photos).await
    }

    /// Returns those of the photos that are in the album.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::NotFound`] if the album is gone.
    pub async fn contained(&self, photos: &[PhotoId]) -> Result<HashSet<PhotoId>> {
        let mut contained = HashSet::new();
        let album = self.id.as_str();
        // Also without photos, so that a missing album is always an error.
        let groups = photos.chunks(MAX_PHOTOS).chain(photos.is_empty().then_some(photos));
        for photos in groups {
            let relations: Vec<_> = photos.iter().map(|photo| self.relation(photo.asset_id())).collect();
            let names = unique_names(relations.iter().map(String::as_str).chain([album]));
            let records = self.library.zone().read_records(LOOK, &names, &[IS_DELETED, IS_EXPUNGED]).await?;
            records.find(album)?.filter(|record| is_there(record)).ok_or_else(|| not_found(LOOK))?;
            for (photo, relation) in photos.iter().zip(&relations) {
                if records.find(relation)?.is_some_and(is_there) {
                    contained.insert(photo.clone());
                }
            }
        }
        Ok(contained)
    }

    /// Renames the album. [`name`](Self::name) of this handle stays the same.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidInput`] if the name is empty, and [`ErrorKind::NotFound`] if the album is gone.
    pub async fn rename(&self, name: &str) -> Result<()> {
        if name.is_empty() {
            return Err(Error::invalid(RENAME, "an album needs a name"));
        }
        let mut attempts = self.library.zone().client().attempts();
        while let Err(failed) = self.rename_once(name).await {
            failed.pause(&mut attempts).await?;
        }
        Ok(())
    }

    /// Deletes the album. Its photos stay in their libraries. Does nothing if the album is already gone.
    pub async fn delete(&self) -> Result<()> {
        let mut attempts = self.library.zone().client().attempts();
        while let Err(failed) = self.delete_once().await {
            failed.pause(&mut attempts).await?;
        }
        Ok(())
    }

    /// `operation` is [`ADD`] or [`REMOVE`].
    async fn change_photos(&self, operation: &'static str, photos: &[PhotoId]) -> Result<()> {
        // In the given order, after the photos of earlier calls.
        let first = Timestamp::now().as_second();
        let names = unique_names(photos.iter().map(PhotoId::asset_id));
        for (first, names) in (first..).step_by(MAX_PHOTOS).zip(names.chunks(MAX_PHOTOS)) {
            let mut attempts = self.library.zone().client().attempts();
            while let Err(failed) = self.change_some(operation, first, names).await {
                failed.pause(&mut attempts).await?;
            }
        }
        Ok(())
    }

    /// Changes up to a hundred photos, all or none.
    async fn change_some(&self, operation: &'static str, first: i64, assets: &[&str]) -> Result<(), Failed> {
        let zone = self.library.zone();
        let _guard = zone.client().changes.lock().await;
        let relations: Vec<_> = assets.iter().map(|asset| self.relation(asset)).collect();
        let names: Vec<_> = relations.iter().map(String::as_str).chain([self.id.as_str()]).collect();
        let look = async {
            let records = zone.lookup(operation, &names, &[IS_DELETED, IS_EXPUNGED]).await?;
            let steps = match operation {
                ADD => self.adding(first, assets, &records)?,
                _ => Self::removing(&relations, &records)?,
            };
            let album = records.find(self.id.as_str())?.filter(|record| is_there(record));
            Ok((steps, album.cloned().ok_or_else(|| not_found(operation))?))
        };
        let (mut steps, album) = look.await.map_err(Failed::before_change)?;
        if steps.is_empty() {
            return Ok(());
        }
        // Part of the same request, so that it cannot get lost on its own.
        steps.push(Operation::update(&album, ALBUM, &json!({ CHANGED_AT: now() })));
        let names: Vec<_> = steps.iter().map(|step| step.record_name().to_owned()).collect();
        let records = zone.modify(operation, steps, true).await.map_err(Failed::during_change)?;
        records.all_or_none(&names).map_err(Failed::during_change)
    }

    /// The operations to add photos that are not in the album.
    fn adding(&self, first: i64, assets: &[&str], records: &Records) -> Result<Vec<Operation>> {
        let mut steps = Vec::new();
        for (place, asset) in (first..).zip(assets) {
            let relation = self.relation(asset);
            let position = place.saturating_mul(BETWEEN_PHOTOS).min(LAST);
            let mut fields =
                json!({ "itemId": text(asset), "containerId": text(self.id.as_str()), POSITION: number(position) });
            steps.push(match records.find(&relation)? {
                Some(record) if is_there(record) => continue,
                // It was in the album before. The record still exists, marked as deleted.
                Some(record) => {
                    fields[IS_DELETED] = number(0);
                    fields[IS_EXPUNGED] = number(0);
                    Operation::update(record, IN_ALBUM, &fields)
                }
                None => Operation::create(IN_ALBUM, &relation, &fields),
            });
        }
        Ok(steps)
    }

    /// The operations to remove photos that are in the album.
    fn removing(relations: &[String], records: &Records) -> Result<Vec<Operation>> {
        let mut steps = Vec::new();
        for relation in relations {
            if records.find(relation)?.is_some_and(is_there) {
                steps.push(Operation::delete(relation));
            }
        }
        Ok(steps)
    }

    /// The name of the record that puts a photo into this album.
    fn relation(&self, asset: &str) -> String {
        format!("{asset}-IN-{}", self.id.0)
    }

    async fn rename_once(&self, name: &str) -> Result<(), Failed> {
        let (zone, id) = (self.library.zone(), self.id.as_str());
        let _guard = zone.client().changes.lock().await;
        let records = zone.lookup(RENAME, &[id], &ALBUM_FIELDS).await.map_err(Failed::before_change)?;
        let album = records.find(id).map_err(Failed::before_change)?.filter(|record| is_there(record));
        let album = album.ok_or_else(|| Failed::before_change(not_found(RENAME)))?;
        if read_text(album, NAME).as_deref() == Some(name) {
            return Ok(());
        }
        let update = Operation::update(album, ALBUM, &json!({ NAME: encrypted(name), CHANGED_AT: now() }));
        let records = zone.modify(RENAME, vec![update], true).await.map_err(Failed::during_change)?;
        records.get(id).map(drop).map_err(Failed::during_change)
    }

    async fn delete_once(&self) -> Result<(), Failed> {
        let (zone, id) = (self.library.zone(), self.id.as_str());
        let _guard = zone.client().changes.lock().await;
        let records = zone.lookup(DELETE, &[id], &ALBUM_FIELDS).await.map_err(Failed::before_change)?;
        let album = records.find(id).map_err(Failed::before_change)?.filter(|record| is_there(record));
        let Some(album) = album else { return Ok(()) };
        let update = vec![Operation::update(album, ALBUM, &json!({ IS_DELETED: number(1) }))];
        let records = zone.modify(DELETE, update, true).await.map_err(Failed::during_change)?;
        match records.get(id) {
            // Something else changed it first.
            Err(error) if error.kind() != ErrorKind::NotFound => Err(Failed::during_change(error)),
            _ => Ok(()),
        }
    }
}

/// Creates an album, unless it exists.
async fn create(library: &Library, id: &AlbumId, name: &str) -> Result<Album, Failed> {
    let zone = library.zone();
    let _guard = zone.client().changes.lock().await;
    let records = zone.lookup(CREATE, &[id.as_str()], &ALBUM_FIELDS).await.map_err(Failed::before_change)?;
    let album = |name| Album { library: library.clone(), id: id.clone(), name };
    match records.find(id.as_str()).map_err(Failed::before_change)? {
        Some(present) if is_there(present) => return Ok(album(read_text(present, NAME))),
        Some(_) => {
            let error = Error::new(ErrorKind::AlreadyExists, CREATE).with_detail("the album with this id was deleted");
            return Err(Failed::before_change(error));
        }
        None => {}
    }
    let first = zone.query(CREATE, ALBUMS_BY_POSITION, 200, &[POSITION]).await.map_err(Failed::before_change)?;
    // The root folders are always at position 0.
    let first = first.iter().filter(|record| !is_root_folder(record));
    let first = first.filter_map(|record| record.field(POSITION).as_i64()).min();
    let position = first.map_or(LAST, |first| first.saturating_sub(BETWEEN_ALBUMS).max(0));
    let fields = json!({
        NAME: encrypted(name),
        "albumType": number(0), IS_DELETED: number(0), IS_EXPUNGED: number(0), POSITION: number(position),
        "sortAscending": number(1), "sortType": number(BY_DATE),
    });
    let create = vec![Operation::create(ALBUM, id.as_str(), &fields)];
    let records = zone.modify(CREATE, create, true).await.map_err(Failed::during_change)?;
    records.get(id.as_str()).map_err(Failed::during_change)?;
    Ok(album(Some(name.to_owned())))
}

/// Whether this is one of the folders that contain all others. They have names instead of ids, such as
/// `----Root-Folder----`.
pub(super) fn is_root_folder(record: &Record) -> bool {
    record.name().starts_with("----")
}

pub(super) fn is_there(record: &Record) -> bool {
    !record.flag(IS_DELETED) && !record.flag(IS_EXPUNGED)
}

fn now() -> Value {
    json!({ "value": Timestamp::now().as_millisecond(), "type": "TIMESTAMP" })
}

fn number(value: i64) -> Value {
    json!({ "value": value, "type": "INT64" })
}

fn text(value: &str) -> Value {
    json!({ "value": value, "type": "STRING" })
}
