//! The session file of the examples.

use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use pileus::{ICloud, Session};

/// The path in this command line argument, or `session.json`.
pub(crate) fn session_path(argument: usize) -> PathBuf {
    std::env::args_os().nth(argument).map_or_else(|| "session.json".into(), PathBuf::from)
}

/// Continues a stored session.
#[allow(dead_code, reason = "sign_in does not use it")]
pub(crate) fn restore(path: &Path) -> Result<ICloud, Box<dyn Error>> {
    let json =
        fs::read_to_string(path).map_err(|e| format!("{}: {e}. Run the example sign_in first", path.display()))?;
    Ok(ICloud::restore(Session::from_json(&json)?)?)
}

/// Stores the session atomically.
pub(crate) fn store(path: &Path, session: &Session) -> std::io::Result<()> {
    let temporary = path.with_extension("new");
    let mut file = create_private(&temporary)?;
    file.write_all(session.to_json().as_bytes())?;
    file.sync_all()?;
    fs::rename(temporary, path)
}

/// Creates a file that only its owner can read.
fn create_private(path: &Path) -> std::io::Result<File> {
    // A leftover file could have other permissions.
    if path.exists() {
        fs::remove_file(path)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}
