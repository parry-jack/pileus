//! The second factor of accounts with security keys, which get no codes.
//!
//! The formats are ported from `security_key.rs` of [Fuji](https://github.com/muimidev/fuji), © 2026 inane.tools, under
//! the MIT licence. See `licenses/Fuji.txt`.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::error::{Error, Result};

/// The relying party of Apple Accounts.
const APPLE: &str = "apple.com";

/// The signature of a security key.
#[derive(Clone)]
pub struct SecurityKeyAssertion {
    credential_id: Vec<u8>,
    authenticator_data: Vec<u8>,
    signature: Vec<u8>,
    user_handle: Vec<u8>,
}

impl SecurityKeyAssertion {
    /// Creates an assertion from its three required parts, named as in WebAuthn.
    pub fn new(credential_id: Vec<u8>, authenticator_data: Vec<u8>, signature: Vec<u8>) -> Self {
        Self { credential_id, authenticator_data, signature, user_handle: Vec::new() }
    }

    /// The user handle, if the key returned one.
    #[must_use]
    pub fn user_handle(mut self, user_handle: Vec<u8>) -> Self {
        self.user_handle = user_handle;
        self
    }
}

impl fmt::Debug for SecurityKeyAssertion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecurityKeyAssertion").finish_non_exhaustive()
    }
}

/// What the key has to sign.
pub(super) struct Request {
    pub relying_party_id: String,
    pub credential_ids: Vec<Vec<u8>>,
    pub client_data: String,
    pub client_data_hash: [u8; 32],
    challenge: Vec<u8>,
}

impl Request {
    /// Reads Apple's answer about the second factor. `None` if it asks for a code. `origin` is that of the sign-in
    /// page.
    ///
    /// As in a browser, the relying party must match the origin. Otherwise a server could get a signature for another
    /// site.
    pub(super) fn from_factors(factors: &Value, origin: &str) -> Result<Option<Self>> {
        let Some(request) = Self::read(factors, origin) else { return Ok(None) };
        let host = Url::parse(origin).ok().and_then(|url| url.host_str().map(str::to_owned)).unwrap_or_default();
        let site = &request.relying_party_id;
        let is_above = site.contains('.') && host.ends_with(&format!(".{site}"));
        if site != APPLE && host != *site && !is_above {
            return Err(Error::unexpected("sign in", "the security key is requested for another site"));
        }
        Ok(Some(request))
    }

    fn read(factors: &Value, origin: &str) -> Option<Self> {
        let places = [&factors["direct"]["twoSV"]["fsaVerification"]["fsaChallenge"], &factors["fsaChallenge"]];
        let request = places.into_iter().find(|place| place["challenge"].is_string())?;
        let challenge = decode(&request["challenge"])?;
        // Exactly what a browser writes, since the key signs its hash.
        let client_data = format!(
            r#"{{"type":"webauthn.get","challenge":"{}","origin":"{origin}","crossOrigin":false}}"#,
            URL_SAFE_NO_PAD.encode(&challenge)
        );
        Some(Self {
            relying_party_id: request["rpId"].as_str().filter(|id| !id.is_empty()).unwrap_or(APPLE).into(),
            credential_ids: request["keyHandles"].as_array()?.iter().filter_map(decode).collect(),
            client_data_hash: Sha256::digest(&client_data).into(),
            client_data,
            challenge,
        })
    }

    pub(super) fn answer(&self, assertion: &SecurityKeyAssertion) -> Value {
        json!({
            "challenge": STANDARD_NO_PAD.encode(&self.challenge),
            "clientData": STANDARD.encode(&self.client_data),
            "signatureData": STANDARD.encode(&assertion.signature),
            "authenticatorData": STANDARD.encode(&assertion.authenticator_data),
            "userHandle": STANDARD_NO_PAD.encode(&assertion.user_handle),
            "credentialID": STANDARD_NO_PAD.encode(&assertion.credential_id),
            "rpId": self.relying_party_id,
        })
    }
}

/// Decodes Base64, with either alphabet, with or without padding.
fn decode(text: &Value) -> Option<Vec<u8>> {
    let text = text.as_str()?.trim().trim_end_matches('=').replace('-', "+").replace('_', "/");
    STANDARD_NO_PAD.decode(text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://idmsa.apple.com";

    #[test]
    fn a_key_signs_what_a_browser_would_ask_for() {
        let asked = json!({ "challenge": "AAEC/w==", "rpId": "apple.com", "keyHandles": ["q83v", "-_8"] });
        let nested = json!({ "direct": { "twoSV": { "fsaVerification": { "fsaChallenge": asked } } } });
        for factors in [nested, json!({ "fsaChallenge": asked })] {
            let request = Request::from_factors(&factors, ORIGIN).unwrap().unwrap();
            assert_eq!(request.relying_party_id, "apple.com");
            assert_eq!(request.credential_ids, [vec![0xab, 0xcd, 0xef], vec![0xfb, 0xff]]);
            let client_data = r#"{"type":"webauthn.get","challenge":"AAEC_w","origin":"https://idmsa.apple.com","crossOrigin":false}"#;
            assert_eq!(request.client_data, client_data);
            assert_eq!(request.client_data_hash, <[u8; 32]>::from(Sha256::digest(client_data)));

            let assertion = SecurityKeyAssertion::new(vec![0xfb, 0xff], vec![1, 2, 3], vec![0xfb, 0xff]);
            let body = request.answer(&assertion.user_handle(vec![1]));
            let sent = ["challenge", "signatureData", "authenticatorData", "credentialID", "userHandle", "rpId"];
            assert_eq!(sent.map(|name| &body[name]), ["AAEC/w", "+/8=", "AQID", "+/8", "AQ", "apple.com"]);
        }
    }

    #[test]
    fn no_request_without_a_challenge() {
        for factors in [
            json!(null),
            json!({ "direct": { "twoSV": {} } }),
            json!({ "fsaChallenge": { "challenge": "*", "keyHandles": [] } }),
            json!({ "fsaChallenge": { "challenge": "AAEC", "keyHandles": "none" } }),
        ] {
            assert!(Request::from_factors(&factors, ORIGIN).unwrap().is_none(), "{factors}");
        }
    }

    #[test]
    fn no_signature_for_another_site() {
        let is_allowed = |site: &str, origin: &str| {
            let asked = json!({ "challenge": "AAEC", "rpId": site, "keyHandles": [] });
            Request::from_factors(&json!({ "fsaChallenge": asked }), origin).is_ok()
        };
        for site in ["apple.com", "idmsa.apple.com", ""] {
            assert!(is_allowed(site, ORIGIN), "{site}");
        }
        for site in ["bank.example", "com", "pple.com", "x.apple.com", "Apple.com", "."] {
            assert!(!is_allowed(site, ORIGIN), "{site}");
        }
        assert!(is_allowed("apple.com.cn", "https://idmsa.apple.com.cn"));
        assert!(!is_allowed("bank.example", "nonsense"));
    }

    /// The signature must not show in `Debug`.
    #[test]
    fn debug_shows_nothing() {
        let assertion = SecurityKeyAssertion::new(vec![201], vec![202], vec![203]).user_handle(vec![204]);
        assert_eq!(format!("{assertion:?}"), "SecurityKeyAssertion { .. }");
    }
}
