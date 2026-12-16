//! Stream cipher and MAC for Takion packets ("gkcrypt"), sans-IO.
//!
//! Spec: `docs/protocol/session.md` section 6.
//!
//! - Key stream: `AES-128-ECB(key_base, counter_add(iv, pos / 16))`, where `counter_add` is a
//!   **little-endian** 128-bit add. Encryption and decryption are the same XOR.
//! - MAC: AES-GCM with a 16-byte IV, empty plaintext, AAD = the packet, tag truncated to 4 bytes.
//!   The GMAC key rotates every [`GMAC_KEY_REFRESH_KEY_POS`] key-stream bytes.
//!
//! The key stream is generated on demand (no pre-generation thread yet, spec 6.8).

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};
use aes_gcm::AeadInOut;
use aes_gcm::aead::consts::U16;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::packet::GMAC_SIZE;

pub const BLOCK_SIZE: usize = 16;
/// GMAC key period in key-stream bytes.
pub const GMAC_KEY_REFRESH_KEY_POS: u64 = 45000;
/// IV offset per GMAC key index. Not 45000.
pub const GMAC_KEY_REFRESH_IV_OFFSET: u64 = 44910;
/// gkcrypt index for client -> console.
pub const INDEX_LOCAL: u8 = 2;
/// gkcrypt index for console -> client.
pub const INDEX_REMOTE: u8 = 3;

pub type Block = [u8; BLOCK_SIZE];

/// AES-GCM with a 128-bit IV (GCM derives J0 through GHASH for non-96-bit IVs).
type Gcm16 = aes_gcm::AesGcm<Aes128, U16>;

/// `counter_add`: `base + v` as a little-endian 128-bit integer, wrapping.
pub fn counter_add(base: &Block, v: u64) -> Block {
    u128::from_le_bytes(*base)
        .wrapping_add(u128::from(v))
        .to_le_bytes()
}

/// Derives the GMAC key:
/// `md = SHA-256(base || counter_add(iv, index * 44910))`, key = `md[0..16] ^ md[16..32]`.
pub fn gen_gmac_key(index: u64, base: &Block, iv: &Block) -> Block {
    let mut h = Sha256::new();
    h.update(base);
    h.update(counter_add(iv, index.wrapping_mul(GMAC_KEY_REFRESH_IV_OFFSET)));
    let md = h.finalize();
    let mut out = [0u8; BLOCK_SIZE];
    for (i, o) in out.iter_mut().enumerate() {
        *o = md[i] ^ md[i + BLOCK_SIZE];
    }
    out
}

/// Returns `(key_base, iv)`.
pub fn gen_key_iv(index: u8, handshake_key: &[u8; 16], ecdh_secret: &[u8; 32]) -> (Block, Block) {
    let mut data = [0u8; 3 + 16 + 2];
    data[0] = 1;
    data[1] = index;
    data[3..19].copy_from_slice(handshake_key);
    data[19] = 1;
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(ecdh_secret).expect("HMAC accepts any key size");
    mac.update(&data);
    let h = mac.finalize().into_bytes();
    let mut key = [0u8; BLOCK_SIZE];
    let mut iv = [0u8; BLOCK_SIZE];
    key.copy_from_slice(&h[..BLOCK_SIZE]);
    iv.copy_from_slice(&h[BLOCK_SIZE..]);
    (key, iv)
}

/// One direction's gkcrypt state. Single owner: [`GkCrypt::gmac`] mutates the
/// cached GMAC key.
#[derive(Clone)]
pub struct GkCrypt {
    index: u8,
    key_base: Block,
    iv: Block,
    aes: Aes128,
    key_gmac_base: Block,
    key_gmac_current: Block,
    key_gmac_index_current: u64,
}

impl std::fmt::Debug for GkCrypt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GkCrypt")
            .field("index", &self.index)
            .field("key_gmac_index_current", &self.key_gmac_index_current)
            .finish_non_exhaustive()
    }
}

impl GkCrypt {
    /// Derives key/IV and the GMAC base key (no key-stream buffer).
    pub fn new(index: u8, handshake_key: &[u8; 16], ecdh_secret: &[u8; 32]) -> Self {
        let (key_base, iv) = gen_key_iv(index, handshake_key, ecdh_secret);
        let key_gmac_base = gen_gmac_key(0, &key_base, &iv);
        Self::from_parts(index, key_base, iv, key_gmac_base, key_gmac_base, 0)
    }

    fn from_parts(
        index: u8,
        key_base: Block,
        iv: Block,
        key_gmac_base: Block,
        key_gmac_current: Block,
        key_gmac_index_current: u64,
    ) -> Self {
        Self {
            index,
            key_base,
            iv,
            aes: Aes128::new(&key_base.into()),
            key_gmac_base,
            key_gmac_current,
            key_gmac_index_current,
        }
    }

    pub fn index(&self) -> u8 {
        self.index
    }

    pub fn key_base(&self) -> &Block {
        &self.key_base
    }

    pub fn iv(&self) -> &Block {
        &self.iv
    }

    /// Key stream at a 16-aligned `key_pos`.
    /// `out.len()` must be a multiple of 16.
    pub fn gen_key_stream(&self, key_pos: u64, out: &mut [u8]) {
        assert!(key_pos.is_multiple_of(BLOCK_SIZE as u64) && out.len().is_multiple_of(BLOCK_SIZE));
        let first = key_pos / BLOCK_SIZE as u64;
        let (blocks, _) = out.as_chunks_mut::<BLOCK_SIZE>();
        for (j, chunk) in blocks.iter_mut().enumerate() {
            let mut b = counter_add(&self.iv, first + j as u64).into();
            self.aes.encrypt_block(&mut b);
            *chunk = b.into();
        }
    }

    /// XOR `buf` with the key stream starting at
    /// byte position `key_pos` (any alignment). Allocation-free.
    pub fn decrypt(&self, key_pos: u64, buf: &mut [u8]) {
        let mut pre = (key_pos % BLOCK_SIZE as u64) as usize;
        let mut block_idx = key_pos / BLOCK_SIZE as u64;
        let mut rest = buf;
        while !rest.is_empty() {
            let mut ks = counter_add(&self.iv, block_idx).into();
            self.aes.encrypt_block(&mut ks);
            let n = (BLOCK_SIZE - pre).min(rest.len());
            let (head, tail) = rest.split_at_mut(n);
            for (b, k) in head.iter_mut().zip(&ks[pre..pre + n]) {
                *b ^= k;
            }
            rest = tail;
            pre = 0;
            block_idx += 1;
        }
    }

    /// Identical to [`GkCrypt::decrypt`].
    pub fn encrypt(&self, key_pos: u64, buf: &mut [u8]) {
        self.decrypt(key_pos, buf);
    }

    /// 4-byte tag over `buf` at `key_pos`.
    /// The caller zeroes the MAC (and for some packet types key_pos) fields first.
    pub fn gmac(&mut self, key_pos: u64, buf: &[u8]) -> [u8; GMAC_SIZE] {
        let iv = counter_add(&self.iv, key_pos / BLOCK_SIZE as u64);
        let key_index = key_pos.saturating_sub(1) / GMAC_KEY_REFRESH_KEY_POS;
        let key = if key_index > self.key_gmac_index_current {
            self.key_gmac_current = gen_gmac_key(key_index, &self.key_gmac_base, &self.iv);
            self.key_gmac_index_current = key_index;
            self.key_gmac_current
        } else if key_index < self.key_gmac_index_current {
            if key_index == 0 {
                self.key_gmac_base
            } else {
                gen_gmac_key(key_index, &self.key_gmac_base, &self.iv)
            }
        } else {
            self.key_gmac_current
        };
        let gcm = Gcm16::new(&key.into());
        let tag = gcm
            .encrypt_inout_detached(&iv.into(), buf, (&mut [][..]).into())
            .expect("AAD within GCM limits");
        let mut out = [0u8; GMAC_SIZE];
        out.copy_from_slice(&tag[..GMAC_SIZE]);
        out
    }
}

impl crate::packet::PacketCrypto for GkCrypt {
    fn gmac(&mut self, key_pos: u64, data: &[u8]) -> [u8; GMAC_SIZE] {
        GkCrypt::gmac(self, key_pos, data)
    }
    fn decrypt(&mut self, key_pos: u64, buf: &mut [u8]) {
        GkCrypt::decrypt(self, key_pos, buf)
    }
}

#[cfg(test)]
mod tests {
    //! Test vectors, byte for byte (hex copied from spec section 10).
    use super::*;
    use crate::packet::KeyState;

    pub(crate) fn h(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn a<const N: usize>(s: &str) -> [u8; N] {
        h(s).try_into().unwrap()
    }

    const HIGH: u64 = (1 << 32) + 0x420;

    #[test]
    fn key_stream() {
        let hk: [u8; 16] = a("83cf931a6aa769a6c4485d19c15ccc52");
        let secret: [u8; 32] = a("73c8d549c4d9db502ec044ea33648c6ac9f36c41b6a0504fe093defb619b0973");
        let g = GkCrypt::new(42, &hk, &secret);
        assert_eq!(g.key_base().to_vec(), h("08816fa2e5558961d5a286d90eec5b8c"));
        assert_eq!(g.iv().to_vec(), h("2ae1bb3d84dc9aa9c352a4cf3ffb8b72"));
        let mut ks = [0u8; 0x20];
        g.gen_key_stream(0x30, &mut ks);
        assert_eq!(
            ks.to_vec(),
            h("0f6d89855ba786745ba1fe5c81196cd554c41ccaf6e934a4892698b06212b31a")
        );
        g.gen_key_stream(HIGH, &mut ks);
        assert_eq!(
            ks.to_vec(),
            h("14319ff8be0817a4fc28490b1e5f7b7efae914dec6dfe75dd69c753f9462d52c")
        );
    }

    #[test]
    fn en_decrypt() {
        let hk: [u8; 16] = a("14f1e6946c5dcea8b7aa4850f64d21ac");
        let secret: [u8; 32] = a("0ceb7709834d7afc50b8468cc63c1e7c4e4a88934280c128e61ee9d41b8c6936");
        let g = GkCrypt::new(42, &hk, &secret);
        assert_eq!(g.key_base().to_vec(), h("277aa51dacd15f0e5412face0dc4636a"));
        assert_eq!(g.iv().to_vec(), h("ef2040c2153c0266321f42bbf450344d"));
        let clear = h("4e619f945d4b8ebd2a154d036acd49569cc75ce3e700179a38d9695345f90cb5 8c05650f70");
        assert_eq!(clear.len(), 0x25);
        let enc = h("23f48dd8aaf9589bb1944fad2b8daa8d2588faf8b6d417f45f78ecf54e3720b0 768107679a");
        let enc_high = h("2b9ee983274408b117f537a0d9c2c6059578b278fd178c52f4179dee3f62e630 01614cf4a1");

        let mut b = clear.clone();
        g.encrypt(0x11, &mut b);
        assert_eq!(b, enc);
        let mut b = clear.clone();
        g.decrypt(0x11, &mut b);
        assert_eq!(b, enc);

        let mut b = clear.clone();
        g.encrypt(HIGH, &mut b);
        assert_eq!(b, enc_high);
        let mut b = clear.clone();
        g.decrypt(HIGH, &mut b);
        assert_eq!(b, enc_high);
        g.decrypt(HIGH, &mut b);
        assert_eq!(b, clear);
    }

    /// Setup of `/gmac` and `/gmac_split`: zeroed struct, then current key, iv, index 0.
    fn gmac_ctx(key: &str, iv: &str) -> GkCrypt {
        GkCrypt::from_parts(0, [0; 16], a(iv), [0; 16], a(key), 0)
    }

    const GMAC_BUF: &str = "0300180019000250210500000000000069a000f9f89824da560b74ec6815d31f
        8543aad3cdb8502e90a4b085f3be9a4797c1ab5fa5fd625c261a54367230c32b
        e02c5a8607f5dc1255b48e175be47f965586f0fb45e2f8e87d5f3a8bb0646c54
        f68c4ea412a3267f225b1998bad4ad9f5f63af1f978c1749a33071d2b0492c75
        a289da50fd9b0841982d8c0b9279ae602383ef5cdace71082d0b17625648c5e2
        0f221ddcccc282a68eec1e040c08aaa2806c4fd36fc19b769a58aa2556eff2fd
        77f0324e83e23025a55af1dfc875a2b62bfdacbc6309a1cc2bf546ef49838f0b
        c147ac5a002eec1cd00a66b5ee9eadc9642dcb980f43a6e14ce79f2dab9401d7
        528419";

    #[test]
    fn gmac() {
        let buf = h(GMAC_BUF);
        assert_eq!(buf.len(), 259);
        let mut g = gmac_ctx("b64b1e653fbba7ab80b31e5a324decc0", "7cc8d0199edfd8c3b50f32ee36336a5a");
        assert_eq!(g.gmac(0x69a0, &buf).to_vec(), h("6f811097"));
        let mut g = gmac_ctx("b64b1e653fbba7ab80b31e5a324decc0", "7cc8d0199edfd8c3b50f32ee36336a5a");
        assert_eq!(g.gmac(HIGH, &buf).to_vec(), h("4a309810"));
    }

    #[test]
    fn gen_gmac_key_vector() {
        let k = gen_gmac_key(
            1,
            &a("beeba0f03d05707d3ac73cd732b94801"),
            &a("e87187e763e0df463dc2024a2cd29c45"),
        );
        assert_eq!(k.to_vec(), h("e3db92d9ddd36899aefd9b15e1a6878b"));
    }

    #[test]
    fn gmac_split() {
        let buf = h("02001e00090020080103000000000000adf0024e002c6f3b6c2e4a279c503484
            ea37c776ab92304361c71dcbc43594cc44e2fa8986475ec201394c9f67b36e35
            4497f428e25112daf52c431c49462c53e3e97661872b7ae32fbb9f4d668a31bc
            649d060d4add4221733c9721845365537af4577761ae0c7a4290fc6bbb386e52
            b6e5260fd22af15650dd65149ee3b570675547cd8ec1baf672b1b4111b25d43d
            19b5f5dd2fefd6d1afb4dc93e53cc3a464b3add3fc238486f7f910df156e0c6e
            439a633bb53805f94a684afb95949d31fd843143850d8ebb66ca4d3b0a75e5eb
            ded5f88285b2ccdb709ea9e2b0ac760128ea1039b7477882c9a42416c3e51602
            469207db3ab0d0ddc015dc05c761e57d82d04c1744b4fa28d894c1f4d0b3506a
            2581987b4967a219b241e5d2df9a4fc960ffb291e85f7767ffc0a17657eb6134
            578075db03c553f5b3a861df0fb6e6c439a0cde9a632b8ba469c431649659d71
            87f337e5e0c6df5e4cc5209b16ed132d63792bd0514400448c7c2cc68220caca
            1f7fea71b7845b8c945b92b6efbe5f083d05b2fbcb5a01d416718d9ef58dae80
            4090feef5da474f3e34a9a678ba6b55918614f425f2b7439a8305d8df1ad254f
            41ca27da07754946d781aa2761569c294090220acd3a7bb48596078013123f25
            27a0f626bdd1b095bd26ba49a6810731d3e125daab71b9651d13ab825295b362
            a64848b8d8552698a1c957661cacb1c75ffa44c6d819018d411fc70f891def34
            9a68778c");
        assert_eq!(buf.len(), 548);
        let mut g = gmac_ctx("35958187ebcb63549000d7d5bdf4c5f4", "b8defca448f04c3fd5940e1c046463b1");
        assert_eq!(g.gmac(0xadf0, &buf).to_vec(), h("d66a07b7"));
        let mut g = gmac_ctx("35958187ebcb63549000d7d5bdf4c5f4", "b8defca448f04c3fd5940e1c046463b1");
        assert_eq!(g.gmac(HIGH, &buf).to_vec(), h("f017953c"));
    }

    #[test]
    fn gmac_multiple_of_key_refresh() {
        let hk: [u8; 16] = a("7058375091ead1377158ecb30bea2387");
        let secret: [u8; 32] = a("3c3af0ecd6331bb16d244f4819de063dc70eac9570ac249286a724d07a375552");
        let data = h("0311a411a5000250210500000000006b1de00083f1c47971e4677cccb792078b
            ba8a08d662f5075d4a2014b3e70e5c77fd6d60a3c548a9c061f984f63762acbc
            1f5de44090547137ab337eaaa5f4c40903f4b6a12f022753c6a5b19c8fb469d6
            5c7f795f1447cca88b37f7776d01f45b59ca96730a20f37ad1d27ffeb666f4db
            10aff307ee498aa1a573d823830e0c0c3a49dcd80cc8e4b6f23c6d256a7da01c
            3a8e0f3f2547118967c4f9acc7e29374c6fbdd4857ae53e2f4178062f309d8d4
            7a466b08769c2981914e57af70b63278989e85f2e36915afd432540fd4a2fcf5
            36dc0645f406a3382102fdf05175eab1f68e3935fd7574adbc3efbee7d0f2d76
            befdee");
        assert_eq!(data.len(), 259);
        let mut g = GkCrypt::new(3, &hk, &secret);
        assert_eq!(g.gmac(0x6b1de0, &data).to_vec(), h("20cca5f1"));
        // The cache moved forward to index 155; an older packet uses a temporary key.
        assert_eq!(g.key_gmac_index_current, 155);
        let low = g.gmac(0x69a0, &data);
        assert_eq!(g.key_gmac_index_current, 155);
        assert_eq!(GkCrypt::new(3, &hk, &secret).gmac(0x69a0, &data), low);
    }

    #[test]
    fn counter_add_is_little_endian() {
        let mut base = [0u8; 16];
        base[0] = 0xff;
        let r = counter_add(&base, 1);
        assert_eq!(r[0], 0);
        assert_eq!(r[1], 1);
        assert_eq!(counter_add(&[0xff; 16], 1), [0; 16]);
    }

    #[test]
    fn decrypt_matches_key_stream_any_alignment() {
        let g = GkCrypt::new(INDEX_REMOTE, &[7; 16], &[9; 32]);
        let mut ks = [0u8; 96];
        g.gen_key_stream(0x20, &mut ks);
        for off in 0..40usize {
            for len in [0usize, 1, 15, 16, 17, 40] {
                let mut b = vec![0u8; len];
                g.decrypt(0x20 + off as u64, &mut b);
                assert_eq!(b, ks[off..off + len]);
            }
        }
    }

    #[test]
    fn key_state_wraps() {
        let mut k = KeyState::new();
        assert_eq!(k.request_pos(0xffff_fff0, true), 0xffff_fff0);
        assert_eq!(k.request_pos(0x10, true), 0x1_0000_0010);
        // Late packet from before the wrap.
        assert_eq!(k.request_pos(0xffff_fff8, false), 0xffff_fff8);
        assert_eq!(k.request_pos(0x20, false), 0x1_0000_0020);
    }
}
