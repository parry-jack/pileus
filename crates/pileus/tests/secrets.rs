//! Secrets must not appear in `Debug`, errors or logs. This is a separate program because its log subscriber is global.

#[allow(dead_code, reason = "this needs only some of it")]
#[path = "it/common.rs"]
mod common;

use std::fmt::Write as _;
use std::io;
use std::sync::{Arc, Mutex};

use fake_icloud::{APPLE_ACCOUNT, CODE, FakeICloud, OWNER, PASSWORD, PERSONAL};
use pileus::photos::{FileBody, PhotoFile, Upload};
use pileus::{Error, SignIn};
use serde_json::{Value, json};
use tracing_subscriber::fmt::MakeWriter;

use common::{builder, code_challenge, id, libraries};

/// Captures all log output.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Log {
    type Writer = Self;

    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

/// An error's message with all its sources.
fn all_of(error: &Error) -> String {
    let mut text = format!("{error}\n{error:?}\n{error:#?}\n");
    let mut source = std::error::Error::source(error);
    while let Some(error) = source {
        writeln!(text, "{error}\n{error:?}").unwrap();
        source = error.source();
    }
    text
}

/// Collects all strings in a JSON value.
fn texts(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::String(text) => found.push(text.clone()),
        Value::Array(values) => values.iter().for_each(|value| texts(value, found)),
        Value::Object(values) => values.values().for_each(|value| texts(value, found)),
        _ => {}
    }
}

#[tokio::test]
async fn nothing_that_is_secret_shows() {
    let log = Log::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::TRACE)
        .with_writer(log.clone());
    tracing::subscriber::set_global_default(subscriber.finish()).unwrap();

    let mut shown = String::new();
    let mut show = |text: String| shown.push_str(&text);
    let fake = FakeICloud::start().await;

    let builder = || builder(&fake);
    show(all_of(&builder().sign_in(APPLE_ACCOUNT, "wrong password").await.unwrap_err()));
    let challenge = code_challenge(builder()).await;
    show(format!("{challenge:?} {:?}", SignIn::CodeRequired(challenge.clone())));
    show(all_of(&challenge.submit_code("987654").await.unwrap_err()));
    let icloud = challenge.submit_code(CODE).await.unwrap();
    let session = icloud.session();
    // A builder's `Debug` includes the endpoints, so remove them first.
    let trusting = format!("{:?}", builder().trusted_by(&session)).replace(fake.home_url(), "");
    let trusting = trusting.replace(fake.auth_url(), "").replace(fake.setup_url(), "");
    show(format!("{icloud:?} {session:?} {trusting} {:?} {:?}", icloud.photos(), SignIn::Complete(icloud.clone())));

    fake.put_photo(PERSONAL, "IMG_7777.HEIC", b"a photo");
    let (personal, shared) = libraries(&icloud).await;
    show(format!("{personal:?} {shared:?}"));
    let photo = id("IMG_7777.HEIC");
    for (operation, status) in [("records/lookup", 400), ("records/lookup", 500), ("download", 403)] {
        fake.fail_next(operation, 3, status, json!({ "reason": "no" }));
        show(all_of(&personal.download(&photo, PhotoFile::Original).await.unwrap_err()));
    }
    show(all_of(&personal.download(&photo, PhotoFile::Raw).await.unwrap_err()));
    fake.lose_next("records/lookup", 3);
    show(all_of(&personal.photo(&photo).await.unwrap_err()));
    fake.stall_next("records/modify", 1);
    let nobody = id("nobody-9999");
    show(all_of(&personal.set_favorite(std::slice::from_ref(&nobody), true).await.into_result().unwrap_err()));
    show(all_of(&personal.move_to(&shared, &[nobody]).await.into_result().unwrap_err()));
    let upload = || Upload::new("IMG_7778.HEIC", FileBody::from_bytes("another photo"));
    fake.lose_next("bytes", 1);
    show(all_of(&personal.upload(upload()).await.unwrap_err()));
    show(format!("{:?}", personal.upload(upload()).await.map(drop)));

    let (auth, port) = (fake.auth_url().to_owned(), fake.auth_url().split([':', '/']).nth(4).unwrap().to_owned());
    fake.sign_out();
    show(all_of(&personal.photo(&photo).await.unwrap_err()));
    let last = icloud.session();
    drop(fake);
    tokio::task::yield_now().await;
    show(all_of(&personal.photo(&photo).await.unwrap_err()));

    let mut secrets = Vec::new();
    for session in [session, last] {
        texts(&serde_json::from_str(&session.to_json()).unwrap(), &mut secrets);
    }
    // Skip strings that aren't secret: the country code and the cookie domain.
    secrets.retain(|text| text.len() > 3 && text != "127.0.0.1");
    assert!(secrets.len() >= 6, "the account, the client, two tokens and the cookies: {secrets:?}");
    secrets.extend([PASSWORD, "wrong password", CODE, "987654", OWNER].map(str::to_owned));
    secrets.extend(["IMG_7777", "IMG_7778", "nobody-9999", "dsid", "/auth", "/svc"].map(str::to_owned));

    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let own: String = log.lines().filter(|line| line.contains("pileus")).map(|line| format!("{line}\n")).collect();
    assert!(own.contains("operation=\"sign in\"") && own.contains("status="), "{own}");
    assert!(shown.contains("Session { .. }") && shown.contains("kind: SignedOut"), "{shown}");
    for secret in secrets {
        assert!(!shown.contains(&secret), "{secret} shows in {shown}");
        assert!(!log.contains(&secret), "{secret} was logged");
    }
    assert!(!own.contains(&port), "{port}: {own}");
    assert!(!shown.contains(&port), "{port}: {shown}");
    assert!(!shown.contains(&auth), "an address shows");
}
