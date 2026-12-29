//! Runs the simulated iCloud for tests that are not written in Rust.
//!
//! Prints its URLs as one line of JSON, and exits when its standard input closes, so that it can't outlive the tests.

use std::io::Write;

use fake_icloud::FakeICloud;
use serde_json::json;
use tokio::io::{AsyncReadExt, stdin};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let fake = FakeICloud::start().await;
    let addresses = json!({
        "auth": fake.auth_url(), "setup": fake.setup_url(), "home": fake.home_url(), "control": fake.control_url(),
    });
    let mut out = std::io::stdout().lock();
    writeln!(out, "{addresses}")?;
    out.flush()?;
    drop(out);

    let (mut stdin, mut ignored) = (stdin(), [0; 1024]);
    while stdin.read(&mut ignored).await? > 0 {}
    Ok(())
}
