//! Apple's fingerprints of files.

use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use sha1::{Digest, Sha1};
use tokio::fs::File;
use tokio::io::AsyncReadExt;

use crate::error::{Error, Result};

/// Apple hashes this before the content of a file.
const SALT: &[u8] = b"com.apple.XattrObjectSalt\0com.apple.DataObjectSalt\0";
/// How much of a file is read at a time.
const PIECE_SIZE: usize = 256 * 1024;
/// The first byte of a fingerprint of this kind.
const VERSION: u8 = 1;

/// Apple's fingerprint of a file: the SHA-1 of a fixed prefix and the content. If two files have the same one, they are
/// identical.
///
/// ```
/// use pileus::photos::Fingerprint;
///
/// let fingerprint = Fingerprint::of(b"a photo");
/// assert_eq!(fingerprint.to_string(), "ATwOhIuR4KocWP8VlaBwfkRjd1Fz");
/// assert_eq!("ATwOhIuR4KocWP8VlaBwfkRjd1Fz".parse::<Fingerprint>()?, fingerprint);
/// # Ok::<(), pileus::Error>(())
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Fingerprint([u8; 20]);

impl Fingerprint {
    /// The fingerprint of bytes in memory.
    pub fn of(bytes: &[u8]) -> Self {
        let mut fingerprinter = Fingerprinter::new();
        fingerprinter.update(bytes);
        fingerprinter.finish()
    }

    /// The fingerprint of a local file.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Io`](crate::ErrorKind::Io) if it cannot be read.
    pub async fn of_path(path: impl AsRef<Path>) -> Result<Self> {
        Self::of_file(path.as_ref()).await.map_err(|error| Error::io("read a file", error))
    }

    async fn of_file(path: &Path) -> io::Result<Self> {
        let mut file = File::open(path).await?;
        let (mut fingerprinter, mut piece) = (Fingerprinter::new(), vec![0; PIECE_SIZE]);
        loop {
            match file.read(&mut piece).await? {
                0 => return Ok(fingerprinter.finish()),
                length => fingerprinter.update(&piece[..length]),
            }
        }
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        let bytes = BASE64.decode(text).ok()?;
        let (version, hash) = bytes.split_first()?;
        (*version == VERSION).then_some(Self(hash.try_into().ok()?))
    }
}

/// In Base64, as Apple writes it.
impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut bytes = [VERSION; 21];
        bytes[1..].copy_from_slice(&self.0);
        f.write_str(&BASE64.encode(bytes))
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({self})")
    }
}

impl FromStr for Fingerprint {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        Self::parse(text).ok_or_else(|| Error::invalid("read a fingerprint", "it is not a fingerprint"))
    }
}

/// Calculates the [`Fingerprint`] of a file from its pieces.
///
/// ```
/// use pileus::photos::{Fingerprint, Fingerprinter};
///
/// let mut fingerprinter = Fingerprinter::new();
/// fingerprinter.update(b"a ");
/// fingerprinter.update(b"photo");
/// assert_eq!(fingerprinter.finish(), Fingerprint::of(b"a photo"));
/// ```
#[derive(Clone)]
pub struct Fingerprinter(Sha1);

impl Fingerprinter {
    /// Starts with an empty file.
    pub fn new() -> Self {
        Self(Sha1::new_with_prefix(SALT))
    }

    /// Adds the next bytes.
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// The fingerprint of all bytes so far.
    pub fn finish(self) -> Fingerprint {
        Fingerprint(self.0.finalize().into())
    }
}

impl Default for Fingerprinter {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Fingerprinter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fingerprinter").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_apple_writes_it() {
        // The method was verified with a real photo.
        assert_eq!(Fingerprint::of(b"a photo").to_string(), "ATwOhIuR4KocWP8VlaBwfkRjd1Fz");
        assert_eq!(format!("{:?}", Fingerprint::of(b"a photo")), "Fingerprint(ATwOhIuR4KocWP8VlaBwfkRjd1Fz)");
    }

    #[test]
    fn only_the_known_kind_is_read() {
        let (version_2, too_long) = (BASE64.encode([2; 21]), BASE64.encode([1; 22]));
        for text in ["", "a photo", "ATwOhIuR4KocWP8VlaBwfkRjd1F", "ATwO", &version_2, &too_long] {
            let error = text.parse::<Fingerprint>().unwrap_err();
            assert_eq!(error.kind(), crate::ErrorKind::InvalidInput, "{text}");
        }
    }
}
