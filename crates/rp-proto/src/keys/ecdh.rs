//! secp256k1 ECDH for the stream-connection handshake (BIG/BANG), sans-IO.
//!
//! Spec: `docs/protocol/session.md` section 5.4.
//! No RNG here: the caller supplies 32 random bytes for the private key.

use hmac::{Hmac, KeyInit, Mac};
use k256::elliptic_curve::sec1::ToSec1Point;
use k256::{PublicKey, SecretKey};
use sha2::Sha256;

pub const PUBLIC_KEY_SIZE: usize = 65;
pub const SECRET_SIZE: usize = 32;
pub const SIG_SIZE: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EcdhError {
    /// The 32 private-key bytes are zero or not below the curve order; draw new randomness.
    InvalidPrivateKey,
    /// The remote public key is not a valid secp256k1 point.
    InvalidPublicKey,
}

impl std::fmt::Display for EcdhError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            EcdhError::InvalidPrivateKey => "ecdh: invalid private key bytes",
            EcdhError::InvalidPublicKey => "ecdh: invalid remote public key",
        })
    }
}

impl std::error::Error for EcdhError {}

/// `HMAC-SHA256(handshake_key, pub_key)`: the signature sent with a public key.
pub fn sign_pub_key(handshake_key: &[u8; 16], pub_key: &[u8]) -> [u8; SIG_SIZE] {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(handshake_key).expect("HMAC accepts any key size");
    mac.update(pub_key);
    mac.finalize().into_bytes().into()
}

/// Constant-time check of a remote signature. The reference never verifies it (spec 5.4).
pub fn verify_pub_key_sig(handshake_key: &[u8; 16], pub_key: &[u8], sig: &[u8]) -> bool {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(handshake_key).expect("HMAC accepts any key size");
    mac.update(pub_key);
    mac.verify_slice(sig).is_ok()
}

/// Local key pair.
#[derive(Clone)]
pub struct Ecdh {
    secret: SecretKey,
    public: [u8; PUBLIC_KEY_SIZE],
}

impl std::fmt::Debug for Ecdh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ecdh").finish_non_exhaustive()
    }
}

impl Ecdh {
    /// Key pair from 32 big-endian private-key bytes (fresh CSPRNG output for a session; fixed
    /// bytes for tests).
    pub fn from_private_bytes(private_key: &[u8; 32]) -> Result<Self, EcdhError> {
        let secret = SecretKey::from_slice(private_key).map_err(|_| EcdhError::InvalidPrivateKey)?;
        let point = secret.public_key().to_sec1_point(false);
        let public = point
            .as_bytes()
            .try_into()
            .map_err(|_| EcdhError::InvalidPrivateKey)?;
        Ok(Self { secret, public })
    }

    /// Uncompressed SEC1 public key, `04 || X || Y`.
    pub fn public_key(&self) -> &[u8; PUBLIC_KEY_SIZE] {
        &self.public
    }

    /// Signature of the public key: `HMAC-SHA256(handshake_key, public_key)`.
    pub fn public_key_sig(&self, handshake_key: &[u8; 16]) -> [u8; SIG_SIZE] {
        sign_pub_key(handshake_key, &self.public)
    }

    /// Raw x-coordinate of the shared point, 32 bytes, no KDF.
    pub fn derive_secret(&self, remote_pub_key: &[u8]) -> Result<[u8; SECRET_SIZE], EcdhError> {
        let remote = PublicKey::from_sec1_bytes(remote_pub_key).map_err(|_| EcdhError::InvalidPublicKey)?;
        let shared = k256::ecdh::diffie_hellman(self.secret.to_nonzero_scalar(), remote.as_affine());
        Ok((*shared.raw_secret_bytes()).into())
    }
}

#[cfg(test)]
mod tests {
    //! Test vectors, hex copied exactly.
    use super::*;

    fn h(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn ecdh_vector() {
        let handshake_key: [u8; 16] = h("fc5d4ba03a353abb6a7fac791b17bb34").try_into().unwrap();
        let local_private: [u8; 32] = h("16e75dcbda9855fb6befdd8aa5f16e7f46fde1d2279703601872d84b1538d900")
            .try_into()
            .unwrap();
        let local_public = h("04f40af135a4889436cee52b5c73a33ec5ad0be0952f57f4f0ed0c80b0beda7c
            a643789393a5947e9faa3f6795c9aa09a96325dfe850bfc3f1db62a50abfb0ff f7");
        let local_sig = h("99b5cbb537180bfc55da437f4476a817c937fe561b8abe0c4112ab71f5a68d29");
        let remote_public = h("04dfef08bba856f2b44b8a0e4f44203f8e493feed43ce93afe5c64677720157c
            5910156794ae5f024aad0ccefa14150aabee080b141276ea3ec0d565f46877a3 ca");
        let remote_sig = h("13c589e23b728524a99f968003a181305968f1bbb64dc4a76ccef6794ceb2d98");
        let secret = h("b81c6146e749738c9630ca13ff71e59b3bf94198d467a5a2bc7804928143ec1d");

        let e = Ecdh::from_private_bytes(&local_private).unwrap();
        assert_eq!(e.public_key().to_vec(), local_public);
        assert_eq!(e.public_key_sig(&handshake_key).to_vec(), local_sig);
        assert_eq!(e.derive_secret(&remote_public).unwrap().to_vec(), secret);
        // Not part of the vectors; observed relation (spec 5.4).
        assert!(verify_pub_key_sig(&handshake_key, &remote_public, &remote_sig));
        assert!(!verify_pub_key_sig(&handshake_key, &local_public, &remote_sig));
    }

    #[test]
    fn rejects_bad_inputs() {
        assert_eq!(Ecdh::from_private_bytes(&[0; 32]).unwrap_err(), EcdhError::InvalidPrivateKey);
        assert_eq!(Ecdh::from_private_bytes(&[0xff; 32]).unwrap_err(), EcdhError::InvalidPrivateKey);
        let e = Ecdh::from_private_bytes(&[1; 32]).unwrap();
        let mut bad = *e.public_key();
        bad[64] ^= 1;
        assert_eq!(e.derive_secret(&bad).unwrap_err(), EcdhError::InvalidPublicKey);
    }
}
