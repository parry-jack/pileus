//! Uploads a picture, attaches its RAW, and moves both to the Shared Library.
//!
//! ```text
//! cargo run --example upload IMG_0001.JPG IMG_0001.DNG 6000 4000 [SESSION.json]
//! ```
//!
//! The numbers are the width and height of the RAW. If this fails, run it again: the id of the photo is stored in
//! `IMG_0001.photo`, so nothing is uploaded twice.

mod support;

use std::error::Error;
use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use pileus::ICloud;
use pileus::photos::{PhotoId, RawUpload, Upload, UploadOutcome};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let [picture, raw, width, height, ..] = arguments.as_slice() else {
        return Err("upload PICTURE RAW WIDTH HEIGHT [SESSION.json]".into());
    };
    let session_path = support::session_path(5);
    let icloud = support::restore(&session_path)?;

    let raw = RawUpload::from_path(raw, width.parse()?, height.parse()?).await?;
    let result = upload(&icloud, picture.as_ref(), raw).await;
    // Apple may have renewed the session, even if the upload failed.
    support::store(&session_path, &icloud.session())?;
    result
}

pub(crate) async fn upload(icloud: &ICloud, picture: &Path, raw: RawUpload) -> Result<(), Box<dyn Error>> {
    let photos = icloud.photos();
    let personal = photos.personal_library().await?;
    let shared = photos.shared_library().await?.ok_or("this account has no Shared Library")?;

    // After the photo was moved, uploading the file again would create a second one.
    let note = picture.with_extension("photo");
    let id = if let Some(id) = read_note(&note)? {
        println!("The picture is already uploaded.");
        id
    } else {
        let outcome = personal.upload(Upload::from_path(picture).await?).await?;
        let id = outcome.photo_id().clone();
        match outcome {
            UploadOutcome::Created(job) => {
                println!("Uploaded. Waiting for Apple to process it.");
                job.wait(Duration::from_secs(300)).await?;
            }
            _ => println!("The picture was already in the library."),
        }
        // Not before the wait: if processing fails, the next run has to upload the file again.
        write_note(&note, &id)?;
        id
    };
    // An earlier run may have moved it already, or a person without the RAW.
    let is_shared = shared.photo(&id).await?.is_some();
    let library = if is_shared { &shared } else { &personal };
    library.attach_raw(&id, raw).await?;
    println!("The RAW is attached.");
    if !is_shared {
        personal.move_to(&shared, &[id]).await.into_result()?;
    }
    println!("The photo is in the Shared Library.");
    Ok(())
}

/// Stores the id of the photo atomically: a truncated id could be that of another photo.
fn write_note(path: &Path, id: &PhotoId) -> io::Result<()> {
    let unfinished = path.with_extension("photo.new");
    fs::write(&unfinished, format!("{}\n{}\n", id.asset_id(), id.master_id()))?;
    fs::rename(unfinished, path)
}

/// Reads the id that an earlier run has stored.
fn read_note(path: &Path) -> Result<Option<PhotoId>, Box<dyn Error>> {
    let text = match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        text => text?,
    };
    let mut lines = text.lines();
    match (lines.next(), lines.next()) {
        (Some(asset), Some(master)) => Ok(Some(PhotoId::new(asset, master))),
        _ => Err(format!("{} is not a photo id", path.display()).into()),
    }
}
