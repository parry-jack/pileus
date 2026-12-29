//! Captions and locations.
//!
//! Apple stores a location as a binary property list. The names of the fields come from icloudpd (see
//! `THIRD_PARTY.md`), and the format of the list from Apple's [CFBinaryPList.c].
//!
//! [CFBinaryPList.c]: https://github.com/apple-oss-distributions/CF/blob/main/CFBinaryPList.c

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use jiff::Timestamp;
use serde_json::{Value, json};

use super::records::encrypted;
use crate::cloudkit::Record;
use crate::error::{Error, Result};

/// The caption. `captionEnc` is the title, which only Photos on a Mac shows.
pub(super) const CAPTION: &str = "extendedDescEnc";
pub(super) const LOCATION: &str = "locationEnc";

/// Where a photo was taken.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Location {
    latitude: f64,
    longitude: f64,
}

/// Neither number can be NaN.
impl Eq for Location {}

impl Location {
    /// Creates a location from degrees. North and east are positive.
    ///
    /// ```
    /// use pileus::photos::Location;
    ///
    /// let location = Location::new(-33.8568, 151.2153)?;
    /// assert_eq!((location.latitude(), location.longitude()), (-33.8568, 151.2153));
    /// assert!(Location::new(91.0, 0.0).is_err());
    /// # Ok::<_, pileus::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if the latitude is not between -90 and 90, or the
    /// longitude not between -180 and 180.
    pub fn new(latitude: f64, longitude: f64) -> Result<Self> {
        Self::checked(latitude, longitude)
            .ok_or_else(|| Error::invalid("create a location", "the latitude or longitude is out of range"))
    }

    fn checked(latitude: f64, longitude: f64) -> Option<Self> {
        let is_valid = (-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude);
        is_valid.then_some(Self { latitude, longitude })
    }

    /// In degrees, from -90 to 90. North is positive.
    pub fn latitude(&self) -> f64 {
        self.latitude
    }

    /// In degrees, from -180 to 180. East is positive.
    pub fn longitude(&self) -> f64 {
        self.longitude
    }
}

/// Reads a location. `None` if there is none, or it is damaged.
pub(super) fn read_location(record: &Record) -> Option<Location> {
    let plist = BASE64.decode(record.text(LOCATION)?).ok()?;
    let numbers = read_numbers(&plist)?;
    let number = |wanted: &[u8]| numbers.iter().find(|(name, _)| *name == wanted).map(|(_, number)| *number);
    Location::checked(number(b"lat")?, number(b"lon")?)
}

/// The value that sets a location, or removes it. `captured_at` is when the photo was taken.
pub(super) fn location_value(location: Option<Location>, captured_at: Option<Timestamp>) -> Value {
    let remove = || json!({ "value": null, "type": "ENCRYPTED_BYTES" });
    location.map_or_else(remove, |location| encrypted(write_location(location, captured_at)))
}

const MAGIC: &[u8] = b"bplist00";
// Types of objects in a property list. The lower half of the byte is the size.
const DATE: u8 = 0x33;
const REAL: u8 = 0x23;
const TEXT: u8 = 0x50;
const DICTIONARY: u8 = 0xd0;
/// The size of longer objects follows after the type. A location has none.
const MAX_SIZE: u8 = 14;
/// Dates count from 2001-01-01, in seconds.
const EPOCH: i64 = 978_307_200;

/// Writes the eight entries that every location of Apple has.
fn write_location(location: Location, captured_at: Option<Timestamp>) -> Vec<u8> {
    let taken = captured_at.unwrap_or_else(Timestamp::now).as_millisecond() - EPOCH * 1000;
    let entries = [
        ("alt", REAL, 0.0),
        ("course", REAL, 0.0),
        ("horzAcc", REAL, 0.0),
        ("lat", REAL, location.latitude),
        ("lon", REAL, location.longitude),
        ("speed", REAL, 0.0),
        ("timestamp", DATE, taken as f64 / 1000.0),
        ("vertAcc", REAL, 0.0),
    ];
    let count = entries.len() as u8;
    // The dictionary is object 0. It lists the numbers of its keys, then those of its values.
    let mut objects = vec![[DICTIONARY | count].into_iter().chain(1..=2 * count).collect::<Vec<_>>()];
    objects.extend(entries.map(|(name, _, _)| [&[TEXT | name.len() as u8], name.as_bytes()].concat()));
    objects.extend(entries.map(|(_, kind, value)| [&[kind][..], &value.to_be_bytes()].concat()));

    let mut plist = MAGIC.to_vec();
    let mut offsets = Vec::new();
    for object in &objects {
        offsets.push(plist.len() as u8);
        plist.extend(object);
    }
    let table = plist.len() as u64;
    plist.extend(offsets);
    // Six unused bytes, then the sizes of an offset and of an object number.
    plist.extend([0, 0, 0, 0, 0, 0, 1, 1]);
    for number in [objects.len() as u64, 0, table] {
        plist.extend(number.to_be_bytes());
    }
    plist
}

/// Reads the numbers of a dictionary without nested values. `None` if the list is damaged.
///
/// In a Shared Library other people can write it, so every position in it is checked.
fn read_numbers(plist: &[u8]) -> Option<Vec<(&[u8], f64)>> {
    if !plist.starts_with(MAGIC) {
        return None;
    }
    let trailer = plist.last_chunk::<32>()?;
    let (offset_size, number_size) = (usize::from(trailer[6]), usize::from(trailer[7]));
    // An entry of a table of big-endian numbers.
    let entry = |table: usize, index: usize, size: usize| {
        let start = table.checked_add(index.checked_mul(size)?)?;
        let bytes = plist.get(start..start.checked_add(size)?)?;
        usize::try_from(bytes.iter().fold(0, |number: u64, byte| number << 8 | u64::from(*byte))).ok()
    };
    let end = plist.len();
    let (top, table) = (entry(end - 16, 0, 8)?, entry(end - 8, 0, 8)?);
    // The type of an object, and where its content starts.
    let object = |number: usize| {
        let start = entry(table, number, offset_size)?;
        Some((*plist.get(start)?, start + 1))
    };

    let (kind, keys) = object(top)?;
    let count = kind.checked_sub(DICTIONARY).filter(|count| *count <= MAX_SIZE)?;
    let count = usize::from(count);
    let mut numbers = Vec::new();
    for index in 0..count {
        let (kind, start) = object(entry(keys, index, number_size)?)?;
        let length = kind.checked_sub(TEXT).filter(|length| *length <= MAX_SIZE)?;
        let name = plist.get(start..start + usize::from(length))?;
        let (kind, start) = object(entry(keys, count + index, number_size)?)?;
        if kind == REAL {
            numbers.push((name, f64::from_be_bytes(*plist.get(start..)?.first_chunk()?)));
        }
    }
    Some(numbers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(plist: &[u8]) -> Option<Location> {
        read_location(&Record::from_json(json!({ "fields": { LOCATION: encrypted(plist) } })))
    }

    fn location() -> Location {
        Location::new(-33.8568, 151.2153).unwrap()
    }

    #[test]
    fn a_location_is_within_its_limits() {
        for (latitude, longitude) in [(90.0, 180.0), (-90.0, -180.0), (0.0, 0.0)] {
            assert!(Location::new(latitude, longitude).is_ok());
        }
        for (latitude, longitude) in [(90.1, 0.0), (0.0, -180.1), (f64::NAN, 0.0), (0.0, f64::INFINITY)] {
            let error = Location::new(latitude, longitude).unwrap_err();
            assert_eq!(error.kind(), crate::ErrorKind::InvalidInput);
        }
    }

    /// Made with Python's `plistlib`. As in Apple's lists, equal numbers are one object.
    #[test]
    fn a_location_of_someone_else() {
        let plist = "62706c6973743030d80102030405060708090a0a0b0c0a0d0a53616c7456636f7572736557686f727a416363536c6174536c6f\
                     6e5573706565645974696d657374616d70577665727441636323402900000000000023000000000000000023c040edab9f55\
                     9b3d234062e6e3bcd35a863341c7e46e4000000008191d242c30343a444c555e677000000000000001010000000000000\
                     00e00000000000000000000000000000079";
        let bytes = (0..plist.len()).step_by(2).map(|at| u8::from_str_radix(&plist[at..at + 2], 16).unwrap());
        assert_eq!(read(&bytes.collect::<Vec<_>>()), Some(location()));
    }

    #[test]
    fn what_is_written_can_be_read() {
        let plist = write_location(location(), Some("2026-05-28T20:26:40.5Z".parse().unwrap()));
        assert_eq!(read(&plist), Some(location()));
        let date = plist.iter().position(|byte| *byte == DATE).unwrap() + 1;
        assert_eq!(f64::from_be_bytes(plist[date..date + 8].try_into().unwrap()), 801_692_800.5);
        assert_eq!(read(&write_location(location(), None)), Some(location()));
    }

    /// Bytes that are cut off or changed must not cause a panic.
    #[test]
    fn a_damaged_location_is_none() {
        let plist = write_location(location(), None);
        for end in 0..plist.len() {
            assert_eq!(read(&plist[..end]), None, "cut off after {end} bytes");
        }
        for place in 0..plist.len() {
            for byte in [0, 1, 0x23, 0x5f, 0x7f, 0xdf, 0xff] {
                let mut plist = plist.clone();
                plist[place] = byte;
                read(&plist);
            }
        }
        assert_eq!(read(b"<?xml version=\"1.0\"?><plist/>"), None);
        assert_eq!(read(b""), None);
    }

    #[test]
    fn a_location_out_of_range_is_none() {
        for (latitude, longitude) in [(91.0, 0.0), (0.0, 181.0), (f64::NAN, 0.0)] {
            assert_eq!(read(&write_location(Location { latitude, longitude }, None)), None);
        }
    }
}
