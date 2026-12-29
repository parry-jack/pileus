//! The control interface and the program.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use fake_icloud::{FakeICloud, PERSONAL, PhotoFile, SHARED, SharedLibrary, sign_with_key};
use reqwest::Client;
use serde_json::{Value, json};

use crate::browser::Browser;

/// Sends a control request and returns the status and body.
async fn tell(control: &str, path: &str, body: Value) -> (u16, Value) {
    let answer = Client::new().post(format!("{control}/{path}")).body(body.to_string()).send().await.unwrap();
    (answer.status().as_u16(), serde_json::from_slice(&answer.bytes().await.unwrap()).unwrap())
}

async fn state(control: &str) -> Value {
    let answer = Client::new().get(format!("{control}/state")).send().await.unwrap();
    serde_json::from_slice(&answer.bytes().await.unwrap()).unwrap()
}

#[tokio::test]
async fn it_does_what_the_rust_interface_does() {
    let fake = FakeICloud::start().await;
    let control = fake.control_url();
    let ok = (200, json!({}));
    let photo = json!({ "library": PERSONAL, "name": "A.JPG", "bytes": "YSBwaG90bw==" });
    assert_eq!(tell(control, "photo", photo).await, ok);
    let raw = json!({ "library": PERSONAL, "name": "A.JPG", "file": "raw", "bytes": "cmF3" });
    assert_eq!(tell(control, "photo", raw).await, ok);
    assert_eq!(fake.file(PERSONAL, "A.JPG", PhotoFile::Raw).unwrap(), b"raw");
    let file = |kind: &str| json!({ "library": PERSONAL, "name": "A.JPG", "file": kind });
    assert_eq!(tell(control, "file", file("original")).await, (200, json!({ "bytes": "YSBwaG90bw==" })));
    assert_eq!(tell(control, "file", file("edited")).await, (200, json!({ "bytes": null })));

    let record = json!({ "recordName": "odd", "recordType": "CPLAsset", "fields": {} });
    assert_eq!(tell(control, "record", json!({ "library": SHARED, "record": record })).await, ok);
    let heart = json!({ "library": SHARED, "name": "odd", "fields": { "isFavorite": { "value": 1 } } });
    assert_eq!(tell(control, "change", heart).await, ok);
    assert_eq!(fake.record(SHARED, "odd").unwrap()["fields"]["isFavorite"]["value"], 1);
    let caption = json!({ "library": SHARED, "name": "odd", "caption": "Käfer" });
    assert_eq!(tell(control, "caption", caption).await, ok);
    let location = json!({ "library": SHARED, "name": "odd", "location": [1.5, -2.5] });
    assert_eq!(tell(control, "location", location).await, ok);
    let library = &state(control).await["libraries"][SHARED];
    assert_eq!(
        (&library["captions"], &library["locations"]),
        (&json!({ "odd": "Käfer" }), &json!({ "odd": [1.5, -2.5] }))
    );
    assert_eq!(tell(control, "remove", json!({ "library": SHARED, "name": "odd" })).await, ok);
    assert_eq!(tell(control, "move", json!({ "from": PERSONAL, "to": SHARED, "name": "A.JPG" })).await, ok);

    let (_, switches) =
        tell(control, "switches", json!({ "shared_library": "joined", "download_fault": { "slow": 5 } })).await;
    assert_eq!((&switches["page_size"], &switches["download_fault"]["slow"]), (&json!(5), &json!(5)));
    assert_eq!(fake.state().switches.shared_library, SharedLibrary::Joined);

    let browser = Browser::signed_in(&fake).await;
    let fail = json!({ "operation": "validate", "status": 503, "headers": { "Retry-After": "1" }, "body": "later" });
    assert_eq!(tell(control, "fail", fail).await, ok);
    let failed = browser.setup("validate", &Value::Null).await;
    assert_eq!((failed.status, failed.header("Retry-After").as_deref()), (503, Some("1")));
    assert_eq!(tell(control, "end-sessions", Value::Null).await, ok);
    assert_eq!(browser.setup("validate", &Value::Null).await.status, 421);
    assert_eq!(browser.setup("nonsense", &Value::Null).await.status, 400);

    let now = state(control).await;
    assert_eq!((&now["counts"]["validate"], &now["sessions"]), (&json!(2), &json!(1)));
    assert_eq!(now["complaints"].as_array().unwrap().len(), 1);
    assert_eq!(now["libraries"][SHARED]["photos"], json!(["A.JPG"]));
    let mut left = now["libraries"][PERSONAL]["records"].as_array().unwrap().iter();
    let left = left.find(|record| record["recordName"] == "A.JPG").unwrap();
    assert_eq!(left["fields"]["isSparsePrivateRecord"]["value"], 1);

    let signed =
        tell(control, "sign-with-key", json!({ "authenticator_data": "AQID", "client_data_hash": "AA==" })).await;
    let expected = sign_with_key(&[1, 2, 3], &[0]);
    assert_eq!(signed.1["signature"], base64::Engine::encode(&base64::engine::general_purpose::STANDARD, expected));

    for path in ["sign-out", "expire-tokens", "reset"] {
        assert_eq!(tell(control, path, Value::Null).await, ok, "{path}");
    }
    let now = state(control).await;
    assert_eq!((&now["complaints"], &now["libraries"][SHARED]["photos"]), (&json!([]), &json!([])));
    assert_eq!(now["switches"]["shared_library"], "owned");
    fake.assert_no_complaints();
}

#[tokio::test]
async fn it_says_what_a_test_did_wrong() {
    let fake = FakeICloud::start().await;
    for (path, body, words) in [
        ("photo", json!({ "library": "Nowhere", "name": "A", "bytes": "" }), "no library Nowhere"),
        ("photo", json!({ "library": PERSONAL, "name": "A", "bytes": "?" }), "Base64"),
        ("photo", json!({ "library": PERSONAL, "name": "A", "file": "raw", "bytes": "" }), "no photo A"),
        ("switches", json!({ "page_sizes": 1 }), "unknown field"),
        ("lose", json!({ "operation": "nothing" }), "no operation nothing"),
        ("stall", json!({ "operations": "validate" }), "unknown field"),
        ("move", json!({ "from": PERSONAL, "to": SHARED, "name": "A" }), "no photo A"),
    ] {
        let (status, answer) = tell(fake.control_url(), path, body).await;
        assert!(status == 400 && answer["error"].as_str().unwrap().contains(words), "{path}: {answer}");
    }
    fake.assert_no_complaints();
}

#[tokio::test]
async fn the_program_runs_until_its_input_closes() {
    let mut program =
        Command::new(env!("CARGO_BIN_EXE_fake-icloud")).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut out = BufReader::new(program.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let addresses: Value = serde_json::from_str(&line).unwrap();
    for name in ["auth", "setup", "home", "control"] {
        assert!(addresses[name].as_str().unwrap().starts_with("http://"), "{name}");
    }
    let control = addresses["control"].as_str().unwrap();
    assert_eq!(state(control).await["sessions"], 0);

    // A pending request must not keep the program running.
    tell(control, "stall", json!({ "operation": "validate" })).await;
    let waiting = Client::new().post(format!("{}/validate", addresses["setup"].as_str().unwrap())).body("null").send();
    let waiting = tokio::spawn(waiting);
    while state(control).await["counts"]["validate"].is_null() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop(program.stdin.take());
    let since = Instant::now();
    let ended = loop {
        if let Some(status) = program.try_wait().unwrap() {
            break status;
        }
        if since.elapsed() > Duration::from_secs(5) {
            program.kill().unwrap();
            panic!("it does not end");
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert!(ended.success());
    assert!(waiting.await.unwrap().is_err());
    let mut rest = String::new();
    out.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "", "one line and nothing else");
}
