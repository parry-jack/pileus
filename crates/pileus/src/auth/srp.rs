//! SRP-6a as Apple uses it: the 2048-bit group of RFC 5054 with SHA-256, and a private key without the account name.
//!
//! Ported from `srp.rs` of [Fuji](https://github.com/muimidev/fuji), © 2026 inane.tools, under the MIT licence. See
//! `licenses/Fuji.txt`.

use std::io;
use std::sync::LazyLock;

use crypto_bigint::modular::{FixedMontyForm, FixedMontyParams};
use crypto_bigint::{Odd, U256, U2048};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// The prime `N` of the group.
const PRIME: Odd<U2048> = Odd::<U2048>::from_be_hex(
    "AC6BDB41324A9A9BF166DE5E1389582FAF72B6651987EE07FC3192943DB56050\
     A37329CBB4A099ED8193E0757767A13DD52312AB4B03310DCD7F48A9DA04FD50\
     E8083969EDB767B0CF6095179A163AB3661A05FBD5FAAAE82918A9962F0B93B8\
     55F97993EC975EEAA80D740ADBF4FF747359D041D5C33EA71D281E446B14773B\
     CA97B43A23FB801676BD207A436C6481F1D2B9078717461A5B9D32E688F87748\
     544523B524B0D57D5EA77A2775D2ECFA032CFBDBF52FB3786160279004E57AE6\
     AF874E7303CE53299CCC041C7BC308D82A5698F3A8D0C38271AE35F8E9DBFBB6\
     94B5C803D89F7AE435DE236D525F54759B65E372FCD68EF20FA7111F9E4AFF73",
);
const PRIME_LENGTH: usize = 256;

/// A number of the group. Calculations take constant time, and nothing is stored on the heap.
type Element = FixedMontyForm<{ U2048::LIMBS }>;

static GROUP: LazyLock<FixedMontyParams<{ U2048::LIMBS }>> = LazyLock::new(|| FixedMontyParams::new(PRIME));

/// Apple's answer to `signin/init`.
pub(super) struct Challenge {
    pub protocol: String,
    pub salt: Vec<u8>,
    pub iterations: u32,
    /// `B`
    pub server_public: Vec<u8>,
}

impl Challenge {
    /// How the password is hashed first. `None` for an unknown protocol.
    fn derive_key(&self, password: &str) -> Option<Zeroizing<[u8; 32]>> {
        let digest = Zeroizing::new(<[u8; 32]>::from(Sha256::digest(password)));
        let input = match self.protocol.as_str() {
            "s2k" => Zeroizing::new(digest.to_vec()),
            "s2k_fo" => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let digits = digest.iter().flat_map(|byte| [byte >> 4, byte & 15]);
                Zeroizing::new(digits.map(|digit| HEX[usize::from(digit)]).collect())
            }
            _ => return None,
        };
        let mut key = Zeroizing::new([0; 32]);
        pbkdf2::pbkdf2_hmac::<Sha256>(&input, &self.salt, self.iterations, key.as_mut_slice());
        Some(key)
    }
}

pub(super) struct Proof {
    /// `M1`, the proof of the client.
    pub client: [u8; 32],
    /// `M2`, the proof of the server. The web page sends both.
    pub server: [u8; 32],
}

/// The client side of one sign-in.
pub(super) struct SrpClient {
    /// `a`
    secret: Zeroizing<U256>,
    /// `A`
    public: [u8; PRIME_LENGTH],
}

impl SrpClient {
    /// # Errors
    ///
    /// If the system has no random numbers.
    pub(super) fn new() -> io::Result<Self> {
        loop {
            let mut secret = Zeroizing::new([0; 32]);
            getrandom::fill(secret.as_mut_slice()).map_err(io::Error::other)?;
            let client = Self::with_secret(&secret);
            // Implementations differ in how they hash an `A` with leading zero bytes, and Apple's way is unknown. So
            // pick an `A` without them.
            if client.public[0] != 0 {
                return Ok(client);
            }
        }
    }

    fn with_secret(secret: &[u8; 32]) -> Self {
        let secret = Zeroizing::new(U256::from_be_slice(secret));
        let public = to_bytes(&generator().pow(&secret));
        Self { secret, public }
    }

    pub(super) fn public(&self) -> &[u8] {
        &self.public
    }

    /// Returns `None` for an unknown protocol or an invalid number.
    pub(super) fn prove(&self, account: &str, password: &str, challenge: &Challenge) -> Option<Proof> {
        let server_public = without_zeros(&challenge.server_public);
        let padded_server_public = padded(server_public)?;
        let server_number = U2048::from_be_slice(&padded_server_public);
        let u = to_number(&hash(&[&self.public, &padded_server_public]));
        if server_number == U2048::ZERO || server_number >= *PRIME.as_ref() || u == U256::ZERO {
            return None;
        }
        let key = challenge.derive_key(password)?;
        let inner = Zeroizing::new(hash(&[b":", key.as_slice()]));
        let private = Zeroizing::new(to_number(&Zeroizing::new(hash(&[&challenge.salt, inner.as_slice()]))));
        let prime = PRIME.as_ref().to_be_bytes();
        let padded_generator = to_bytes(&generator());
        let multiplier = to_number(&hash(&[prime.as_ref(), &padded_generator]));

        // S = (B - k * g^x) ^ (a + u * x), calculated in parts so that the secret exponent never exists as one number.
        let verifier = Zeroizing::new(generator().pow(&private));
        let masked = Zeroizing::new(element(&multiplier.resize()).mul(&verifier));
        let base = Zeroizing::new(element(&server_number).sub(&masked));
        let (one, other) = (Zeroizing::new(base.pow(&self.secret)), Zeroizing::new(base.pow(&u).pow(&private)));
        let shared = Zeroizing::new(to_bytes(&Zeroizing::new(one.mul(&other))));
        let session_key = Zeroizing::new(hash(&[without_zeros(shared.as_slice())]));

        let mut group = hash(&[prime.as_ref()]);
        for (byte, other) in group.iter_mut().zip(hash(&[&padded_generator])) {
            *byte ^= other;
        }
        let client = hash(&[
            &group,
            &hash(&[account.as_bytes()]),
            &challenge.salt,
            &self.public,
            server_public,
            session_key.as_slice(),
        ]);
        let server = hash(&[&self.public, &client, session_key.as_slice()]);
        Some(Proof { client, server })
    }
}

/// `g`
fn generator() -> Element {
    element(&U2048::from_u8(2))
}

fn element(number: &U2048) -> Element {
    Element::new(number, &GROUP)
}

/// Pads a number with leading zeros to the length of the prime.
fn to_bytes(element: &Element) -> [u8; PRIME_LENGTH] {
    let mut bytes = [0; PRIME_LENGTH];
    bytes.copy_from_slice(element.retrieve().to_be_bytes().as_ref());
    bytes
}

/// Pads bytes with leading zeros to the length of the prime. `None` if they are longer.
fn padded(bytes: &[u8]) -> Option<[u8; PRIME_LENGTH]> {
    let mut out = [0; PRIME_LENGTH];
    out[PRIME_LENGTH.checked_sub(bytes.len())?..].copy_from_slice(bytes);
    Some(out)
}

/// A number without leading zeros, as the proof hashes some of them.
fn without_zeros(bytes: &[u8]) -> &[u8] {
    let zeros = bytes.iter().take_while(|byte| **byte == 0).count();
    &bytes[zeros..]
}

fn to_number(hash: &[u8; 32]) -> U256 {
    U256::from_be_slice(hash)
}

fn hash(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test vectors, calculated with `srp` 1.0.22 for Python, which pyicloud and icloudpd use.
    const SERVER_PUBLIC: &str = "\
        857798528737143fc7a4baeef89cb0a406a1629a46bb4447ea895f6b75954b54a0f38b586ecc75ab5022251cbe387d38\
        f37c11d07806bc21fea7fad3e4727481eb558ae55afe8d869bd0b0db672bc34f52578dba806a2fc7f29d91c652a1a22d\
        ccea294a6a1cb3e7ddda2c46619932263012722de0628c0bbe8019767f231a630dfca8727464907bd35c45e7d3cc6868\
        dffcd060a805bca12a0a43214861ef1bc475ee612dca40000d94ec6ff0ea00655d87b4fa8f41122f8bfbaa0df1cbcb92\
        1327534cbe18b9d2bfadcb7a3748262f2c04694f7e63286d61afb45167acb90dd2889427be2094d119dd62075e1a676c\
        7351aaa8ba5de21d9f0ab4c46c8b935d";

    fn challenge(protocol: &str) -> Challenge {
        Challenge {
            protocol: protocol.into(),
            salt: (1..=16).collect(),
            iterations: 1000,
            server_public: U2048::from_be_hex(SERVER_PUBLIC).to_be_bytes().as_ref().to_vec(),
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn it_agrees_with_another_implementation() {
        let key = |protocol| challenge(protocol).derive_key("correct horse").map(|key| hex(key.as_slice()));
        assert_eq!(key("s2k").unwrap(), "8eb85b01537ce5bfff9ff7277ef4582c0958fd373a1ee0f4aeb4565b41345706");
        assert_eq!(key("s2k_fo").unwrap(), "46af80d733f13e891cd1c5de16509b67125ee8a5e8d46d941ad1653be846b08e");
        assert_eq!(key("s3k"), None);

        let client = SrpClient::with_secret(&[7; 32]);
        let public = hex(&hash(&[client.public()]));
        assert_eq!(public, "caaf0851928da62bb9dcb55e04ade43c6e8b64b770de5f33b2996024a76a2136");
        let proof = client.prove("someone@example.com", "correct horse", &challenge("s2k")).unwrap();
        assert_eq!(hex(&proof.client), "8975630d0f8f273ec9b43fdf25f223eee11ee9861bf11d3dc9204d6373058d5c");
        assert_eq!(hex(&proof.server), "4140c2c45b2816433e219700f82ccb278417686a4aa5f5cdbf84c8f305e95c5a");
    }

    #[test]
    fn nonsense_proves_nothing() {
        let client = SrpClient::new().unwrap();
        let prove = |server_public: Vec<u8>| client.prove("x", "y", &Challenge { server_public, ..challenge("s2k") });
        assert!(prove(vec![]).is_none());
        assert!(prove(vec![0]).is_none());
        assert!(prove(PRIME.as_ref().to_be_bytes().as_ref().to_vec()).is_none());
        assert!(prove(vec![0xff; 256]).is_none(), "larger than the prime");
        assert!(prove(vec![0xff; 5000]).is_none());
        assert!(prove([vec![0; 5000], vec![7; 256]].concat()).is_some(), "leading zeros");
        assert!(client.prove("x", "y", &challenge("s3k")).is_none());
    }

    #[test]
    fn each_sign_in_has_its_own_number_of_full_length() {
        let publics: Vec<_> = (0..8).map(|_| SrpClient::new().unwrap().public).collect();
        assert!(publics.iter().all(|public| public[0] != 0));
        assert_ne!(publics[0], publics[1]);
    }
}
