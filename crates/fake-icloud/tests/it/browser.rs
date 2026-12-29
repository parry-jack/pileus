//! A well-behaved client with its own implementation of the password proof. Tests can make it misbehave.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use fake_icloud::{APPLE_ACCOUNT, CODE, FakeICloud, PASSWORD};
use num_bigint::BigUint;
use reqwest::header::HeaderMap;
use reqwest::{Client, Method, Response};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(crate) fn hash(parts: &[&[u8]]) -> Vec<u8> {
    parts.iter().fold(Sha256::new(), |hash, part| hash.chain_update(part)).finalize().to_vec()
}

/// Taken from the server's source, whose own test verifies the value.
fn prime() -> BigUint {
    let source = include_str!("../../src/srp.rs");
    let digits: String = source.lines().filter_map(|l| l.trim().strip_prefix('"')?.strip_suffix("\",")).collect();
    BigUint::parse_bytes(digits.as_bytes(), 16).unwrap()
}

pub(crate) struct Answer {
    pub(crate) status: u16,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Vec<u8>,
}

impl Answer {
    async fn of(response: Response) -> Self {
        let (status, headers) = (response.status().as_u16(), response.headers().clone());
        Self { status, headers, body: response.bytes().await.unwrap().to_vec() }
    }

    pub(crate) fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_default()
    }

    pub(crate) fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name).map(|value| value.to_str().unwrap().to_owned())
    }
}

#[derive(Clone)]
pub(crate) struct Browser {
    pub(crate) http: Client,
    pub(crate) fake: FakeICloud,
    pub(crate) scnt: Option<String>,
    pub(crate) session: Option<String>,
    pub(crate) token: String,
    pub(crate) trust: Option<String>,
    pub(crate) cookie: Option<String>,
    pub(crate) services: Value,
}

impl Browser {
    pub(crate) fn new(fake: &FakeICloud) -> Self {
        Self {
            http: Client::new(),
            fake: fake.clone(),
            scnt: None,
            session: None,
            token: String::new(),
            trust: None,
            cookie: None,
            services: Value::Null,
        }
    }

    pub(crate) async fn signed_in(fake: &FakeICloud) -> Self {
        let mut browser = Self::new(fake);
        assert_eq!(browser.password(PASSWORD).await.status, 409);
        let code = json!({ "securityCode": { "code": CODE } });
        assert_eq!(browser.auth(Method::POST, "/verify/trusteddevice/securitycode", code).await.status, 204);
        assert_eq!(browser.auth(Method::GET, "/2sv/trust", Value::Null).await.status, 204);
        assert_eq!(browser.log_in().await.status, 200);
        browser
    }

    pub(crate) async fn auth(&mut self, method: Method, path: &str, body: Value) -> Answer {
        let auth = self.fake.auth_url();
        let page = if path.starts_with("/signin/") { auth.trim_end_matches("/auth") } else { self.fake.home_url() };
        let mut request = self
            .http
            .request(method, format!("{auth}{path}"))
            .header("X-Apple-Widget-Key", "d".repeat(64))
            .header("X-Apple-OAuth-Client-Id", "d".repeat(64))
            .header("X-Apple-OAuth-Client-Type", "firstPartyAuth")
            .header("X-Apple-OAuth-Redirect-URI", self.fake.home_url())
            .header("X-Apple-OAuth-Response-Mode", "web_message")
            .header("X-Apple-OAuth-Response-Type", "code")
            .header("X-Apple-OAuth-State", "auth-1")
            .header("X-Apple-Frame-Id", "auth-1")
            .header("Origin", page)
            .header("Referer", format!("{page}/"));
        for (name, value) in [("scnt", &self.scnt), ("X-Apple-ID-Session-Id", &self.session)] {
            if let Some(value) = value {
                request = request.header(name, value);
            }
        }
        if !body.is_null() {
            request = request.body(body.to_string());
        }
        let answer = Answer::of(request.send().await.unwrap()).await;
        self.scnt = answer.header("scnt").or(self.scnt.take());
        self.session = answer.header("X-Apple-ID-Session-Id").or(self.session.take());
        self.trust = answer.header("X-Apple-TwoSV-Trust-Token").or(self.trust.take());
        self.token = answer.header("X-Apple-Session-Token").unwrap_or(std::mem::take(&mut self.token));
        answer
    }

    /// A complete sign-in up to the response to the password.
    pub(crate) async fn password(&mut self, password: &str) -> Answer {
        (self.scnt, self.session) = (None, None);
        let (n, g) = (prime(), BigUint::from(2u8));
        let padded = |x: &BigUint| [vec![0; 256 - x.to_bytes_be().len()], x.to_bytes_be()].concat();
        let secret = BigUint::from_bytes_be(&[5; 32]);
        let public = g.modpow(&secret, &n);
        let begin = json!({
            "a": BASE64.encode(public.to_bytes_be()), "accountName": APPLE_ACCOUNT, "protocols": ["s2k", "s2k_fo"],
        });
        let mut init = self.auth(Method::POST, "/signin/init", begin.clone()).await;
        if init.status == 400 && init.json().to_string().contains("-900007") {
            init = self.auth(Method::POST, "/signin/init", begin).await;
        }
        assert_eq!(init.status, 200);
        let init = init.json();
        let bytes = |name: &str| BASE64.decode(init[name].as_str().unwrap()).unwrap();
        let (salt, theirs) = (bytes("salt"), BigUint::from_bytes_be(&bytes("b")));
        let rounds = u32::try_from(init["iteration"].as_u64().unwrap()).unwrap();
        let mut digest = hash(&[password.as_bytes()]);
        if init["protocol"] == "s2k_fo" {
            digest = digest.iter().map(|b| format!("{b:02x}")).collect::<String>().into_bytes();
        }
        let key = pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(&digest, &salt, rounds);
        let number = |parts: &[&[u8]]| BigUint::from_bytes_be(&hash(parts));
        let x = number(&[&salt, &hash(&[b":", &key])]);
        let k = number(&[&n.to_bytes_be(), &padded(&g)]);
        let u = number(&[&padded(&public), &padded(&theirs)]);
        let base = (&theirs + &n - (k * g.modpow(&x, &n)) % &n) % &n;
        let shared = hash(&[&base.modpow(&(secret + u * x), &n).to_bytes_be()]);
        let group: Vec<u8> = hash(&[&n.to_bytes_be()]).iter().zip(hash(&[&padded(&g)])).map(|(a, b)| a ^ b).collect();
        let (ours, theirs) = (public.to_bytes_be(), theirs.to_bytes_be());
        let m1 = hash(&[&group, &hash(&[APPLE_ACCOUNT.as_bytes()]), &salt, &ours, &theirs, &shared]);
        let m2 = hash(&[&ours, &m1, &shared]);
        let complete = json!({
            "accountName": APPLE_ACCOUNT, "c": init["c"], "m1": BASE64.encode(&m1), "m2": BASE64.encode(m2),
            "rememberMe": true, "trustTokens": self.trust.iter().collect::<Vec<_>>(),
        });
        self.auth(Method::POST, "/signin/complete?isRememberMeEnabled=true", complete).await
    }

    pub(crate) async fn setup(&self, path: &str, body: &Value) -> Answer {
        let url = format!("{}/{path}", self.fake.setup_url());
        self.page(Method::POST, &url, body.to_string().into_bytes()).await
    }

    pub(crate) async fn log_in(&mut self) -> Answer {
        let body = json!({ "dsWebAuthToken": self.token, "trustToken": self.trust.clone().unwrap_or_default() });
        let answer = self.setup("accountLogin", &body).await;
        if let Some(cookie) = answer.headers.get("set-cookie") {
            self.cookie = cookie.to_str().unwrap().split(';').next().map(str::to_owned);
            self.services = answer.json()["webservices"].take();
        }
        answer
    }

    /// A request with the headers of a browser and the session cookie.
    pub(crate) async fn page(&self, method: Method, url: &str, body: Vec<u8>) -> Answer {
        let home = self.fake.home_url();
        let mut request = self.http.request(method, url).header("Origin", home).header("Referer", format!("{home}/"));
        if let Some(cookie) = &self.cookie {
            request = request.header("Cookie", cookie);
        }
        Answer::of(request.body(body).send().await.unwrap()).await
    }

    /// A request to a service of the account, such as `photosupload/putAsset` or `private/records/lookup`.
    pub(crate) async fn ask(&self, path: &str, body: &Value) -> Answer {
        let (service, path) = match path.split_once('/').unwrap() {
            ("private" | "shared", _) => {
                ("ckdatabasews", format!("database/1/com.apple.photos.cloud/production/{path}"))
            }
            (service, _) => (service, path.to_owned()),
        };
        let method = if path.ends_with("zones/list") { Method::GET } else { Method::POST };
        let url = format!("{}/{path}?dsid=42", self.services[service]["url"].as_str().unwrap());
        self.page(method, &url, body.to_string().into_bytes()).await
    }

    pub(crate) async fn zone(&self, database: &str, name: &str) -> Value {
        let zones = self.ask(&format!("{database}/zones/list"), &Value::Null).await.json();
        let zones = zones["zones"].as_array().unwrap().iter();
        zones.map(|zone| zone["zoneID"].clone()).find(|zone| zone["zoneName"] == name).unwrap()
    }

    pub(crate) async fn lookup(&self, zone: &Value, names: &[&str]) -> Vec<Value> {
        let records: Vec<_> = names.iter().map(|name| json!({ "recordName": name })).collect();
        let answer = self.ask("private/records/lookup", &json!({ "zoneID": zone, "records": records })).await;
        assert_eq!(answer.status, 200, "{}", answer.json());
        answer.json()["records"].as_array().unwrap().clone()
    }

    /// Changes fields of records, using their current change tags.
    pub(crate) async fn modify(&self, zone: &Value, names: &[&str], fields: Value, atomic: bool) -> Vec<Value> {
        let mut operations = Vec::new();
        for record in self.lookup(zone, names).await {
            let record = json!({
                "recordName": record["recordName"], "recordType": record["recordType"].as_str().unwrap_or("CPLAsset"),
                "recordChangeTag": record["recordChangeTag"].as_str().unwrap_or("none"), "fields": fields,
            });
            operations.push(json!({ "operationType": "update", "record": record }));
        }
        let body = json!({ "zoneID": zone, "operations": operations, "atomic": atomic });
        let answer = self.ask("private/records/modify", &body).await.json();
        answer["records"].as_array().unwrap_or_else(|| panic!("{answer}")).clone()
    }

    /// Uploads a file and returns the receipt.
    pub(crate) async fn send(&self, url: &str, bytes: &[u8]) -> Value {
        self.page(Method::POST, url, bytes.to_vec()).await.json()["singleFile"].take()
    }

    /// Uploads a new photo and returns the response of `putAsset`.
    pub(crate) async fn upload(&self, name: &str, bytes: &[u8]) -> Value {
        let body = json!({ "zoneName": "PrimarySync", "assets": { "key": bytes.len() } });
        let urls = self.ask("photosupload/createUploadUrl", &body).await.json();
        let receipt = self.send(urls["uploadUrls"]["key"].as_str().unwrap(), bytes).await;
        self.put_asset(name, &receipt).await
    }

    pub(crate) async fn put_asset(&self, name: &str, receipt: &Value) -> Value {
        let body = json!({
            "zoneName": "PrimarySync", "localTimeZoneId": "Asia/Kolkata", "importGroup": "key",
            "files": [{
                "fileName": name, "lastModDate": 1_780_000_000_000_i64, "timeZoneOffset": -330,
                "singleFileUploadRequest": receipt,
            }],
        });
        let answer = self.ask("photosupload/putAsset", &body).await.json();
        answer.get(0).cloned().unwrap_or(answer)
    }

    pub(crate) async fn move_photos(&self, from: &Value, to: &Value, names: &[&str]) -> Value {
        let operations: Vec<_> = names
            .iter()
            .flat_map(|name| [format!("m-{name}"), (*name).to_owned()])
            .map(|name| json!({ "originRecordId": name }))
            .collect();
        let body = json!({ "originZoneId": from, "destinationZoneId": to, "operations": operations });
        self.ask("sharedlibrary/move", &body).await.json()
    }

    /// One page of changes: the record names and whether they were removed, the next token, and whether there is more.
    pub(crate) async fn changes(&self, zone: &Value, since: Option<&str>) -> (Vec<(String, bool)>, String, bool) {
        let mut asked = json!({ "zoneID": zone, "desiredRecordTypes": ["CPLMaster", "CPLAsset"] });
        if let Some(since) = since {
            asked["syncToken"] = json!(since);
        }
        let answer = self.ask("private/changes/zone", &json!({ "zones": [asked] })).await;
        assert_eq!(answer.status, 200, "{}", answer.json());
        let page = answer.json()["zones"][0].take();
        let records = page["records"].as_array().unwrap().iter();
        let records = records.map(|r| (r["recordName"].as_str().unwrap().to_owned(), r["deleted"] == true)).collect();
        (records, page["syncToken"].as_str().unwrap().to_owned(), page["moreComing"] == true)
    }
}
