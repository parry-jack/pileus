//! Mirrors the personal library to a folder. Each run downloads only what is new.
//!
//! ```text
//! cargo run --example mirror FOLDER [SESSION.json]
//! ```
//!
//! Photos deleted in iCloud stay in the folder. Only originals and RAWs are downloaded, not edited versions.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use pileus::photos::{Change, Library, PhotoFile, PhotoId, SyncToken};
use pileus::{ErrorKind, ICloud};
use serde::{Deserialize, Serialize};

/// What the next run needs to know.
#[derive(Default, Serialize, Deserialize)]
struct Progress {
    token: Option<String>,
    /// The assets of each master, since attaching a RAW changes only the master.
    assets: BTreeMap<String, BTreeSet<String>>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let folder = PathBuf::from(std::env::args_os().nth(1).ok_or("mirror FOLDER [SESSION.json]")?);
    let session_path = support::session_path(2);
    let icloud = support::restore(&session_path)?;
    fs::create_dir_all(&folder)?;

    let result = mirror(&icloud, &folder).await;
    // Apple may have renewed the session, even if the mirroring failed.
    support::store(&session_path, &icloud.session())?;
    result
}

pub(crate) async fn mirror(icloud: &ICloud, folder: &Path) -> Result<(), Box<dyn Error>> {
    let library = icloud.photos().personal_library().await?;
    let progress_path = folder.join(format!(".{}.json", library.id()));
    let mut progress: Progress = match fs::read_to_string(&progress_path) {
        Ok(json) => serde_json::from_str(&json)?,
        Err(_) => Progress::default(),
    };
    let mut may_start_again = true;
    loop {
        let token = progress.token.as_deref().map(SyncToken::from);
        let page = match library.changes(token.as_ref()).await {
            // Only once. A second time, the token is not the problem.
            Err(error) if error.kind() == ErrorKind::SyncTokenExpired && may_start_again => {
                println!("The sync token has expired. Starting again; existing files are not downloaded again.");
                may_start_again = false;
                progress.token = None;
                continue;
            }
            result => result?,
        };
        for change in &page.changes {
            match change {
                Change::Asset(asset) if !asset.is_deleted => {
                    let assets = progress.assets.entry(asset.id.master_id().to_owned()).or_default();
                    assets.insert(asset.id.asset_id().to_owned());
                    save(&library, &asset.id, folder).await?;
                }
                // For example, a RAW was attached.
                Change::Master(master) => {
                    for asset_id in progress.assets.get(&master.id).into_iter().flatten() {
                        save(&library, &PhotoId::new(asset_id, &master.id), folder).await?;
                    }
                }
                Change::Unreadable { record_id, .. } => eprintln!("cannot read the record {record_id:?}"),
                _ => {}
            }
        }
        // Store the token last, so that an interrupted page is fetched again.
        progress.token = Some(page.next_token.as_str().to_owned());
        let temporary = progress_path.with_extension("new");
        fs::write(&temporary, serde_json::to_string(&progress)?)?;
        fs::rename(temporary, &progress_path)?;
        if !page.has_more {
            return Ok(());
        }
    }
}

/// Saves the picture and the RAW of a photo.
async fn save(library: &Library, id: &PhotoId, folder: &Path) -> Result<(), Box<dyn Error>> {
    // The asset has no file name, and the photo may be gone by now.
    let Some(photo) = library.photo(id).await? else { return Ok(()) };
    if photo.original.is_none() {
        // The master will be among the changes when its files arrive.
        eprintln!("{} has no files", id.asset_id());
    }
    let name = photo.filename.as_deref().unwrap_or("photo");
    for file in [PhotoFile::Original, PhotoFile::Raw] {
        let Some(info) = photo.file(file) else { continue };
        let name = match file {
            PhotoFile::Raw => Path::new(name).with_extension(info.extension().unwrap_or("raw")),
            _ => PathBuf::from(name),
        };
        // File names are not unique, but asset ids are.
        let path = folder.join(format!("{} {}", id.asset_id(), name.display()));
        if path.exists() {
            continue;
        }
        library.download(id, file).await?.save(&path).await?;
        println!("{}", path.display());
    }
    Ok(())
}
