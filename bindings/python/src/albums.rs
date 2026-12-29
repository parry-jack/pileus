//! An album.

use std::sync::Arc;

use pileus::photos::{self, AlbumId};
use pyo3::prelude::*;

use crate::account::Account;
use crate::photos::{Id, photo_ids};
use crate::run::{Owned, call, hash_of};

#[pyclass(frozen, module = "pileus._core")]
pub(crate) struct Album {
    account: Arc<Account>,
    generation: u64,
    album: Owned<photos::Album>,
}

impl Album {
    fn get(&self, py: Python<'_>) -> PyResult<&photos::Album> {
        self.account.check_generation(py, self.generation)?;
        self.album.get()
    }
}

pub(crate) fn create(py: Python<'_>, account: &Arc<Account>, name: &str, id: String) -> PyResult<Album> {
    let (icloud, generation) = account.signed_in(py)?;
    let album = call(py, account, icloud.photos().create_album(&AlbumId::new(id), name))?;
    Ok(Album { account: account.clone(), generation, album: Owned::new(album) })
}

pub(crate) fn find(py: Python<'_>, account: &Arc<Account>, id: String) -> PyResult<Option<Album>> {
    let (icloud, generation) = account.signed_in(py)?;
    let album = call(py, account, icloud.photos().album(&AlbumId::new(id)))?;
    Ok(album.map(|album| Album { account: account.clone(), generation, album: Owned::new(album) }))
}

#[pymethods]
impl Album {
    #[getter]
    fn id(&self) -> PyResult<&str> {
        Ok(self.album.get()?.id().as_str())
    }

    #[getter]
    fn name(&self) -> PyResult<Option<&str>> {
        Ok(self.album.get()?.name())
    }

    fn __eq__(&self, other: &Self) -> PyResult<bool> {
        Ok(self.album.get()? == other.album.get()?)
    }

    fn __hash__(&self) -> PyResult<u64> {
        Ok(hash_of(self.album.get()?))
    }

    fn add(&self, py: Python<'_>, ids: Vec<Id>) -> PyResult<()> {
        call(py, &self.account, self.get(py)?.add(&photo_ids(ids)))
    }

    fn remove(&self, py: Python<'_>, ids: Vec<Id>) -> PyResult<()> {
        call(py, &self.account, self.get(py)?.remove(&photo_ids(ids)))
    }

    /// The positions in `ids` of the photos that are in the album.
    fn contained(&self, py: Python<'_>, ids: Vec<Id>) -> PyResult<Vec<usize>> {
        let ids = photo_ids(ids);
        let contained = call(py, &self.account, self.get(py)?.contained(&ids))?;
        Ok(ids.iter().enumerate().filter(|(_, id)| contained.contains(id)).map(|(place, _)| place).collect())
    }

    fn rename(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        call(py, &self.account, self.get(py)?.rename(name))
    }

    fn delete(&self, py: Python<'_>) -> PyResult<()> {
        call(py, &self.account, self.get(py)?.delete())
    }
}

#[pyfunction]
pub(crate) fn new_album_id() -> String {
    AlbumId::random().as_str().to_owned()
}
