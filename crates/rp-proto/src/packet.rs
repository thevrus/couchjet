//! What every Takion packet layer shares: packet types, the header layout (MAC and key_pos
//! offsets, AV header sizes, the audio codec byte), sealing, serial-number arithmetic and key
//! position reconstruction. A leaf module: it imports nothing from the crate.

pub const PACKET_TYPE_CONTROL: u8 = 0;
pub const PACKET_TYPE_FEEDBACK_HISTORY: u8 = 1;
pub const PACKET_TYPE_VIDEO: u8 = 2;
pub const PACKET_TYPE_AUDIO: u8 = 3;
pub const PACKET_TYPE_HANDSHAKE: u8 = 4;
pub const PACKET_TYPE_CONGESTION: u8 = 5;
pub const PACKET_TYPE_FEEDBACK_STATE: u8 = 6;
pub const PACKET_TYPE_CLIENT_INFO: u8 = 8;
pub const PACKET_BASE_TYPE_MASK: u8 = 0x0f;
/// GMAC bytes carried on the wire.
pub const GMAC_SIZE: usize = 4;

/// AV header sizes, counted after the type byte.
pub const V9_HEADER_SIZE_VIDEO: usize = 0x17;
pub const V9_HEADER_SIZE_AUDIO: usize = 0x12;
pub const V12_HEADER_SIZE_VIDEO: usize = 0x17;
pub const V12_HEADER_SIZE_AUDIO: usize = 0x13;
pub const V7_HEADER_SIZE_BASE: usize = 0x12;
pub const V7_HEADER_SIZE_VIDEO_ADD: usize = 0x3;
pub const V7_HEADER_SIZE_NALU_INFO_STRUCTS_ADD: usize = 0x3;

/// Audio codec byte (Opus), both what the console sends and what it accepts from the mic.
pub const AUDIO_CODEC: u8 = 5;

/// An encrypted payload starts this far into the key stream after its packet's key_pos.
pub(crate) const PAYLOAD_KEY_OFFSET: u64 = 16;

/// Per-direction packet crypto. `gkcrypt` implements this.
pub trait PacketCrypto {
    /// 4-byte GMAC over `data` at key position `key_pos`.
    fn gmac(&mut self, key_pos: u64, data: &[u8]) -> [u8; GMAC_SIZE];
    /// XOR the keystream starting at `key_pos` into `buf` (the same
    /// operation encrypts).
    fn decrypt(&mut self, key_pos: u64, buf: &mut [u8]);
}

/// Crypto disabled: zero MAC, identity transform. For tests and `enable_crypt = false` sessions.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCrypto;

impl PacketCrypto for NoCrypto {
    fn gmac(&mut self, _key_pos: u64, _data: &[u8]) -> [u8; GMAC_SIZE] {
        [0; GMAC_SIZE]
    }
    fn decrypt(&mut self, _key_pos: u64, _buf: &mut [u8]) {}
}

/// A datagram too short for its header, or of a base type without a MAC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketError {
    BufTooSmall,
    UnknownType,
}

/// Offsets of the MAC and the big-endian key_pos fields for a base type.
fn mac_and_key_pos_offsets(base_type: u8) -> Option<(usize, usize)> {
    match base_type {
        PACKET_TYPE_CONTROL => Some((5, 9)),
        PACKET_TYPE_FEEDBACK_HISTORY | PACKET_TYPE_FEEDBACK_STATE => Some((8, 4)),
        PACKET_TYPE_VIDEO | PACKET_TYPE_AUDIO => Some((0xa, 0xe)),
        PACKET_TYPE_CONGESTION => Some((7, 0xb)),
        _ => None,
    }
}

/// Base type and field offsets, checked against the length of `buf`.
fn layout(buf: &[u8]) -> Result<(u8, usize, usize), PacketError> {
    let base = *buf.first().ok_or(PacketError::BufTooSmall)? & PACKET_BASE_TYPE_MASK;
    let (mo, ko) = mac_and_key_pos_offsets(base).ok_or(PacketError::UnknownType)?;
    if buf.len() < mo + GMAC_SIZE || buf.len() < ko + 4 {
        return Err(PacketError::BufTooSmall);
    }
    Ok((base, mo, ko))
}

/// The low 32 bits of the key position carried in a packet.
pub(crate) fn read_key_pos_low(buf: &[u8]) -> Result<u32, PacketError> {
    let (_, _, ko) = layout(buf)?;
    Ok(be32(&buf[ko..]))
}

/// Zeroes the MAC field, computes the GMAC (with
/// the key_pos field zeroed for CONTROL and CONGESTION) and writes it into the packet.
/// Returns `(new_mac, old_mac)`. With `crypt = None` the MAC field is left zeroed.
pub fn packet_mac<C: PacketCrypto + ?Sized>(
    crypt: Option<&mut C>,
    buf: &mut [u8],
    key_pos: u64,
) -> Result<([u8; GMAC_SIZE], [u8; GMAC_SIZE]), PacketError> {
    let (base, mo, ko) = layout(buf)?;
    let mut old = [0u8; GMAC_SIZE];
    old.copy_from_slice(&buf[mo..mo + GMAC_SIZE]);
    buf[mo..mo + GMAC_SIZE].fill(0);
    if let Some(crypt) = crypt {
        let zero_kp = base == PACKET_TYPE_CONTROL || base == PACKET_TYPE_CONGESTION;
        let mut kp_tmp = [0u8; 4];
        if zero_kp {
            kp_tmp.copy_from_slice(&buf[ko..ko + 4]);
            buf[ko..ko + 4].fill(0);
        }
        let mac = crypt.gmac(key_pos, buf);
        buf[mo..mo + GMAC_SIZE].copy_from_slice(&mac);
        if zero_kp {
            buf[ko..ko + 4].copy_from_slice(&kp_tmp);
        }
    }
    let mut new = [0u8; GMAC_SIZE];
    new.copy_from_slice(&buf[mo..mo + GMAC_SIZE]);
    Ok((new, old))
}

/// Seals a client packet that carries an encrypted payload (feedback, mic audio): writes the low
/// 32 bits of `key_pos`, encrypts `buf[payload_offset..]` at `key_pos + 16`, then GMACs the
/// whole packet with key_pos present and writes the tag.
pub(crate) fn seal<C: PacketCrypto + ?Sized>(
    crypt: &mut C,
    buf: &mut [u8],
    payload_offset: usize,
    key_pos: u64,
) -> Result<(), PacketError> {
    let (_, _, ko) = layout(buf)?;
    buf[ko..ko + 4].copy_from_slice(&(key_pos as u32).to_be_bytes());
    crypt.decrypt(key_pos + PAYLOAD_KEY_OFFSET, &mut buf[payload_offset..]);
    packet_mac(Some(crypt), buf, key_pos).map(|_| ())
}

/// Big-endian reads from the front of `b`. Panic when `b` is too short, like indexing.
pub(crate) fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

pub(crate) fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

// ---------------------------------------------------------------------------------------------
// Serial-number arithmetic (RFC 1982). Exactly half the space apart is neither
// less nor greater.

pub fn seq16_lt(a: u16, b: u16) -> bool {
    if a == b {
        return false;
    }
    let d = b as i32 - a as i32;
    (a < b && d < 0x8000) || (a > b && -d > 0x8000)
}

pub fn seq16_gt(a: u16, b: u16) -> bool {
    if a == b {
        return false;
    }
    let d = b as i32 - a as i32;
    (a < b && d > 0x8000) || (a > b && -d < 0x8000)
}

pub fn seq32_lt(a: u32, b: u32) -> bool {
    if a == b {
        return false;
    }
    let d = b as i64 - a as i64;
    (a < b && d < 0x8000_0000) || (a > b && -d > 0x8000_0000)
}

pub fn seq32_gt(a: u32, b: u32) -> bool {
    if a == b {
        return false;
    }
    let d = b as i64 - a as i64;
    (a < b && d > 0x8000_0000) || (a > b && -d < 0x8000_0000)
}

// ---------------------------------------------------------------------------------------------
// Key position reconstruction

/// Rebuilds the 64-bit GCM key position from the 32-bit field carried in packets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyState {
    prev: u64,
}

impl KeyState {
    pub fn new() -> Self {
        Self { prev: 0 }
    }

    /// Extend `low` to 64 bits; store it only if `commit` (after the MAC verified).
    pub fn request_pos(&mut self, low: u32, commit: bool) -> u64 {
        let prev_low = self.prev as u32;
        let mut high = (self.prev >> 32) as u32;
        if seq32_gt(low, prev_low) && low < prev_low {
            high = high.wrapping_add(1);
        } else if seq32_lt(low, prev_low) && low > prev_low && high != 0 {
            high -= 1;
        }
        let res = ((high as u64) << 32) | low as u64;
        if commit {
            self.prev = res;
        }
        res
    }

    pub fn commit(&mut self, pos: u64) {
        self.prev = pos;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records what it was asked to do.
    #[derive(Default)]
    struct Rec(Vec<(u64, Vec<u8>)>);

    impl PacketCrypto for Rec {
        fn gmac(&mut self, key_pos: u64, data: &[u8]) -> [u8; GMAC_SIZE] {
            self.0.push((key_pos, data.to_vec()));
            [1, 2, 3, 4]
        }
        fn decrypt(&mut self, key_pos: u64, buf: &mut [u8]) {
            self.0.push((key_pos, buf.to_vec()));
            buf.fill(0xee);
        }
    }

    #[test]
    fn seal_writes_key_pos_encrypts_then_macs() {
        let mut buf = [0u8; 20 + 8];
        buf[0] = PACKET_TYPE_AUDIO;
        let mut c = Rec::default();
        seal(&mut c, &mut buf, 20, 0x1_0000_0020).unwrap();
        assert_eq!(c.0[0], (0x1_0000_0030, vec![0; 8]), "payload encrypted 16 past key_pos");
        let (pos, hashed) = &c.0[1];
        assert_eq!(*pos, 0x1_0000_0020);
        assert_eq!(&hashed[10..14], &[0; 4], "tag zero while hashing");
        assert_eq!(&hashed[14..18], &[0, 0, 0, 0x20]);
        assert_eq!(hashed[20], 0xee, "MAC covers the encrypted payload");
        assert_eq!(&buf[10..14], &[1, 2, 3, 4]);

        let mut fb = [0u8; 0xc + 2];
        fb[0] = PACKET_TYPE_FEEDBACK_STATE;
        seal(&mut Rec::default(), &mut fb, 0xc, 7).unwrap();
        assert_eq!((&fb[4..8], &fb[8..12]), (&[0, 0, 0, 7][..], &[1, 2, 3, 4][..]));
    }
}
