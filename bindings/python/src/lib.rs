//! The compiled half of the Python package `pileus`: the calls of the Rust library, blocking.
//!
//! Not public. The public API is written in Python, in `python/pileus`.
//!
//! Python code never runs on a runtime thread, or while the runtime is entered, so callbacks can make calls of this
//! library.

mod account;
mod albums;
mod photos;
mod records;
mod run;
mod transfer;

use pyo3::prelude::*;

#[pymodule]
mod _core {
    #[pymodule_export]
    use super::account::{CodeChallenge, ICloud, SecurityKeyChallenge, Session};
    #[pymodule_export]
    use super::albums::{Album, new_album_id};
    #[pymodule_export]
    use super::photos::{Library, UploadJob, raw_type_id};
    #[pymodule_export]
    use super::run::Secret;
    #[pymodule_export]
    use super::transfer::Fingerprinter;
}
