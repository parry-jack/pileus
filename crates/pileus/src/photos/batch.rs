//! The results of calls with several photos.

use std::collections::{HashMap, HashSet};

use super::records::PhotoId;
use crate::error::{Error, Result};

/// The result for each photo of a call, in the order of the arguments.
///
/// ```no_run
/// # async fn example(
/// #     library: &pileus::photos::Library, ids: &[pileus::photos::PhotoId]
/// # ) -> pileus::Result<()> {
/// let outcome = library.set_favorite(ids, true).await;
/// for (id, error) in outcome.failed() {
///     eprintln!("{}: {error}", id.asset_id());
/// }
/// // Or, to stop at the first error:
/// outcome.into_result()?;
/// # Ok(())
/// # }
/// ```
#[must_use = "some photos may have failed"]
#[derive(Clone, Debug)]
pub struct BatchOutcome {
    results: Vec<(PhotoId, Result<()>)>,
}

impl BatchOutcome {
    /// All results, in the order of the arguments.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&PhotoId, &Result<()>)> {
        self.results.iter().map(|(id, result)| (id, result))
    }

    /// The photos that are done, by this call or an earlier one.
    pub fn succeeded(&self) -> impl Iterator<Item = &PhotoId> {
        self.iter().filter(|(_, result)| result.is_ok()).map(|(id, _)| id)
    }

    /// The photos that failed, each with its error.
    pub fn failed(&self) -> impl Iterator<Item = (&PhotoId, &Error)> {
        self.iter().filter_map(|(id, result)| Some((id, result.as_ref().err()?)))
    }

    /// Returns the first error, if there is one.
    ///
    /// # Errors
    ///
    /// The error of the first photo that failed.
    pub fn into_result(self) -> Result<()> {
        self.results.into_iter().try_for_each(|(_, result)| result)
    }

    /// The same error for all photos.
    pub(super) fn all_failed(ids: &[PhotoId], error: &Error) -> Self {
        Self { results: ids.iter().map(|id| (id.clone(), Err(error.clone()))).collect() }
    }
}

impl IntoIterator for BatchOutcome {
    type Item = (PhotoId, Result<()>);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.results.into_iter()
    }
}

/// Collects the results of a running call.
pub(super) struct Batch<'a> {
    ids: &'a [PhotoId],
    results: HashMap<&'a PhotoId, Result<()>>,
}

impl<'a> Batch<'a> {
    pub(super) fn new(ids: &'a [PhotoId]) -> Self {
        Self { ids, results: HashMap::new() }
    }

    /// Each photo once, even if it was passed several times.
    pub(super) fn unique(&self) -> Vec<&'a PhotoId> {
        let mut seen = HashSet::new();
        self.ids.iter().filter(|id| seen.insert(*id)).collect()
    }

    /// Records the final result of a photo.
    pub(super) fn settle(&mut self, id: &'a PhotoId, result: Result<()>) {
        self.results.insert(id, result);
    }

    /// Finishes the call. An error that ended it applies to all photos without a result.
    pub(super) fn finish(self, broken_off: Result<()>, operation: &'static str) -> BatchOutcome {
        let missing = broken_off.err().unwrap_or_else(|| Error::unexpected(operation, "a photo is missing"));
        let result = |id: &PhotoId| self.results.get(id).cloned().unwrap_or_else(|| Err(missing.clone()));
        BatchOutcome { results: self.ids.iter().map(|id| (id.clone(), result(id))).collect() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    fn ids(names: &[&str]) -> Vec<PhotoId> {
        names.iter().map(|name| PhotoId::new(*name, "m")).collect()
    }

    #[test]
    fn results_come_in_the_order_asked_for() {
        let ids = ids(&["b", "a", "b", "c", "d"]);
        let mut batch = Batch::new(&ids);
        let unique = batch.unique();
        assert_eq!(unique.iter().map(|id| id.asset_id()).collect::<Vec<_>>(), ["b", "a", "c", "d"]);
        batch.settle(unique[0], Ok(()));
        batch.settle(unique[1], Err(Error::new(ErrorKind::NotFound, "test")));
        let outcome = batch.finish(Err(Error::new(ErrorKind::Network, "test")), "test");

        let kinds: Vec<_> = outcome.iter().map(|(_, result)| result.as_ref().err().map(Error::kind)).collect();
        let network = Some(ErrorKind::Network);
        assert_eq!(kinds, [None, Some(ErrorKind::NotFound), None, network, network]);
        assert_eq!(outcome.succeeded().count(), 2);
        assert_eq!(outcome.failed().map(|(id, _)| id.asset_id()).collect::<Vec<_>>(), ["a", "c", "d"]);
        assert_eq!((outcome.iter().len(), outcome.clone().into_iter().len()), (5, 5));
        assert_eq!(outcome.into_result().unwrap_err().kind(), ErrorKind::NotFound);
    }

    #[test]
    fn nothing_asked_for_is_no_error() {
        assert!(Batch::new(&[]).finish(Ok(()), "test").into_result().is_ok());
    }
}
