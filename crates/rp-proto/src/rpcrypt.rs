//! Remote Play "rpcrypt": key derivation (bright/ambassador), IV derivation and AES-128-CFB128.
//!
//! Constant tables live in [`crate::rpcrypt_tables`].
//! Spec: `docs/protocol/regist.md` section 2.

use crate::rpcrypt_tables::*;
use crate::target::Target;
use aes::Aes128;
use aes::cipher::KeyIvInit;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

pub const KEY_SIZE: usize = 16;
pub type Key = [u8; KEY_SIZE];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RpCryptError {
    /// Target or table offset not valid for this derivation.
    InvalidData,
}

impl std::fmt::Display for RpCryptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("rpcrypt: invalid target or key offset")
    }
}

impl std::error::Error for RpCryptError {}

/// Crypt state: target, bright and ambassador keys.
#[derive(Clone, PartialEq, Eq)]
pub struct RpCrypt {
    target: Target,
    bright: Key,
    ambassador: Key,
}

impl std::fmt::Debug for RpCrypt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpCrypt")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

/// `bright_ambassador_ps4_pre10`. Returns `(bright, ambassador)`.
fn bright_ambassador_ps4_pre10(nonce: &Key, morning: &Key) -> (Key, Key) {
    let mut bright = [0u8; KEY_SIZE];
    let mut ambassador = [0u8; KEY_SIZE];
    for i in 0..KEY_SIZE {
        ambassador[i] = nonce[i].wrapping_sub(i as u8).wrapping_sub(0x27) ^ ECHO_A[i];
    }
    for i in 0..KEY_SIZE {
        bright[i] = morning[i].wrapping_sub(i as u8).wrapping_add(0x34) ^ ECHO_B[i] ^ nonce[i];
    }
    (bright, ambassador)
}

/// `bright_ambassador`. Returns `(bright, ambassador)`.
fn bright_ambassador_table(
    target: Target,
    nonce: &Key,
    morning: &Key,
) -> Result<(Key, Key), RpCryptError> {
    if target.is_ps4_pre10() {
        return Err(RpCryptError::InvalidData);
    }
    let ps5 = target.is_ps5();
    let (keys_a, keys_b) = if ps5 {
        (&KEYS_A_PS5, &KEYS_B_PS5)
    } else {
        (&KEYS_A_PS4, &KEYS_B_PS4)
    };

    let mut ambassador = [0u8; KEY_SIZE];
    let key = &keys_a[usize::from(nonce[0] >> 3) * 0x70..];
    for i in 0..KEY_SIZE {
        let v = if ps5 {
            nonce[i].wrapping_sub(0x2d).wrapping_sub(i as u8)
        } else {
            nonce[i].wrapping_add(0x36).wrapping_add(i as u8)
        };
        ambassador[i] = v ^ key[i];
    }

    let mut bright = [0u8; KEY_SIZE];
    let key = &keys_b[usize::from(nonce[7] >> 3) * 0x70..];
    for i in 0..KEY_SIZE {
        bright[i] = if ps5 {
            morning[i].wrapping_add(0x18).wrapping_add(i as u8) ^ nonce[i] ^ key[i]
        } else {
            (key[i] ^ morning[i])
                .wrapping_add(0x21)
                .wrapping_add(i as u8)
                ^ nonce[i]
        };
    }
    Ok((bright, ambassador))
}

/// Returns `(bright, ambassador)`.
/// `Ps4Unknown` is an error.
pub(crate) fn bright_ambassador(
    target: Target,
    nonce: &Key,
    morning: &Key,
) -> Result<(Key, Key), RpCryptError> {
    match target {
        Target::Ps4_8 | Target::Ps4_9 => Ok(bright_ambassador_ps4_pre10(nonce, morning)),
        _ => bright_ambassador_table(target, nonce, morning),
    }
}

/// Column `off` of one of the 16 x 0x20 key tables the `>= Ps4_10` targets use. Errors as the
/// callers document: an older target, or `off` outside the table.
fn table_key(target: Target, ps5: &'static [u8], ps4: &'static [u8], off: usize) -> Result<Key, RpCryptError> {
    if target.is_ps4_pre10() || off >= 0x20 {
        return Err(RpCryptError::InvalidData);
    }
    let table = if target.is_ps5() { ps5 } else { ps4 };
    Ok(std::array::from_fn(|i| table[i * 0x20 + off]))
}

impl RpCrypt {
    /// Aeropause for targets before PS4 10, from this crypt's ambassador.
    pub(crate) fn aeropause_ps4_pre10(&self) -> Key {
        let mut out = [0u8; KEY_SIZE];
        for i in 0..KEY_SIZE {
            out[i] = self.ambassador[i].wrapping_sub(i as u8).wrapping_sub(0x29) ^ ECHO_B[i];
        }
        out
    }

    /// Aeropause, `target >= Ps4_10` only. `key_1_off` must be `< 0x20`; larger values are an
    /// error.
    pub(crate) fn aeropause(&self, key_1_off: usize) -> Result<Key, RpCryptError> {
        let keys = table_key(self.target, &PS5_KEYS_1, &PS4_KEYS_1, key_1_off)?;
        let wurzelbert = if self.target.is_ps5() { 0xd3u8 } else { 0x29u8 };
        let ambassador = &self.ambassador;
        Ok(std::array::from_fn(|i| (ambassador[i] ^ keys[i]).wrapping_add(wurzelbert).wrapping_add(i as u8)))
    }

    /// The aeropause for registration through PSN. Its key tables are byte-for-byte the ones
    /// `aeropause` uses; only the mixing differs.
    pub(crate) fn aeropause_psn(&self, key_1_off: usize) -> Result<Key, RpCryptError> {
        let keys = table_key(self.target, &PS5_KEYS_1, &PS4_KEYS_1, key_1_off)?;
        // 0xd7 is `-0x29` as a byte.
        let wurzelbert = if self.target.is_ps5() { 0x2bu8 } else { 0xd7u8 };
        let ambassador = &self.ambassador;
        Ok(std::array::from_fn(|i| ambassador[i].wrapping_sub(i as u8).wrapping_add(wurzelbert) ^ keys[i]))
    }
}

fn xor_pin_be(dst: &mut [u8], pin: u32) {
    for (d, p) in dst.iter_mut().zip(pin.to_be_bytes()) {
        *d ^= p;
    }
}

impl RpCrypt {
    /// Session auth from server nonce + morning.
    pub fn init_auth(target: Target, nonce: &Key, morning: &Key) -> Result<Self, RpCryptError> {
        let (bright, ambassador) = bright_ambassador(target, nonce, morning)?;
        Ok(Self {
            target,
            bright,
            ambassador,
        })
    }

    /// Registration crypt for PS4 before 10. Target is forced to `Ps4_9`.
    pub fn init_regist_ps4_pre10(ambassador: &Key, pin: u32) -> Self {
        let mut bright = REGIST_AES_KEY;
        xor_pin_be(&mut bright[0..4], pin);
        Self {
            target: Target::Ps4_9,
            bright,
            ambassador: *ambassador,
        }
    }

    /// Registration crypt, `target >= Ps4_10`, `key_0_off < 0x20`.
    pub fn init_regist(
        target: Target,
        ambassador: &Key,
        key_0_off: usize,
        pin: u32,
    ) -> Result<Self, RpCryptError> {
        let mut bright = table_key(target, &PS5_KEYS_0, &PS4_KEYS_0, key_0_off)?;
        xor_pin_be(&mut bright[0xc..0x10], pin);
        Ok(Self {
            target,
            bright,
            ambassador: *ambassador,
        })
    }

    /// Registration crypt through PSN, where
    /// no PIN is typed. The secret is `custom_data1`, which the console publishes to the PSN
    /// session, encrypted under the two random values (`data1` as key, `data2` for the IV) this
    /// client sent when it asked the console to start. Key table as in `init_regist`.
    pub fn init_regist_psn(
        target: Target,
        ambassador: &Key,
        key_0_off: usize,
        custom_data1: &Key,
        data1: &Key,
        data2: &Key,
    ) -> Result<Self, RpCryptError> {
        let keys = table_key(target, &PS5_KEYS_0, &PS4_KEYS_0, key_0_off)?;
        let mut secret = *custom_data1;
        Self { target, bright: *data1, ambassador: *data2 }.encrypt(0, &mut secret);
        let bright = std::array::from_fn(|i| keys[i] ^ secret[i]);
        Ok(Self { target, bright, ambassador: *ambassador })
    }

    pub fn target(&self) -> Target {
        self.target
    }

    pub fn bright(&self) -> &Key {
        &self.bright
    }

    /// The HMAC key. Note `Ps5Unknown` uses the PS4 key.
    fn hmac_key(&self) -> &'static Key {
        match self.target {
            Target::Ps5_1 => &HMAC_KEY_PS5,
            Target::Ps4_8 | Target::Ps4_9 => &HMAC_KEY_PS4_PRE10,
            _ => &HMAC_KEY_PS4,
        }
    }

    /// First 16 bytes of
    /// `HMAC-SHA256(hmac_key, ambassador || counter_be64)`.
    pub fn generate_iv(&self, counter: u64) -> Key {
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(self.hmac_key())
            .expect("HMAC accepts any key size");
        mac.update(&self.ambassador);
        mac.update(&counter.to_be_bytes());
        let tag = mac.finalize().into_bytes();
        let mut iv = [0u8; KEY_SIZE];
        iv.copy_from_slice(&tag[..KEY_SIZE]);
        iv
    }

    /// AES-128-CFB128 in place, key = bright, IV = `generate_iv(counter)`.
    pub fn encrypt(&self, counter: u64, buf: &mut [u8]) {
        let iv = self.generate_iv(counter);
        cfb_mode::Encryptor::<Aes128>::new(&self.bright.into(), &iv.into()).encrypt(buf);
    }

    /// AES-128-CFB128 in place, key = bright, IV = `generate_iv(counter)`.
    pub fn decrypt(&self, counter: u64, buf: &mut [u8]) {
        let iv = self.generate_iv(counter);
        cfb_mode::Decryptor::<Aes128>::new(&self.bright.into(), &iv.into()).decrypt(buf);
    }
}

#[cfg(test)]
mod tests {
    //! Test vectors, byte for byte.
    use super::*;

    const NONCE_PRE10: Key = [
        0x43, 0x9, 0x67, 0xae, 0x36, 0x4b, 0x1c, 0x45, 0x26, 0x62, 0x37, 0x7a, 0xbf, 0x3f, 0xe9,
        0x39,
    ];
    const MORNING_PRE10: Key = [
        0xd2, 0x78, 0x9f, 0x51, 0x85, 0xa7, 0x99, 0xa2, 0x44, 0x52, 0x77, 0x9c, 0x2b, 0x83, 0xcf,
        0x7,
    ];
    const REGIST_AMBASSADOR: Key = [
        0x3e, 0x7e, 0x7a, 0x82, 0x59, 0x73, 0xad, 0xab, 0x2f, 0x69, 0x43, 0x46, 0xbd, 0x44, 0xda,
        0xb5,
    ];
    const BRIGHT_AMBASSADOR: Key = [
        0xdc, 0xa1, 0xc8, 0x4d, 0xfe, 0x50, 0xd6, 0x57, 0x22, 0xda, 0x09, 0x65, 0x42, 0x31, 0xe7,
        0xc2,
    ];

    fn pre10() -> RpCrypt {
        RpCrypt::init_auth(Target::Ps4_9, &NONCE_PRE10, &MORNING_PRE10).unwrap()
    }

    #[test]
    fn bright_ambassador_ps4_pre10() {
        let (bright, ambassador) =
            bright_ambassador(Target::Ps4_9, &NONCE_PRE10, &MORNING_PRE10).unwrap();
        assert_eq!(
            bright,
            [
                0xa4, 0x4e, 0x2a, 0x16, 0x5e, 0x20, 0xd3, 0xf, 0xaa, 0x11, 0x8b, 0xc7, 0x7c, 0xa7,
                0xdc, 0x11
            ]
        );
        assert_eq!(
            ambassador,
            [
                0x1d, 0xa8, 0xb9, 0x1f, 0x6e, 0x26, 0x64, 0x2e, 0xbc, 0x8, 0x8b, 0x0, 0x4f, 0x1,
                0x5b, 0x52
            ]
        );
    }

    #[test]
    fn bright_ambassador_ps4_10() {
        let nonce = [
            0xAE, 0x92, 0xE7, 0x64, 0x88, 0x26, 0x51, 0xEF, 0x89, 0x01, 0x8C, 0xFA, 0x69, 0x6C,
            0x69, 0x38,
        ];
        let morning = [
            0x74, 0xA5, 0x9C, 0x96, 0x93, 0xC2, 0x08, 0x3B, 0xA6, 0xA8, 0x4B, 0xA0, 0x50, 0xFA,
            0x8E, 0x5A,
        ];
        let (bright, ambassador) = bright_ambassador(Target::Ps4_10, &nonce, &morning).unwrap();
        assert_eq!(
            ambassador,
            [
                0x92, 0xBE, 0xE2, 0x19, 0xB9, 0xD5, 0xB1, 0xAB, 0xC6, 0x49, 0x45, 0x77, 0xA4, 0x21,
                0xE9, 0xBD
            ]
        );
        assert_eq!(
            bright,
            [
                0x67, 0x40, 0x8C, 0x5E, 0x65, 0x66, 0x5A, 0xD2, 0x91, 0xA8, 0x32, 0xEB, 0xE2, 0xD9,
                0x0A, 0xBB
            ]
        );
    }

    #[test]
    fn bright_ambassador_rejects_ps4_unknown() {
        assert_eq!(
            bright_ambassador(Target::Ps4Unknown, &NONCE_PRE10, &MORNING_PRE10),
            Err(RpCryptError::InvalidData)
        );
    }

    #[test]
    fn iv_ps4_pre10() {
        let c = pre10();
        let a = [
            0x6, 0x29, 0xbe, 0x4, 0xe9, 0x91, 0x1c, 0x48, 0xb4, 0x5c, 0x2, 0x6d, 0xb7, 0xb7, 0x88,
            0x46,
        ];
        let b = [
            0x3f, 0xd0, 0x83, 0xa, 0xc7, 0x30, 0xfc, 0x56, 0x75, 0x2d, 0xbe, 0xb8, 0x2c, 0x68,
            0xa7, 0x4,
        ];
        assert_eq!(c.generate_iv(0), a);
        assert_eq!(c.generate_iv(0), a);
        assert_eq!(c.generate_iv(0x0102030405060708), b);
        assert_eq!(c.generate_iv(0x0102030405060708), b);
    }

    #[test]
    fn iv_regist_ps4() {
        let c = RpCrypt::init_regist(Target::Ps4_10, &REGIST_AMBASSADOR, 0, 0).unwrap();
        assert_eq!(
            c.generate_iv(0),
            [
                0xac, 0x48, 0x99, 0x77, 0xf9, 0x2a, 0xc5, 0x5b, 0xb9, 0x09, 0x3c, 0x33, 0xb6, 0x11,
                0x3c, 0x46
            ]
        );
    }

    #[test]
    fn iv_regist_ps5() {
        let c = RpCrypt::init_regist(Target::Ps5_1, &REGIST_AMBASSADOR, 0, 0).unwrap();
        assert_eq!(
            c.generate_iv(0),
            [
                0x90, 0x44, 0x40, 0x82, 0x73, 0xf8, 0x04, 0x4d, 0xca, 0x76, 0x7b, 0x5a, 0x16, 0x39,
                0x4d, 0x64
            ]
        );
    }

    #[test]
    fn bright_regist_ps4() {
        let c = RpCrypt::init_regist(Target::Ps4_10, &BRIGHT_AMBASSADOR, 0x1e, 78703893).unwrap();
        assert_eq!(
            c.bright(),
            &[
                0xed, 0xfc, 0x1d, 0xc5, 0xa2, 0xfe, 0x2d, 0x7f, 0x09, 0x19, 0x85, 0x75, 0x33, 0x6c,
                0x13, 0x16
            ]
        );
    }

    #[test]
    fn bright_regist_ps5() {
        let c = RpCrypt::init_regist(Target::Ps5_1, &BRIGHT_AMBASSADOR, 0x1e, 78703893).unwrap();
        assert_eq!(
            c.bright(),
            &[
                0xe2, 0x9d, 0x64, 0x4c, 0x14, 0x1b, 0x9d, 0x61, 0x74, 0x31, 0xa5, 0x6d, 0x34, 0xcf,
                0xc1, 0x7f
            ]
        );
    }

    #[test]
    fn init_regist_rejects_bad_input() {
        assert_eq!(
            RpCrypt::init_regist(Target::Ps4_9, &BRIGHT_AMBASSADOR, 0, 0),
            Err(RpCryptError::InvalidData)
        );
        assert_eq!(
            RpCrypt::init_regist(Target::Ps5_1, &BRIGHT_AMBASSADOR, 0x20, 0),
            Err(RpCryptError::InvalidData)
        );
        assert_eq!(
            RpCrypt::init_regist(Target::Ps5_1, &BRIGHT_AMBASSADOR, 0, 0).unwrap().aeropause(0x20),
            Err(RpCryptError::InvalidData)
        );
    }

    /// There are no reference vectors for the PSN variants, so these pin the construction
    /// (which table, which mixing) rather than bytes captured from a console.
    #[test]
    fn regist_psn_key_is_the_table_key_mixed_with_the_encrypted_secret() {
        let (custom, data1, data2) = ([0x11u8; 16], [0x22u8; 16], [0x33u8; 16]);
        for target in [Target::Ps5_1, Target::Ps4_10] {
            let c = RpCrypt::init_regist_psn(target, &BRIGHT_AMBASSADOR, 0x1e, &custom, &data1, &data2).unwrap();
            assert_eq!(c.ambassador, BRIGHT_AMBASSADOR);
            let table = RpCrypt::init_regist(target, &BRIGHT_AMBASSADOR, 0x1e, 0).unwrap();
            let mut mixed: Key = std::array::from_fn(|i| c.bright()[i] ^ table.bright()[i]);
            RpCrypt { target, bright: data1, ambassador: data2 }.decrypt(0, &mut mixed);
            assert_eq!(mixed, custom);
        }
        assert!(RpCrypt::init_regist_psn(Target::Ps4_9, &BRIGHT_AMBASSADOR, 0, &custom, &data1, &data2).is_err());
        assert!(RpCrypt::init_regist_psn(Target::Ps5_1, &BRIGHT_AMBASSADOR, 0x20, &custom, &data1, &data2).is_err());
    }

    /// The definition, written out without the method: byte `i` is `(ambassador[i] ^ table
    /// byte) + wurzelbert + i`, the table byte being row `i`, column `off` of the 16 x 0x20
    /// table, and wurzelbert 0xd3 for PS5 and 0x29 for PS4.
    #[test]
    fn aeropause_adds_the_wurzelbert_after_the_table_xor() {
        let a = BRIGHT_AMBASSADOR;
        for (target, table, wurzelbert) in [(Target::Ps5_1, &PS5_KEYS_1[..], 0xd3u8), (Target::Ps4_10, &PS4_KEYS_1[..], 0x29u8)] {
            for off in [0usize, 3, 0x1f] {
                let got = RpCrypt::init_regist(target, &a, 0, 0).unwrap().aeropause(off).unwrap();
                for i in 0..KEY_SIZE {
                    let expected = (a[i] ^ table[i * 0x20 + off]).wrapping_add(wurzelbert).wrapping_add(i as u8);
                    assert_eq!(got[i], expected, "{target:?} off {off} byte {i}");
                }
            }
        }
    }

    #[test]
    fn aeropause_psn_mixes_before_the_table_xor() {
        let a = BRIGHT_AMBASSADOR;
        let crypt = |t| RpCrypt::init_regist(t, &a, 0, 0).unwrap();
        let ps5 = crypt(Target::Ps5_1).aeropause_psn(3).unwrap();
        let ps4 = crypt(Target::Ps4_10).aeropause_psn(3).unwrap();
        for i in 0..KEY_SIZE {
            assert_eq!(ps5[i] ^ PS5_KEYS_1[i * 0x20 + 3], a[i].wrapping_sub(i as u8).wrapping_add(0x2b));
            assert_eq!(ps4[i] ^ PS4_KEYS_1[i * 0x20 + 3], a[i].wrapping_sub(i as u8).wrapping_sub(0x29));
        }
        assert_ne!(ps5, crypt(Target::Ps5_1).aeropause(3).unwrap());
        assert_eq!(crypt(Target::Ps5_1).aeropause_psn(0x20), Err(RpCryptError::InvalidData));
        // Targets before PS4 10 have no table; the crypt is built directly as `regist` does.
        let old = RpCrypt { target: Target::Ps4_9, bright: a, ambassador: a };
        assert_eq!(old.aeropause_psn(0), Err(RpCryptError::InvalidData));
        assert_eq!(old.aeropause(0), Err(RpCryptError::InvalidData));
    }

    fn check(f: impl Fn(&RpCrypt, &mut [u8]), input: &[u8], expected: &[u8]) {
        let mut buf = input.to_vec();
        f(&pre10(), &mut buf);
        assert_eq!(buf, expected);
    }

    #[test]
    fn encrypt_ps4_pre10() {
        let enc = |c: &RpCrypt, b: &mut [u8]| c.encrypt(0x0102030405060708, b);
        // less than block size
        check(
            enc,
            &[0x13, 0x37, 0xc0, 0xff, 0xee],
            &[0x40, 0x48, 0x63, 0xeb, 0xb4],
        );
        // 1x block size
        check(
            enc,
            &[
                0xdf, 0xa8, 0xa3, 0xd2, 0x6a, 0xd7, 0xf3, 0x4c, 0x4f, 0x87, 0x4c, 0xeb, 0x8c, 0x57,
                0xfb, 0x3f,
            ],
            &[
                0x8c, 0xd7, 0x0, 0xc6, 0x30, 0x25, 0x3a, 0x18, 0x15, 0x20, 0xeb, 0x26, 0xf7, 0xed,
                0xab, 0x15,
            ],
        );
        // more than block size, not a multiple
        check(
            enc,
            &[
                0x8, 0xd, 0x80, 0xc7, 0xb2, 0x2b, 0x9f, 0xf3, 0xe2, 0xd7, 0xc8, 0xa5, 0xb0, 0x92,
                0xd5, 0x0, 0x8d, 0xe6, 0xd7, 0x74,
            ],
            &[
                0x5b, 0x72, 0x23, 0xd3, 0xe8, 0xd9, 0x56, 0xa7, 0xb8, 0x70, 0x6f, 0x68, 0xcb, 0x28,
                0x85, 0x2a, 0x6, 0xa5, 0xd2, 0xe0,
            ],
        );
        // 2x block size
        check(
            enc,
            &[
                0xa1, 0x6, 0x91, 0x1b, 0x49, 0x74, 0xe0, 0x73, 0x3, 0xe8, 0x47, 0x42, 0x8, 0x4d,
                0x83, 0x4e, 0xf3, 0x26, 0x14, 0x7b, 0xde, 0x2d, 0xf6, 0x7d, 0x47, 0x96, 0x8c, 0x3b,
                0x66, 0x95, 0x7e, 0x5d,
            ],
            &[
                0xf2, 0x79, 0x32, 0xf, 0x13, 0x86, 0x29, 0x27, 0x59, 0x4f, 0xe0, 0x8f, 0x73, 0xf7,
                0xd3, 0x64, 0x9d, 0x80, 0x7e, 0x90, 0xd1, 0xf5, 0xd8, 0x18, 0xe7, 0xbe, 0x16, 0x29,
                0xfb, 0x48, 0x2b, 0xf8,
            ],
        );
    }

    #[test]
    fn decrypt_ps4_pre10() {
        let dec = |c: &RpCrypt, b: &mut [u8]| c.decrypt(0x0102030405060708, b);
        check(dec, &[0x8d, 0xd2, 0x1d, 0xfb], &[0xde, 0xad, 0xbe, 0xef]);
        check(
            dec,
            &[
                0xeb, 0x22, 0x4e, 0xb7, 0x73, 0x94, 0x6a, 0x31, 0x6e, 0xdd, 0xe5, 0x87, 0x29, 0xdc,
                0xd5, 0x6b,
            ],
            &[
                0xb8, 0x5d, 0xed, 0xa3, 0x29, 0x66, 0xa3, 0x65, 0x34, 0x7a, 0x42, 0x4a, 0x52, 0x66,
                0x85, 0x41,
            ],
        );
        check(
            dec,
            &[
                0x2b, 0xd8, 0x1d, 0x86, 0x39, 0xe, 0x2d, 0xd7, 0xde, 0x2d, 0xb5, 0xbc, 0xba, 0x5e,
                0xe9, 0x78, 0xee, 0xc9, 0x3b, 0x18,
            ],
            &[
                0x78, 0xa7, 0xbe, 0x92, 0x63, 0xfc, 0xe4, 0x83, 0x84, 0x8a, 0x12, 0x71, 0xc1, 0xe4,
                0xb9, 0x52, 0xf2, 0xbb, 0xcd, 0x39,
            ],
        );
        check(
            dec,
            &[
                0x2b, 0x80, 0xda, 0xa0, 0x5e, 0x8d, 0x2e, 0x1d, 0xe1, 0x95, 0x16, 0xb1, 0xed, 0xd2,
                0xc3, 0x8a, 0xb8, 0xcc, 0x6c, 0x42, 0x57, 0x8d, 0xc5, 0x7d, 0xf1, 0x5c, 0x04, 0x42,
                0x97, 0x25, 0x3a, 0x91,
            ],
            &[
                0x78, 0xff, 0x79, 0xb4, 0x4, 0x7f, 0xe7, 0x49, 0xbb, 0x32, 0xb1, 0x7c, 0x96, 0x68,
                0x93, 0xa0, 0x86, 0xa6, 0x56, 0x38, 0x79, 0x2a, 0xa8, 0x3, 0x67, 0x9b, 0xf2, 0x82,
                0x2d, 0x1a, 0x8, 0x29,
            ],
        );
    }

    /// Table sanity: length and first/last byte as printed by the table generator.
    #[test]
    fn tables_match_c_source() {
        let cases: [(&str, &[u8], usize, u8, u8); 14] = [
            ("ECHO_A", &ECHO_A, 16, 0x01, 0x51),
            ("ECHO_B", &ECHO_B, 16, 0xe1, 0x04),
            ("KEYS_A_PS4", &KEYS_A_PS4, 3584, 0xdf, 0xd9),
            ("KEYS_A_PS5", &KEYS_A_PS5, 3584, 0x7f, 0xfc),
            ("KEYS_B_PS4", &KEYS_B_PS4, 3584, 0x76, 0x20),
            ("KEYS_B_PS5", &KEYS_B_PS5, 3584, 0xe1, 0x02),
            ("PS4_KEYS_1", &PS4_KEYS_1, 512, 0xc8, 0x27),
            ("PS5_KEYS_1", &PS5_KEYS_1, 512, 0x79, 0x2a),
            ("REGIST_AES_KEY", &REGIST_AES_KEY, 16, 0x3f, 0xc9),
            ("PS4_KEYS_0", &PS4_KEYS_0, 512, 0xbe, 0xdf),
            ("PS5_KEYS_0", &PS5_KEYS_0, 512, 0x24, 0xba),
            ("HMAC_KEY_PS5", &HMAC_KEY_PS5, 16, 0x46, 0xd6),
            ("HMAC_KEY_PS4", &HMAC_KEY_PS4, 16, 0x20, 0xc8),
            ("HMAC_KEY_PS4_PRE10", &HMAC_KEY_PS4_PRE10, 16, 0xac, 0x77),
        ];
        for (name, t, len, first, last) in cases {
            assert_eq!(t.len(), len, "{name} len");
            assert_eq!(t[0], first, "{name} first");
            assert_eq!(t[len - 1], last, "{name} last");
        }
    }
}
