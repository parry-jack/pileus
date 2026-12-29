//! Downloads.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures_core::Stream;
use futures_util::StreamExt;
use tempfile::{NamedTempFile, TempPath};
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::time::Sleep;

use super::fingerprint::Fingerprinter;
use super::records::FileInfo;
use crate::error::{Error, ErrorKind, Result};
use crate::transport::cause;

const SAVE: &str = "save a file";

/// A file that is being downloaded.
///
/// This is a [`Stream`] of the content. Its size and fingerprint are checked at the end: if they are wrong, the last
/// item is an error, so don't use the content before the stream has ended. [`bytes`](Self::bytes), [`save`](Self::save)
/// and [`save_new`](Self::save_new) handle this.
///
/// There is no time limit for the whole file. If no data arrives for as long as [`ICloudBuilder::timeout`], it fails
/// with [`ErrorKind::Timeout`]. Time in which the stream is not polled does not count.
///
/// ```no_run
/// # async fn example(
/// #     library: &pileus::photos::Library, id: &pileus::photos::PhotoId
/// # ) -> pileus::Result<()> {
/// use pileus::photos::PhotoFile;
///
/// library.download(id, PhotoFile::Raw).await?.save("IMG_0001.DNG").await?;
/// # Ok(())
/// # }
/// ```
///
/// [`ICloudBuilder::timeout`]: crate::ICloudBuilder::timeout
#[must_use = "a download does nothing until it is read"]
pub struct Download {
    operation: &'static str,
    info: FileInfo,
    stream: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send + Sync>>,
    received: u64,
    fingerprinter: Fingerprinter,
    timeout: Duration,
    on_progress: Option<Box<dyn FnMut(u64) + Send + Sync>>,
    /// Only runs while the stream is waiting for data.
    idle: Option<Pin<Box<Sleep>>>,
    ended: bool,
}

impl Download {
    pub(super) fn new(operation: &'static str, info: FileInfo, response: reqwest::Response, timeout: Duration) -> Self {
        Self {
            operation,
            info,
            stream: Box::pin(response.bytes_stream()),
            received: 0,
            fingerprinter: Fingerprinter::new(),
            timeout,
            on_progress: None,
            idle: None,
            ended: false,
        }
    }

    /// The details of the file.
    pub fn info(&self) -> &FileInfo {
        &self.info
    }

    /// Calls `report` with the number of bytes so far whenever data has arrived. [`info`](Self::info) has the total.
    pub fn on_progress(mut self, report: impl FnMut(u64) + Send + Sync + 'static) -> Self {
        self.on_progress = Some(Box::new(report));
        self
    }

    /// Reads the whole file into memory.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Incomplete`] if the size or the fingerprint is wrong.
    pub async fn bytes(mut self) -> Result<Bytes> {
        let mut all = BytesMut::new();
        while let Some(piece) = self.next().await {
            all.extend_from_slice(&piece?);
        }
        Ok(all.freeze())
    }

    /// Writes the file to a path, replacing an existing file.
    ///
    /// The file is written under a temporary name in the same folder and renamed when it is complete. An error, or
    /// dropping the future, leaves nothing behind. On Windows, the path can have at most 260 characters.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Incomplete`] if the size or the fingerprint is wrong, and [`ErrorKind::Io`] if the file cannot be
    /// written.
    pub async fn save(self, path: impl AsRef<Path>) -> Result<()> {
        self.save_to(path.as_ref().to_owned(), Existing::Replace).await
    }

    /// Like [`save`](Self::save), but does not replace an existing file.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::AlreadyExists`] if the path exists, and the errors of [`save`](Self::save).
    pub async fn save_new(self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        // Check this before the download too.
        if tokio::fs::symlink_metadata(path).await.is_ok() {
            return Err(name_is_taken());
        }
        self.save_to(path.to_owned(), Existing::Keep).await
    }

    async fn save_to(mut self, path: PathBuf, existing: Existing) -> Result<()> {
        let folder = match path.parent() {
            Some(folder) if !folder.as_os_str().is_empty() => folder.to_owned(),
            _ => PathBuf::from("."),
        };
        let (file, temporary) = blocking(move || create_temporary(&folder)).await?.into_parts();
        let mut file = File::from_std(file);
        while let Some(piece) = self.next().await {
            file.write_all(&piece?).await.map_err(|e| Error::io(SAVE, e))?;
        }
        finish(&mut file).await.map_err(|e| Error::io(SAVE, e))?;
        drop(file);
        blocking(move || give_name(temporary, &path, existing)).await
    }

    /// Checks the size and the fingerprint at the end of the stream.
    fn check(&self) -> Result<()> {
        let incomplete = |detail: String| Error::new(ErrorKind::Incomplete, self.operation).with_detail(detail);
        if self.received != self.info.size {
            return Err(incomplete(format!("received {} of {} bytes", self.received, self.info.size)));
        }
        let expected = self.info.fingerprint;
        if expected.is_some_and(|expected| expected != self.fingerprinter.clone().finish()) {
            return Err(incomplete("the fingerprint is different".to_owned()));
        }
        Ok(())
    }
}

impl Stream for Download {
    type Item = Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        if this.ended {
            return Poll::Ready(None);
        }
        let item = match this.stream.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(bytes))) => {
                this.idle = None;
                this.received += bytes.len() as u64;
                this.fingerprinter.update(&bytes);
                if let Some(report) = &mut this.on_progress {
                    report(this.received);
                }
                if this.received > this.info.size { this.check().err().map(Err) } else { Some(Ok(bytes)) }
            }
            Poll::Ready(Some(Err(error))) => {
                let kind = if error.is_timeout() { ErrorKind::Timeout } else { ErrorKind::Incomplete };
                Some(Err(Error::new(kind, this.operation).with_source(cause(error, None))))
            }
            Poll::Ready(None) => this.check().err().map(Err),
            Poll::Pending => {
                let timeout = this.timeout;
                let idle = this.idle.get_or_insert_with(|| Box::pin(tokio::time::sleep(timeout)));
                if idle.as_mut().poll(cx).is_pending() {
                    return Poll::Pending;
                }
                Some(Err(Error::new(ErrorKind::Timeout, this.operation)))
            }
        };
        this.ended = !matches!(item, Some(Ok(_)));
        Poll::Ready(item)
    }
}

impl fmt::Debug for Download {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Download").field("info", &self.info).field("received", &self.received).finish_non_exhaustive()
    }
}

/// What to do if the path exists.
#[derive(Clone, Copy, Debug)]
enum Existing {
    Replace,
    Keep,
}

/// Creates a temporary file with the default permissions of a new file.
fn create_temporary(folder: &Path) -> io::Result<NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".icloud-");
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    builder.tempfile_in(folder)
}

/// Writes everything to the disk.
async fn finish(file: &mut File) -> io::Result<()> {
    // Tokio writes on another thread, and only `flush` returns the error of the last write. `sync_all` does not.
    file.flush().await?;
    // Otherwise a power failure could leave an empty file under the final name.
    file.sync_all().await
}

fn give_name(temporary: TempPath, path: &Path, existing: Existing) -> io::Result<()> {
    match existing {
        Existing::Replace => temporary.persist(path),
        Existing::Keep => temporary.persist_noclobber(path),
    }
    .map_err(|e| e.error)?;
    // Sync the folder too, so that the name is on the disk. The file is complete already, so a system that cannot do
    // this is no error.
    #[cfg(unix)]
    if let Some(folder) = path.parent() {
        let folder = if folder.as_os_str().is_empty() { Path::new(".") } else { folder };
        let _ = std::fs::File::open(folder).and_then(|folder| folder.sync_all());
    }
    Ok(())
}

/// Runs a file system operation on a blocking thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> Result<T> {
    let result = tokio::task::spawn_blocking(work).await.unwrap_or_else(|e| Err(io::Error::other(e)));
    result.map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => name_is_taken(),
        _ => Error::io(SAVE, e),
    })
}

fn name_is_taken() -> Error {
    Error::new(ErrorKind::AlreadyExists, SAVE).with_detail("the file exists")
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_full_disk_is_noticed_with_the_last_write() {
        use super::*;

        let mut file = File::options().write(true).open("/dev/full").await.unwrap();
        file.write_all(b"handed to another thread").await.unwrap();
        assert_eq!(finish(&mut file).await.unwrap_err().kind(), io::ErrorKind::StorageFull);
    }
}
