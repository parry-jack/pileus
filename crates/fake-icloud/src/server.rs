//! The server: routing, and what is done for every request.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State as Extract};
use axum::http::{HeaderName, HeaderValue, Method};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Router, http::Uri};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::http::{Complained, Refusal, status};
use crate::state::{Planned, State};
use crate::{albums, control, records, sign_in, transfers};

/// The operations a client can request, each named by the end of its URL path. Files use `bytes` (upload) and
/// `download`. `control` and `unknown` don't exist at Apple.
///
/// They are `auth`, `signin/init`, `signin/complete`, `repair/complete`, `verify/trusteddevice/securitycode`,
/// `verify/phone`, `verify/phone/securitycode`, `verify/security/key`, `2sv/trust`, `accountLogin`, `validate`,
/// `requestWebAccessState`, `zones/list`, `records/lookup`, `records/query`, `records/modify`, `changes/zone`,
/// `assets/upload`, `createUploadUrl`, `putAsset`, `uploadStatus`, `sharedlibrary/move`, `bytes`, `download`, `control`
/// and `unknown`.
pub const OPERATIONS: [&str; 26] = [
    "auth",
    "signin/init",
    "signin/complete",
    "repair/complete",
    "verify/trusteddevice/securitycode",
    "verify/phone",
    "verify/phone/securitycode",
    "verify/security/key",
    "2sv/trust",
    "accountLogin",
    "validate",
    "requestWebAccessState",
    "zones/list",
    "records/lookup",
    "records/query",
    "records/modify",
    "changes/zone",
    "assets/upload",
    "createUploadUrl",
    "putAsset",
    "uploadStatus",
    "sharedlibrary/move",
    "bytes",
    "download",
    // These two don't exist at Apple.
    "control",
    "unknown",
];

/// How long to wait for the state's lock before panicking.
const HELD_TOO_LONG: Duration = Duration::from_secs(5);

/// Shared by all handlers.
#[derive(Debug)]
pub(crate) struct Server {
    state: Mutex<State>,
    /// Closed when the server stops, which ends stalled requests.
    stop: watch::Receiver<()>,
}

impl Server {
    /// Panics instead of deadlocking when a test holds the guard across an `await` or locks twice in one statement.
    #[track_caller]
    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        let since = Instant::now();
        loop {
            match self.state.try_lock() {
                Ok(mut state) => {
                    state.finish_photos();
                    return state;
                }
                // Don't add a second panic to a failed test.
                Err(TryLockError::Poisoned(poisoned)) => return poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => {}
            }
            assert!(
                since.elapsed() < HELD_TOO_LONG,
                "fake-icloud: the state is locked: call state() once per statement, and never hold it across an await"
            );
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    /// Waits until the server stops.
    pub(crate) async fn stopped(&self) {
        let mut stop = self.stop.clone();
        while stop.changed().await.is_ok() {}
    }

    /// Leaves a request unanswered until the server stops.
    pub(crate) async fn never_answer(&self) -> ! {
        self.stopped().await;
        hang_up()
    }
}

fn operation(method: &Method, path: &str) -> &'static str {
    let rest = if let Some(rest) = path.strip_prefix("/services/") {
        // Skip the service and database names at the start of the path.
        rest
    } else if path.starts_with("/bytes/") {
        return if method == Method::GET { "download" } else { "bytes" };
    } else if path.starts_with("/control/") {
        return "control";
    } else {
        path.trim_end_matches('/')
    };
    // Prefer the longest match, in case one operation is a suffix of another.
    let fits = OPERATIONS.into_iter().filter(|operation| {
        rest.strip_suffix(operation).is_some_and(|before| before.is_empty() || before.ends_with('/'))
    });
    fits.max_by_key(|operation| operation.len()).unwrap_or("unknown")
}

/// Breaks the connection. A panic with `resume_unwind` does so without printing a message.
fn hang_up() -> ! {
    std::panic::resume_unwind(Box::new("connection broken by the test"))
}

/// Records the request, applies planned responses, and records complaints.
async fn watch_over(Extract(server): Extract<Arc<Server>>, request: Request, next: Next) -> Response {
    let operation = operation(request.method(), request.uri().path());
    if operation == "control" {
        return next.run(request).await;
    }
    let planned = {
        let mut state = server.state();
        state.requests.push(operation.into());
        state.planned.get_mut(operation).and_then(|planned| planned.pop_front())
    };
    if matches!(planned, Some(Planned::Stall)) {
        server.never_answer().await;
    }
    let cookies = sign_in::check_cookies(request.uri().path(), request.headers());
    let response = if let Some(Planned::Answer { status, headers, body }) = &planned {
        // Read the body first: a client that is still sending might miss the response.
        let _ = axum::body::to_bytes(request.into_body(), usize::MAX).await;
        planned_answer(*status, headers, body)
    } else if let Err(refusal) = cookies {
        refusal.into_response()
    } else {
        next.run(request).await
    };
    if let Some(Complained(words)) = response.extensions().get() {
        server.state().complain(operation, words);
    }
    if matches!(planned, Some(Planned::Lose)) {
        hang_up();
    }
    response
}

fn planned_answer(code: u16, headers: &[(String, String)], body: &Value) -> Response {
    let body = match body {
        Value::Null => Body::empty().into_response(),
        Value::String(text) => text.clone().into_response(),
        json => Json(json).into_response(),
    };
    let mut response = (status(code), body).into_response();
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(name), HeaderValue::from_str(value)) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

async fn unknown(method: Method, uri: Uri) -> Refusal {
    Refusal::Complaint(format!("unknown endpoint: {method} {}", uri.path()))
}

fn router(server: Arc<Server>) -> Router {
    let database = "/services/ckdatabasews/database/1/com.apple.photos.cloud/production/{database}";
    let of = |path: &str| format!("{database}/{path}");
    Router::new()
        .route("/auth", get(sign_in::factors))
        .route("/auth/", get(sign_in::factors))
        .route("/auth/signin/init", post(sign_in::init))
        .route("/auth/signin/complete", post(sign_in::complete))
        .route("/auth/repair/complete", post(sign_in::repair))
        .route("/auth/verify/trusteddevice/securitycode", post(sign_in::take_code).put(sign_in::send_code))
        .route("/auth/verify/phone", axum::routing::put(sign_in::send_text))
        .route("/auth/verify/phone/securitycode", post(sign_in::take_texted_code))
        .route("/auth/verify/security/key", post(sign_in::take_key))
        .route("/auth/2sv/trust", get(sign_in::trust))
        .route("/setup/accountLogin", post(sign_in::account_login))
        .route("/setup/validate", post(sign_in::validate))
        .route("/setup/requestWebAccessState", post(sign_in::web_access))
        .route(&of("zones/list"), get(records::zones))
        .route(&of("records/lookup"), post(records::lookup))
        .route(&of("records/query"), post(albums::query))
        .route(&of("records/modify"), post(records::modify))
        .route(&of("changes/zone"), post(records::changes))
        .route(&of("assets/upload"), post(records::place))
        .route("/services/sharedlibrary/sharedlibrary/move", post(records::move_photos))
        .route("/services/photosupload/photosupload/createUploadUrl", post(transfers::create_url))
        .route("/services/photosupload/photosupload/putAsset", post(transfers::put_asset))
        .route("/services/photosupload/photosupload/uploadStatus", post(transfers::upload_status))
        .route("/bytes/{key}", get(transfers::give).post(transfers::receive))
        .nest("/control", control::router())
        .fallback(unknown)
        .method_not_allowed_fallback(unknown)
        .layer(from_fn_with_state(Arc::clone(&server), watch_over))
        .layer(DefaultBodyLimit::disable())
        .with_state(server)
}

/// Listens on a free port that no other server in this process has used. Clients remember rate limits by URL, so a
/// reused port would make the next test wait.
async fn listen() -> (TcpListener, u16) {
    static HAD: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());
    let mut tries = 0;
    loop {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port on 127.0.0.1");
        let port = listener.local_addr().expect("a listener has an address").port();
        tries += 1;
        if HAD.lock().unwrap_or_else(PoisonError::into_inner).insert(port) || tries == 100 {
            return (listener, port);
        }
    }
}

/// Runs until the sender is dropped.
pub(crate) async fn start() -> (Arc<Server>, watch::Sender<()>) {
    let (listener, port) = listen().await;
    // The web page has another host than the services, as at Apple. A client that confuses the two fails.
    let state = State::new(format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}"));
    let (stopper, stop) = watch::channel(());
    let server = Arc::new(Server { state: Mutex::new(state), stop });
    let (app, until) = (router(Arc::clone(&server)), Arc::clone(&server));
    tokio::spawn(async move {
        let serve = axum::serve(listener, app).with_graceful_shutdown(async move { until.stopped().await });
        if let Err(error) = serve.await {
            eprintln!("fake-icloud: {error}");
        }
    });
    (server, stopper)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations_are_the_end_of_a_path() {
        let ck = "/services/ckdatabasews/database/1/com.apple.photos.cloud/production/private";
        for (path, expected) in [
            ("/auth", "auth"),
            ("/auth/", "auth"),
            ("/auth/verify/phone", "verify/phone"),
            ("/auth/verify/phone/securitycode", "verify/phone/securitycode"),
            ("/services/sharedlibrary/sharedlibrary/move", "sharedlibrary/move"),
            (&format!("{ck}/changes/zone"), "changes/zone"),
            ("/bytes/f1", "download"),
            ("/control/state", "control"),
            ("/authentic", "unknown"),
            ("/", "unknown"),
        ] {
            assert_eq!(operation(&Method::GET, path), expected, "{path}");
        }
        assert_eq!(operation(&Method::POST, "/bytes/u1"), "bytes");
    }
}
