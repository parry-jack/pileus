//! A library: its records and a log of their changes.

use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

/// Marks what remains of a photo in the personal library after a move.
pub(crate) const SPARSE: &str = "isSparsePrivateRecord";

/// The files a photo can have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoFile {
    /// The photo or video itself (`resOriginal…` in the master).
    #[default]
    Original,
    /// The attached RAW (`resOriginalAlt…` in the master).
    Raw,
    /// The video of a Live Photo (`resOriginalVidCompl…` in the master).
    LiveVideo,
    /// The edited version of a photo (`resJPEGFull…` in the asset).
    Edited,
    /// The edited version of a video (`resVidFull…` in the asset).
    EditedVideo,
}

impl PhotoFile {
    /// The prefix of its field names.
    pub(crate) fn prefix(self) -> &'static str {
        match self {
            Self::Original => "resOriginal",
            Self::Raw => "resOriginalAlt",
            Self::LiveVideo => "resOriginalVidCompl",
            Self::Edited => "resJPEGFull",
            Self::EditedVideo => "resVidFull",
        }
    }

    /// Whether its fields are in the asset rather than the master.
    pub(crate) fn is_on_the_asset(self) -> bool {
        matches!(self, Self::Edited | Self::EditedVideo)
    }

    /// The file's type identifier at Apple.
    pub(crate) fn type_id(self, name: &str) -> &'static str {
        match self {
            Self::Original => type_of(name),
            Self::Raw => "com.adobe.raw-image",
            Self::Edited => "public.jpeg",
            Self::LiveVideo | Self::EditedVideo => "com.apple.quicktime-movie",
        }
    }
}

/// A file name's extension in lower case.
pub(crate) fn ending(name: &str) -> String {
    name.rsplit_once('.').map(|(_, ending)| ending.to_ascii_lowercase()).unwrap_or_default()
}

fn type_of(name: &str) -> &'static str {
    match ending(name).as_str() {
        "jpg" | "jpeg" => "public.jpeg",
        "heic" => "public.heic",
        "heif" | "hif" => "public.heif",
        "png" => "public.png",
        "webp" => "org.webmproject.webp",
        "mov" => "com.apple.quicktime-movie",
        "mp4" => "public.mpeg-4",
        "arw" => "com.sony.arw-raw-image",
        "cr2" => "com.canon.cr2-raw-image",
        "cr3" => "com.canon.cr3-raw-image",
        "crw" => "com.canon.crw-raw-image",
        "dng" => "com.adobe.raw-image",
        "nef" => "com.nikon.raw-image",
        "nrw" => "com.nikon.nrw-raw-image",
        "orf" => "com.olympus.raw-image",
        "pef" => "com.pentax.raw-image",
        "raf" => "com.fuji.raw-image",
        "rw2" => "com.panasonic.rw2-raw-image",
        _ => "public.data",
    }
}

/// Apple's fingerprint of a file.
///
/// ```
/// assert_eq!(fake_icloud::fingerprint(b"a photo"), "ATwOhIuR4KocWP8VlaBwfkRjd1Fz");
/// ```
pub fn fingerprint(bytes: &[u8]) -> String {
    let hash = Sha1::new_with_prefix(b"com.apple.XattrObjectSalt\0com.apple.DataObjectSalt\0").chain_update(bytes);
    BASE64.encode([&[1], hash.finalize().as_slice()].concat())
}

pub(crate) fn int(value: i64) -> Value {
    json!({ "value": value, "type": "INT64" })
}

pub(crate) fn string(value: &str) -> Value {
    json!({ "value": value, "type": "STRING" })
}

#[derive(Clone, Debug)]
pub(crate) struct Record {
    pub(crate) kind: String,
    /// Changes with every write.
    pub(crate) tag: String,
    pub(crate) modified: i64,
    pub(crate) fields: Map<String, Value>,
}

impl Record {
    pub(crate) fn is_set(&self, field: &str) -> bool {
        self.fields.get(field).and_then(|f| f["value"].as_i64()).unwrap_or(0) != 0
    }

    /// The asset's master.
    pub(crate) fn master(&self) -> Option<&str> {
        self.fields.get("masterRef")?["value"]["recordName"].as_str()
    }

    /// Whether this is a visible photo: not moved away and not in Recently Deleted.
    pub(crate) fn is_a_photo_here(&self) -> bool {
        self.kind == "CPLAsset" && ![SPARSE, "isDeleted", "isExpunged"].iter().any(|field| self.is_set(field))
    }

    /// The record in Apple's format, with all fields or only the requested ones.
    pub(crate) fn to_json(&self, name: &str, zone: &Value, wanted: &Value) -> Value {
        let mut fields = self.fields.clone();
        if let Some(wanted) = wanted.as_array() {
            fields.retain(|field, _| wanted.iter().any(|w| w == field));
        }
        json!({
            "recordName": name, "recordType": self.kind, "recordChangeTag": self.tag, "fields": fields,
            "modified": { "timestamp": self.modified }, "deleted": false, "zoneID": zone,
        })
    }
}

/// Records by name, and a log of changes. A sync token is a position in the log.
#[derive(Clone, Debug, Default)]
pub(crate) struct Library {
    records: BTreeMap<String, Record>,
    log: Vec<String>,
    /// The position of each record's latest change.
    latest: BTreeMap<String, usize>,
}

/// A page of changes and the log position after it. A removed record has no content.
pub(crate) struct Page<'a> {
    pub(crate) changes: Vec<(&'a str, Option<&'a Record>)>,
    pub(crate) next: usize,
}

impl Library {
    pub(crate) fn get(&self, name: &str) -> Option<&Record> {
        self.records.get(name)
    }

    pub(crate) fn records(&self) -> impl Iterator<Item = (&str, &Record)> {
        self.records.iter().map(|(name, record)| (name.as_str(), record))
    }

    /// Finds an existing photo with this file: its asset, its master, and whether it is visible. A photo in Recently
    /// Deleted still has its master.
    pub(crate) fn with_file(&self, print: &str) -> Option<(String, String, bool)> {
        let print_of = |master: &str| self.get(master)?.fields.get("resOriginalFingerprint");
        let of_the_file = self.records().filter_map(|(asset, record)| {
            let master = record.master().filter(|master| print_of(master).is_some_and(|p| p["value"] == print))?;
            Some((asset.to_owned(), master.to_owned(), record.is_a_photo_here()))
        });
        of_the_file.max_by_key(|(_, _, is_here)| *is_here)
    }

    pub(crate) fn put(&mut self, name: &str, record: Record) {
        self.records.insert(name.into(), record);
        self.note(name);
    }

    /// Removes a record permanently.
    pub(crate) fn remove(&mut self, name: &str) -> Option<Record> {
        let record = self.records.remove(name)?;
        self.note(name);
        Some(record)
    }

    fn note(&mut self, name: &str) {
        self.latest.insert(name.into(), self.log.len());
        self.log.push(name.into());
    }

    /// The end of the log.
    pub(crate) fn length(&self) -> usize {
        self.log.len()
    }

    /// The next changes after a position. Each record is listed once, at its latest change, so a record that changes
    /// while a client reads the pages is listed again at the end.
    ///
    /// Removals before `new_since` are omitted: a client that started there never saw those records.
    pub(crate) fn changes(&self, from: usize, new_since: usize, most: usize) -> Page<'_> {
        let mut page = Page { changes: Vec::new(), next: from };
        for (place, name) in self.log.iter().enumerate().skip(from) {
            if page.changes.len() == most.max(1) {
                return page;
            }
            page.next = place + 1;
            let record = self.records.get(name);
            if self.latest.get(name) == Some(&place) && (record.is_some() || place >= new_since) {
                page.changes.push((name, record));
            }
        }
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(tag: &str) -> Record {
        Record { kind: "CPLAsset".into(), tag: tag.into(), modified: 0, fields: Map::new() }
    }

    fn names<'a>(page: &Page<'a>) -> Vec<(&'a str, bool)> {
        page.changes.iter().map(|(name, record)| (*name, record.is_some())).collect()
    }

    #[test]
    fn a_page_has_what_changed_since_then_once() {
        let mut library = Library::default();
        for name in ["a", "b", "c", "a"] {
            library.put(name, record("t"));
        }
        let first = library.changes(0, 4, 2);
        assert_eq!((names(&first), first.next), (vec![("b", true), ("c", true)], 3));
        let second = library.changes(3, 4, 2);
        assert_eq!((names(&second), second.next), (vec![("a", true)], 4));
        assert!(library.changes(4, 4, 2).changes.is_empty());
    }

    #[test]
    fn what_was_taken_away_is_news_only_to_those_who_had_it() {
        let mut library = Library::default();
        library.put("a", record("t"));
        library.put("b", record("t"));
        library.remove("a");
        assert!(library.remove("a").is_none());
        assert_eq!(names(&library.changes(2, 0, 9)), [("a", false)]);
        let all = library.changes(0, 3, 9);
        assert_eq!((names(&all), all.next), (vec![("b", true)], 3));
    }
}
