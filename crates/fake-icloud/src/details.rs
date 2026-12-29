//! Captions and locations of photos.

use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value, json};

use crate::http::{Refusal, demand};
use crate::library::Record;
use crate::state::State;

pub(crate) const CAPTION: &str = "extendedDescEnc";
pub(crate) const LOCATION: &str = "locationEnc";

const NUMBER: u8 = 0x23;
const DATE: u8 = 0x33;
/// The entries of every location.
const ENTRIES: [(&str, u8); 8] = [
    ("alt", NUMBER),
    ("course", NUMBER),
    ("horzAcc", NUMBER),
    ("lat", NUMBER),
    ("lon", NUMBER),
    ("speed", NUMBER),
    ("timestamp", DATE),
    ("vertAcc", NUMBER),
];

fn encrypted(bytes: &[u8]) -> Value {
    json!({ "value": BASE64.encode(bytes), "type": "ENCRYPTED_BYTES" })
}

/// A property list of a photo with a location. Like Apple's, it has equal numbers only once.
fn list_of(latitude: f64, longitude: f64) -> Vec<u8> {
    let mut objects = vec![Vec::new()];
    let mut number_of = |object: Vec<u8>| {
        let known = objects.iter().position(|known| *known == object);
        known.unwrap_or_else(|| {
            objects.push(object);
            objects.len() - 1
        })
    };
    let names = ENTRIES.map(|(name, _)| number_of([&[0x50 + name.len() as u8], name.as_bytes()].concat()));
    let values = ENTRIES.map(|(name, kind)| {
        let value: f64 = match name {
            "lat" => latitude,
            "lon" => longitude,
            "alt" => 12.5,
            "timestamp" => 700_000_000.0,
            _ => 0.0,
        };
        number_of([&[kind][..], &value.to_be_bytes()].concat())
    });
    objects[0] = [0xd8].into_iter().chain(names.into_iter().chain(values).map(|number| number as u8)).collect();

    let mut list = b"bplist00".to_vec();
    let places: Vec<_> = objects.iter().map(|object| (list.len() as u8, list.extend(object)).0).collect();
    let table = list.len() as u8;
    list.extend(&places);
    let mut end = [0; 32];
    (end[6], end[7], end[15], end[31]) = (1, 1, places.len() as u8, table);
    list.extend(end);
    list
}

/// The entries of a location's property list, each with its type. None if it is not like Apple's.
fn entries_of(list: &[u8]) -> Option<BTreeMap<String, (u8, f64)>> {
    let (rest, end) = list.split_last_chunk::<32>()?;
    let [0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, count, 0, 0, 0, 0, 0, 0, 0, top, 0, 0, 0, 0, 0, 0, 0, table] =
        *end
    else {
        return None;
    };
    let places = rest.get(usize::from(table)..)?;
    if !rest.starts_with(b"bplist00") || places.len() != usize::from(count) {
        return None;
    }
    let object = |number: u8| rest.get(usize::from(*places.get(usize::from(number))?)..);
    let [0xd8, numbers @ ..] = object(top)? else { return None };
    let (names, values) = numbers.get(..16)?.split_at(8);
    let entry = |(name, value): (&u8, &u8)| {
        let (size, name) = object(*name)?.split_first()?;
        let name = name.get(..usize::from(size.checked_sub(0x50)?))?;
        let (kind, value) = object(*value)?.split_first()?;
        Some((String::from_utf8(name.to_vec()).ok()?, (*kind, f64::from_be_bytes(*value.first_chunk()?))))
    };
    names.iter().zip(values).map(entry).collect()
}

/// Validates what a client sets, and returns the new field. Null removes it.
pub(crate) fn check(name: &str, field: &str, new: &Value) -> Result<Value, Refusal> {
    demand!(new["type"] == "ENCRYPTED_BYTES", "{field} of {name} is of type {}", new["type"]);
    let Some(value) = new.as_object().and_then(|new| new.get("value")) else {
        return Err(Refusal::Complaint(format!("{field} of {name} has no value")));
    };
    if value.is_null() {
        return Ok(Value::Null);
    }
    let bytes = value.as_str().and_then(|value| BASE64.decode(value).ok());
    let bytes = bytes.ok_or_else(|| Refusal::Complaint(format!("{field} of {name} is not Base64: {value}")))?;
    if field == CAPTION {
        demand!(std::str::from_utf8(&bytes).is_ok(), "the caption of {name} is not UTF-8");
    } else {
        let entries = entries_of(&bytes);
        let entries = entries.ok_or_else(|| Refusal::Complaint(format!("the location of {name} is {value}")))?;
        let expected = ENTRIES.map(|(name, kind)| (name, kind));
        let same = entries.iter().map(|(name, (kind, _))| (name.as_str(), *kind)).eq(expected);
        demand!(same, "the location of {name} has {entries:?}");
        let is_within = entries["lat"].1.abs() <= 90.0 && entries["lon"].1.abs() <= 180.0;
        demand!(is_within, "the location of {name} is not on earth: {entries:?}");
    }
    Ok(encrypted(&bytes))
}

impl Record {
    fn bytes(&self, field: &str) -> Option<Vec<u8>> {
        BASE64.decode(self.fields.get(field)?["value"].as_str()?).ok()
    }

    pub(crate) fn caption(&self) -> Option<String> {
        String::from_utf8(self.bytes(CAPTION)?).ok().filter(|caption| !caption.is_empty())
    }

    /// Latitude and longitude.
    pub(crate) fn location(&self) -> Option<(f64, f64)> {
        let entries = entries_of(&self.bytes(LOCATION)?)?;
        Some((entries.get("lat")?.1, entries.get("lon")?.1))
    }
}

impl State {
    pub(crate) fn set_caption(&mut self, library: &str, name: &str, caption: &str) -> Result<(), String> {
        self.change(library, name, &Map::from_iter([(CAPTION.into(), encrypted(caption.as_bytes()))]))
    }

    pub(crate) fn set_location(
        &mut self,
        library: &str,
        name: &str,
        location: Option<(f64, f64)>,
    ) -> Result<(), String> {
        let list = location.map(|(latitude, longitude)| encrypted(&list_of(latitude, longitude)));
        self.change(library, name, &Map::from_iter([(LOCATION.into(), list.unwrap_or_default())]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_location_is_validated() {
        let list = list_of(1.5, -2.5);
        let complaint = |list: &[u8]| match check("A", LOCATION, &encrypted(list)) {
            Err(Refusal::Complaint(words)) => Some(words),
            _ => None,
        };
        assert_eq!(complaint(&list), None);
        assert!(complaint(&list[..list.len() - 1]).is_some());
        assert!(complaint(&list_of(90.5, 0.0)).unwrap().contains("not on earth"));
        assert!(complaint(&list_of(f64::NAN, 0.0)).unwrap().contains("not on earth"));
        let misnamed = list.iter().map(|byte| if *byte == b'z' { b's' } else { *byte });
        assert!(complaint(&misnamed.collect::<Vec<_>>()).unwrap().contains("horsAcc"));
    }
}
