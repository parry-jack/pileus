//! Apple's side of SRP-6a, the password proof: the 2048-bit group of RFC 5054, SHA-256, and a private key that doesn't
//! include the account name.
//!
//! This is independent of the client's implementation, so that a shared mistake can't go unnoticed.

use num_bigint::BigUint;
use sha2::{Digest, Sha256};

use crate::{APPLE_ACCOUNT, PASSWORD};

/// The 2048-bit group in appendix A of RFC 5054.
const PRIME: [&str; 7] = [
    "AC6BDB41324A9A9BF166DE5E1389582FAF72B6651987EE07FC3192943DB56050A37329CBB4A099ED",
    "8193E0757767A13DD52312AB4B03310DCD7F48A9DA04FD50E8083969EDB767B0CF6095179A163AB3",
    "661A05FBD5FAAAE82918A9962F0B93B855F97993EC975EEAA80D740ADBF4FF747359D041D5C33EA7",
    "1D281E446B14773BCA97B43A23FB801676BD207A436C6481F1D2B9078717461A5B9D32E688F87748",
    "544523B524B0D57D5EA77A2775D2ECFA032CFBDBF52FB3786160279004E57AE6AF874E7303CE5329",
    "9CCC041C7BC308D82A5698F3A8D0C38271AE35F8E9DBFBB694B5C803D89F7AE435DE236D525F5475",
    "9B65E372FCD68EF20FA7111F9E4AFF73",
];
const LENGTH: usize = 256;

/// The leading zero tests that clients keep it.
pub(crate) const SALT: &[u8] = b"\0fifteen bytes..";
/// Apple uses far more. A low number keeps tests fast.
pub(crate) const ROUNDS: u32 = 1000;
/// Constant, since nothing needs protection here.
const SECRET: [u8; 32] = [9; 32];

pub(crate) fn hash(parts: &[&[u8]]) -> Vec<u8> {
    parts.iter().fold(Sha256::new(), |hash, part| hash.chain_update(part)).finalize().to_vec()
}

fn number(parts: &[&[u8]]) -> BigUint {
    BigUint::from_bytes_be(&hash(parts))
}

fn prime() -> BigUint {
    BigUint::parse_bytes(PRIME.concat().as_bytes(), 16).expect("the digits of a number")
}

fn padded(number: &BigUint) -> Vec<u8> {
    let bytes = number.to_bytes_be();
    [vec![0; LENGTH.saturating_sub(bytes.len())], bytes].concat()
}

/// Apple's verifier and secret value.
struct Server {
    verifier: BigUint,
    public: BigUint,
}

/// `hex`: hash the password's digest as hexadecimal text (protocol `s2k_fo`).
fn server(hex: bool) -> Server {
    let (n, g) = (prime(), BigUint::from(2u8));
    let digest = hash(&[PASSWORD.as_bytes()]);
    let digest = if hex { digest.iter().map(|b| format!("{b:02x}")).collect::<String>().into_bytes() } else { digest };
    let key = pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(&digest, SALT, ROUNDS);
    let verifier = g.modpow(&number(&[SALT, &hash(&[b":", &key])]), &n);
    let k = number(&[&n.to_bytes_be(), &padded(&g)]);
    let public = (k * &verifier + g.modpow(&BigUint::from_bytes_be(&SECRET), &n)) % &n;
    Server { verifier, public }
}

/// The public value for the client.
pub(crate) fn public(hex: bool) -> Vec<u8> {
    server(hex).public.to_bytes_be()
}

/// The expected proofs of the client and of Apple, for the client's public value. None for an invalid value, which
/// would allow a proof without the password.
pub(crate) fn proofs(hex: bool, sent: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let (n, sent) = (prime(), BigUint::from_bytes_be(sent));
    if &sent % &n == BigUint::ZERO {
        return None;
    }
    let Server { verifier, public } = server(hex);
    let u = number(&[&padded(&sent), &padded(&public)]);
    let shared = (&sent * verifier.modpow(&u, &n) % &n).modpow(&BigUint::from_bytes_be(&SECRET), &n);
    let key = hash(&[&shared.to_bytes_be()]);
    let generator = hash(&[&padded(&BigUint::from(2u8))]);
    let group: Vec<u8> = hash(&[&n.to_bytes_be()]).iter().zip(generator).map(|(a, b)| a ^ b).collect();
    let (sent, account) = (sent.to_bytes_be(), hash(&[APPLE_ACCOUNT.as_bytes()]));
    let clients = hash(&[&group, &account, SALT, &sent, &public.to_bytes_be(), &key]);
    let apples = hash(&[&sent, &clients, &key]);
    Some((clients, apples))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Matches Python's `srp` 1.0.22, which pyicloud and icloudpd use.
    #[test]
    fn the_group_is_the_right_one() {
        assert_eq!(prime().bits(), 2048);
        let public = BigUint::from(2u8).modpow(&BigUint::from_bytes_be(&[7; 32]), &prime());
        let hex: String = hash(&[&public.to_bytes_be()]).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "caaf0851928da62bb9dcb55e04ade43c6e8b64b770de5f33b2996024a76a2136");
    }

    #[test]
    fn a_zero_proves_nothing() {
        assert!(proofs(false, &[0]).is_none());
        assert!(proofs(false, &prime().to_bytes_be()).is_none());
    }
}
