//! A simulated iCloud for tests of programs that use `pileus`: a local server with one made-up account.
//!
//! It validates every request, somewhat more strictly than Apple does. An invalid one gets 400, and the reason is added
//! to [`State::complaints`]. End each test with [`FakeICloud::assert_no_complaints`].
//!
//! It listens on 127.0.0.1 only and never contacts Apple.
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")] async fn main() {
//! use fake_icloud::{FakeICloud, PERSONAL};
//! use serde_json::json;
//!
//! let fake = FakeICloud::start().await;
//! fake.put_photo(PERSONAL, "IMG_0001.HEIC", b"a photo");
//! fake.state().switches.page_size = 1;
//! fake.fail_next("records/lookup", 1, 503, json!({}));
//! // Connect the client under test to fake.auth_url(), fake.setup_url() and fake.home_url().
//! assert_eq!(fake.count("records/lookup"), 0);
//! fake.assert_no_complaints();
//! # }
//! ```
//!
//! `docs/fake-icloud.md` in this repository describes how the account behaves, and the control interface.
//!
//! # The program
//!
//! For tests in other languages, the program `fake-icloud` prints one line, `{"auth": "http://…", "setup": "http://…",
//! "home": "http://…", "control": "http://…"}`, and exits when its standard input closes.

mod albums;
mod control;
mod details;
mod http;
mod library;
mod records;
mod server;
mod sign_in;
mod srp;
mod state;
mod transfers;

use std::fmt;
use std::sync::{Arc, MutexGuard};

use axum::body::Bytes;
use serde_json::{Map, Value};
use tokio::sync::watch;

use server::Server;
use state::Planned;

pub use albums::Album;
pub use library::{PhotoFile, fingerprint};
pub use server::OPERATIONS;
pub use sign_in::sign_with_key;
pub use state::{
    DownloadFault, OTHER_OWNER, OWNER, PERSONAL, SHARED, SharedLibrary, State, Switches, Upload, UploadFault,
};

/// The Apple Account that can sign in.
pub const APPLE_ACCOUNT: &str = "someone@example.com";
/// Its password. Sending it in plain text is a complaint.
pub const PASSWORD: &str = "correct horse";
/// The correct code, on the devices and by text message.
pub const CODE: &str = "123456";
/// The id of the security key.
pub const KEY_ID: &[u8] = &[0xab, 0xcd, 0xef];

/// A simulated iCloud. It runs until its last clone is dropped or the runtime ends.
#[derive(Clone)]
pub struct FakeICloud {
    server: Arc<Server>,
    _running: Arc<watch::Sender<()>>,
    addresses: Arc<Addresses>,
}

struct Addresses {
    auth: String,
    setup: String,
    home: String,
    control: String,
}

impl fmt::Debug for FakeICloud {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeICloud").field("auth_url", &self.addresses.auth).finish_non_exhaustive()
    }
}

/// Panics with the caller's mistake.
#[track_caller]
fn must<T>(result: Result<T, String>) -> T {
    match result {
        Ok(value) => value,
        Err(why) => panic!("fake-icloud: {why}"),
    }
}

impl FakeICloud {
    /// Starts a server on a free port.
    ///
    /// # Panics
    ///
    /// If it can't listen on 127.0.0.1.
    pub async fn start() -> Self {
        let (server, running) = server::start().await;
        let addresses = {
            let state = server.state();
            Addresses {
                auth: format!("{}/auth", state.root),
                setup: format!("{}/setup", state.root),
                home: state.home.clone(),
                control: format!("{}/control", state.root),
            }
        };
        Self { server, _running: Arc::new(running), addresses: Arc::new(addresses) }
    }

    /// The sign-in service, in place of `https://idmsa.apple.com/appleauth/auth`.
    pub fn auth_url(&self) -> &str {
        &self.addresses.auth
    }

    /// The session service, in place of `https://setup.icloud.com/setup/ws/1`.
    pub fn setup_url(&self) -> &str {
        &self.addresses.setup
    }

    /// The web page the client claims to be, in place of `https://www.icloud.com`. Its host differs from the others
    /// (`localhost`), and nothing answers there.
    pub fn home_url(&self) -> &str {
        &self.addresses.home
    }

    /// The control interface, described in `docs/fake-icloud.md`.
    pub fn control_url(&self) -> &str {
        &self.addresses.control
    }

    /// The switches and what was recorded. The server answers nothing while the guard is held, so drop it before an
    /// `await`. Two calls in one statement, such as `(fake.state().sessions, fake.state().clashes)`, deadlock.
    ///
    /// # Panics
    ///
    /// If the guard isn't released within five seconds.
    #[track_caller]
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.server.state()
    }

    /// Adds or replaces a photo: an asset with the id `name`, and a master with the id `m-` + `name`.
    ///
    /// The file name's extension sets the type. It knows jpg, jpeg, heic, heif, hif, png, webp, mov, mp4, and the RAW
    /// types arw, cr2, cr3, crw, dng, nef, nrw, orf, pef, raf and rw2. All others are `public.data`.
    ///
    /// # Panics
    ///
    /// If there is no such library. This applies to all functions that take a library.
    #[track_caller]
    pub fn put_photo(&self, library: &str, name: &str, bytes: &[u8]) {
        self.put_file(library, name, PhotoFile::Original, bytes);
    }

    /// Adds another file to an existing photo, such as a RAW or an edited version.
    ///
    /// A RAW has the type `com.adobe.raw-image`. To set another one, change the field `resOriginalAltFileType` of the
    /// master with [`change_record`](Self::change_record).
    ///
    /// # Panics
    ///
    /// If there is no such photo.
    #[track_caller]
    pub fn put_file(&self, library: &str, name: &str, file: PhotoFile, bytes: &[u8]) {
        must(self.state().put(library, name, file, Bytes::copy_from_slice(bytes)));
    }

    /// Adds or replaces any record, unvalidated. It needs a `recordName`, a `recordType`, and `fields` in Apple's
    /// format: `{"assetDate": {"value": 0, "type": "TIMESTAMP"}}`.
    ///
    /// # Panics
    ///
    /// If the name or the type is missing.
    #[track_caller]
    pub fn put_record(&self, library: &str, record: &Value) {
        must(self.state().put_record(library, record));
    }

    /// Changes fields of a record, as another device would. Null removes a field. With no fields, only the record's
    /// change tag changes.
    ///
    /// # Panics
    ///
    /// If there is no such record.
    #[track_caller]
    pub fn change_record(&self, library: &str, name: &str, fields: &Map<String, Value>) {
        must(self.state().change(library, name, fields));
    }

    /// Sets the caption of a photo, as another device would. An empty one is stored as an empty value.
    ///
    /// # Panics
    ///
    /// If there is no such photo.
    #[track_caller]
    pub fn set_caption(&self, library: &str, name: &str, caption: &str) {
        must(self.state().set_caption(library, name, caption));
    }

    /// Sets the latitude and longitude of a photo, as another device would. `None` removes them.
    ///
    /// # Panics
    ///
    /// If there is no such photo.
    #[track_caller]
    pub fn set_location(&self, library: &str, name: &str, location: Option<(f64, f64)>) {
        must(self.state().set_location(library, name, location));
    }

    /// Removes a record permanently. Clients see the removal in the changes.
    ///
    /// # Panics
    ///
    /// If there is no such record.
    #[track_caller]
    pub fn remove_record(&self, library: &str, name: &str) {
        must(self.state().remove(library, name));
    }

    /// Moves a photo to the other library, as another device would.
    ///
    /// # Panics
    ///
    /// If there is no such photo.
    #[track_caller]
    pub fn move_photo(&self, from: &str, to: &str, name: &str) {
        must(self.state().move_photo(from, to, name));
    }

    /// The asset ids of the photos in a library, except those moved away or in Recently Deleted.
    #[track_caller]
    pub fn photos(&self, library: &str) -> Vec<String> {
        must(self.state().photos(library))
    }

    /// The caption of a photo.
    pub fn caption(&self, library: &str, name: &str) -> Option<String> {
        self.state().library(library).ok()?.get(name)?.caption()
    }

    /// The latitude and longitude of a photo.
    pub fn location(&self, library: &str, name: &str) -> Option<(f64, f64)> {
        self.state().library(library).ok()?.get(name)?.location()
    }

    /// The albums in display order, except deleted ones.
    pub fn albums(&self) -> Vec<Album> {
        self.state().albums()
    }

    /// A record in the format that clients receive.
    pub fn record(&self, library: &str, name: &str) -> Option<Value> {
        self.state().record(library, name)
    }

    /// The content of a file.
    pub fn file(&self, library: &str, name: &str, file: PhotoFile) -> Option<Vec<u8>> {
        self.state().file(library, name, file).map(Vec::from)
    }

    /// Answers the next `times` requests for an operation (see [`OPERATIONS`]) with this, without processing them.
    /// Repeated calls queue up.
    ///
    /// A null body is sent empty, a string as it is, such as `"<html>"`, and everything else as JSON.
    ///
    /// # Panics
    ///
    /// If there is no such operation.
    #[track_caller]
    pub fn fail_next(&self, operation: &str, times: u32, status: u16, body: Value) {
        self.fail_next_with_headers(operation, times, status, &[], body);
    }

    /// Like [`fail_next`](Self::fail_next), with headers such as `Retry-After`.
    ///
    /// # Panics
    ///
    /// If there is no such operation.
    #[track_caller]
    pub fn fail_next_with_headers(
        &self,
        operation: &str,
        times: u32,
        status: u16,
        headers: &[(&str, &str)],
        body: Value,
    ) {
        let headers = headers.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
        must(self.state().plan(operation, times, Planned::Answer { status, headers, body }));
    }

    /// Processes the next requests for an operation, but breaks the connection instead of answering.
    ///
    /// # Panics
    ///
    /// If there is no such operation.
    #[track_caller]
    pub fn lose_next(&self, operation: &str, times: u32) {
        must(self.state().plan(operation, times, Planned::Lose));
    }

    /// Leaves the next requests for an operation unprocessed and unanswered.
    ///
    /// # Panics
    ///
    /// If there is no such operation.
    #[track_caller]
    pub fn stall_next(&self, operation: &str, times: u32) {
        must(self.state().plan(operation, times, Planned::Stall));
    }

    /// Ends all sessions. Clients can start new ones with their tokens.
    pub fn end_sessions(&self) {
        self.state().end_sessions();
    }

    /// Ends all sessions and revokes the clients' tokens: signing in again is required, without a second factor for
    /// trusted clients.
    pub fn sign_out(&self) {
        self.state().sign_out();
    }

    /// Invalidates all sync tokens handed out so far.
    pub fn expire_sync_tokens(&self) {
        self.state().token_generation += 1;
    }

    /// How many requests for an operation were received, including failed ones.
    ///
    /// # Panics
    ///
    /// If there is no such operation.
    #[track_caller]
    pub fn count(&self, operation: &str) -> u32 {
        assert!(
            OPERATIONS.contains(&operation),
            "fake-icloud: unknown operation {operation}, expected one of {OPERATIONS:?}"
        );
        let requests = self.state().requests.iter().filter(|asked| *asked == operation).count();
        u32::try_from(requests).unwrap_or(u32::MAX)
    }

    /// Fails if the client sent an invalid request.
    ///
    /// # Panics
    ///
    /// If there are complaints. The message lists them.
    #[track_caller]
    pub fn assert_no_complaints(&self) {
        let complaints = self.state().complaints.clone();
        assert!(complaints.is_empty(), "the client sent invalid requests:\n  {}", complaints.join("\n  "));
    }
}
