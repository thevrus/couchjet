# Takion transport and AV receive path

Scope: Takion UDP transport, AV packet formats, frame assembly, FEC, loss reporting, congestion and feedback packets, and every wait/buffer that adds latency. Session/ctrl handshake, crypto internals, PSN and decoding are out of scope.

Conventions
- "INFERRED" marks conclusions that are not confirmed on hardware.
- All multi-byte fields are big-endian (network order, `htons/htonl`) unless stated. Offsets are from byte 0 of the UDP datagram.
- Sequence-number comparison is serial-number arithmetic : `lt(a,b)` is true when `b-a` (in the wider signed type) is in `(0, 2^(bits-1))`; the exact half-space is false for both lt and gt. Implement for u16 and u32.

---------------------------------------------------------------------------------------------------

## 1. Takion connection and control transport

### 1.1 Transport facts
| Item | Value |
|---|---|
| Protocol | one UDP socket, `connect()`ed to the console |
| Console port | 9296 |
| Protocol version | 12 for PS5, 9 for PS4 (7 is legacy, still parseable) |
| Receive buffer | per-datagram 1500 bytes; any larger datagram is truncated |
| SO_RCVBUF | `0x19000` (102400) |
| MTU | negotiated outside Takion (the network test, see feature-specs.md); fallback in=out=1454, rtt 1000 us, dontfrag off |
| Big-message fragmentation MTU | `min(mtu_in, mtu_out) - 50`; first fragment `mtu-26`, later `mtu-25` payload bytes |
| DF bit | optional (`ip_dontfrag`), set per platform |
| Receiver window advertised | `a_rwnd = 0x19000` |
| Streams | outbound 0x64, inbound 0x64 |

The design is "VERY similar to SCTP, see RFC 4960". Terms (tag, cookie, TSN, cumulative ack, gap ack blocks, a_rwnd) are SCTP's.

### 1.2 Packet base types (low nibble of byte 0, mask 0x0f)
Bit 4 (0x10) of byte 0 on AV packets = `uses_nalu_info_structs`.

| Id | Name | Direction | MAC offset | key_pos offset |
|---|---|---|---|---|
| 0 | CONTROL (SCTP-like chunks) | both | 5 | 9 |
| 1 | FEEDBACK_HISTORY | client->console | 8 (see 5.2) | 4 |
| 2 | VIDEO | console->client | 0xa | 0xe |
| 3 | AUDIO (and haptics, v12) | console->client | 0xa | 0xe |
| 4 | HANDSHAKE | unused in code | - | - |
| 5 | CONGESTION | client->console | 7 | 0xb |
| 6 | FEEDBACK_STATE | client->console | 8 | 4 |
| 8 | CLIENT_INFO | unused in code | - | - |

GMAC size is 4 bytes, crypto block 16. Received packets of any other type are logged and dropped. FEEDBACK_* are only sent, never parsed.

### 1.3 CONTROL packet layout (byte 0 = 0x00)
Built by `takion_write_message_header`, the leading type byte is added by callers.

```
off  size  field
0x00 1     base type = 0 (CONTROL)
0x01 4     tag            (sender writes the PEER's tag: tag_remote; receiver requires == its own tag_local)
0x05 4     GMAC           (zero while computing; filled by the packet MAC)
0x09 4     key_pos (low 32 bits of the GCM key position; zeroed during GMAC computation)
0x0d 1     chunk_type
0x0e 1     chunk_flags
0x0f 2     length = payload_len + 4      (SCTP-style: includes the 4 chunk-header bytes)
0x11 ...   chunk payload (payload_len bytes)
```
Parse checks: datagram-1 >= 0x10; `tag == tag_local`; `(datagram_len - 1) == length + 0xc` i.e. `datagram_len == length + 0xd`; `payload_len = length - 4`.

GMAC key_pos handling: for CONTROL and CONGESTION the 4-byte key_pos field is zeroed while the GMAC is computed and restored afterward; for VIDEO/AUDIO it is not zeroed. The send path computes the GMAC just before sending; the receive path recomputes the packet MAC and compares 4 bytes; on mismatch the datagram is dropped and logged. If `gkcrypt_remote == NULL` the MAC is NOT checked; video/audio are then "postponed" (up to 32 packets) until crypt is set.
`key_pos` is reconstructed to 64 bits from the 32-bit field by a key-state request. AV payload is decrypted at `key_pos + 16`, i.e. after reorder-queue dispatch.

### 1.4 Chunk types


| Id | Name | Payload |
|---|---|---|
| 0 | DATA | seq(4) channel(2) zero(2) [data_type(1)] user_data |
| 1 | INIT | 0x10 bytes |
| 2 | INIT_ACK | 0x10 + 0x20 bytes |
| 3 | DATA_ACK | 0x0c + 4*gap_blocks |
| 0xa | COOKIE | 0x20 bytes |
| 0xb | COOKIE_ACK | empty |

### 1.5 Handshake (INIT / INIT_ACK / COOKIE / COOKIE_ACK)
Runs on the Takion thread before anything else (thread entry 1097-1108).

Local state before: `tag_local = random32`, `seq_num_local = tag_local`, `tag_remote = 0`.

1. **INIT** (client->console), total 0x21 bytes (`1 + 0x10 + 0x10`). Header: tag field = `tag_remote` = **0**, key_pos 0, chunk_type 1, flags 0, length 0x14. Payload:
   ```
   0x11 4  tag            = tag_local
   0x15 4  a_rwnd         = 0x19000
   0x19 2  outbound_streams = 0x64
   0x1b 2  inbound_streams  = 0x64
   0x1d 4  initial_seq_num  = seq_num_local (= tag_local)
   ```
   Sent raw (no MAC). Test confirms the datagram size `1+0x10+0x10` and tag at offset `1+0x10`.
2. **INIT_ACK** (console->client): expect exactly a datagram of >= 0x41 bytes (`1+0x10+0x10+0x20`); the receive buffer is that size so larger datagrams are truncated. Header tag must equal `tag_local`. Requires chunk_type 2 and chunk_flags 0. Payload: `tag(4) a_rwnd(4) outbound(2) inbound(2) initial_seq_num(4) cookie[0x20]`.
   - Reject if remote `tag == 0`.
   - Reject if `outbound==0 || inbound==0 || outbound > 0x64 || inbound < 0x64`.
   - `tag_remote = init_ack.tag` and **the initial expected data seq_num is `tag_remote`, not `initial_seq_num`** (commented-out alternative on 909).
   - The data reorder queue is created with 16 entries starting at that value.
3. **COOKIE** (client->console): 0x31 bytes: header tag = `tag_remote`, chunk_type 0xa, flags 0, length 0x24, payload = the 32 cookie bytes verbatim. Raw send.
4. **COOKIE_ACK**: datagram buffer is `1+0x10`=0x11 bytes. If byte 0xd (the chunk type) is INIT_ACK (a duplicate), read the next datagram instead. Require CONTROL, tag match, chunk_type 0xb, flags 0, empty payload.
5. `CONNECTED` event is emitted after the send buffer thread is started.

Retry/timeout: each wait for INIT_ACK and for COOKIE_ACK is `TAKION_EXPECT_TIMEOUT_MS = 5000`; up to `MAX_CONNECT_RESEND_TRIES = 3` resends of INIT and of COOKIE. Worst case ~15 s per phase. A stale/wrong datagram aborts the try with an error (no skipping), except the duplicate-INIT_ACK case above.

Optional PSN-socket prelude: `takion_read_extra_sock_messages` drains the shared socket for up to 1000 ms with 200 ms select slices before the handshake.

### 1.6 DATA chunk (reliable control messages, chunk_type 0)
Header flags: sender passes `chunk_flags` (1 for normal protobuf messages, 0 for the first fragment of the "big" message). Receiver only warns if flags != 1.

```
0x00 1  base type 0
0x01 4  tag  = tag_remote
0x05 4  GMAC
0x09 4  key_pos
0x0d 1  chunk_type = 0
0x0e 1  chunk_flags
0x0f 2  length = (9 + data_len) + 4          [first/normal segment]
0x11 4  seq_num            (TSN; starts at tag_local, +1 per DATA sent)
0x15 2  channel            (1 = ctrl/heartbeat/big, 2 = IDR/corrupt-frame requests)
0x17 2  zero
0x19 1  data_type          0=protobuf, 7=rumble, 9=pad info, 11=trigger effects
0x1a .. user data
```
`send_message_data_cont` (continuation fragments) omits the data_type byte: payload header is 8 bytes and `length = 8 + data_len + 4`. Sender: key_pos advance, seq_num from a mutex-guarded counter, the send path computes the GMAC, then the exact sent bytes are pushed to the send buffer.
Note the key_pos advance for a DATA send is `data_size + (data_size % 16)` which is not a round-up; reproduce only if you need byte-compatible key positions. INFERRED to be a protocol quirk.

Receive:
- Reject payload < 9 bytes. `seq_num = u32 @ payload+0`, `channel = u16 @ payload+4`, `zero_a = u16 @ payload+6` (warns if nonzero), `data_type = payload[8]`.
- Packet pushed into `data_queue` (u32 reorder queue, 16 entries, drop strategy END). Then `takion_flush_data_queue` pulls all in-order entries, delivers `DATA` events (unknown data_type: logged and dropped, 1410-1417), and **sends one DATA_ACK for the last pulled seq immediately** if any were pulled. No delayed-ack timer exists.
- Out-of-window packets (>= 16 ahead of head) are dropped (END strategy), relying on console retransmission. Old/duplicate packets are dropped.

### 1.7 DATA_ACK chunk (chunk_type 3)
Sent: control packet, flags 0, payload 0xc, length 0x10. The packet is a full control datagram of `1+0x10+0xc` = 0x1d bytes:
```
0x11 4  cumulative_seq_num  = last in-order DATA seq pulled
0x15 4  a_rwnd              = 0x19000
0x19 2  gap_ack_blocks = 0
0x1b 2  dup_tsns       = 0
```
Received: requires payload exactly `0xc + 4*gap_ack_blocks` (in practice a buffer of exactly 0xc is required, so only gap_blocks=0 passes; INFERRED); `dup_tsns != 0` only warns. Then the send buffer removes every send-buffer entry with `seq <= cumulative` (serial compare). Gap-ack blocks are not used for selective ack. A `DATA_ACK` event is emitted per acked seq.

### 1.8 Reliable send buffer and retransmit timing

| Constant | Value |
|---|---|
| Resend timeout | 200 ms since last send |
| Wakeup period when non-empty | 100 ms (`RESEND_TIMEOUT/2`) |
| Max resends per packet | 25, then give up and drop the packet (acks it locally, which also drops all lower seqs) |
| Capacity | 1024 packets; push beyond that fails with OVERFLOW (packet freed) |
| Duplicate seq push | rejected |

Mechanics: dedicated thread; waits without timeout when empty and is signaled when the first packet is pushed; when non-empty it wakes every 100 ms and resends any packet with `now - last_send_ms > 200` using the exact stored (already MAC'ed) bytes via a raw send. Effective retransmit delay is therefore 200 to ~300 ms (resolution 100 ms), a fixed RTO with no backoff and no RTT estimation (INFERRED from absence).
Only DATA chunks are buffered; congestion, feedback, AV, and DATA_ACK packets are fire-and-forget.
The buffer exists only after the handshake until the receive loop exits; senders race-guard via `send_buffer_active`; send after that returns `DISCONNECTED`.

### 1.9 Receive loop (Takion thread)
Single thread does: socket read, MAC verify, control handling, **video reorder/dispatch, and (via callbacks) decrypt, frame assembly, FEC, decode callback** (INFERRED). `select()` on socket + stop pipe with a timeout derived from the video reorder head wait; malloc per datagram then `realloc` to size.

---------------------------------------------------------------------------------------------------

## 2. AV packet header (video and audio)

Parsed by `av_packet_parse(v12, ...)` for v9/v12; v7 variant has the same fixed offsets.

### 2.1 Common header (offsets from datagram byte 0)
```
0x00 1  type|flags: low nibble 2=video 3=audio; bit4 (0x10) = uses_nalu_info_structs
0x01 2  packet_index   (u16, increments per AV packet of that stream; used by the reorder queue)
0x03 2  frame_index    (u16)
0x05 4  dword_2 (bit layout below)
0x09 1  codec          (audio must be 5; video test value 3; video receiver ignores it)
0x0a 4  GMAC           (zeroed when MAC computed)
0x0e 4  key_pos (low 32)
```
`dword_2`, big-endian u32:

| Field | Video | Audio |
|---|---|---|
| unit_index | bits 31..21 (`>>0x15 & 0x7ff`, 11 bits) | bits 31..24 (`>>0x18 & 0xff`) |
| units_in_frame_total | bits 20..10 (`>>0xa & 0x7ff`) + 1 | bits 23..16 (`>>0x10 & 0xff`) + 1 |
| units_in_frame_fec | bits 9..0 (`& 0x3ff`) | bits 15..0 (`& 0xffff`, packed, see 2.3) |
(v7 has the same video layout.) `units_in_frame_total` includes FEC units: source = total - fec.

### 2.2 Video-specific tail
```
0x12 2  word_at_0x18        (u16, unknown; stored only; test has the assert commented out)
0x14 1  adaptive_stream_index = byte >> 5   (profile index into the stream-info profile table; low 5 bits unknown)
0x15 .. (if bit4 set: 3 bytes of nalu-info structs, skipped) then payload
```
So payload starts at `0x15` (no nalu flag; verified by a 174-byte test packet whose data is packet+0x15 with size 0x99) or `0x18` (flag set; INFERRED then verified by real-video packet 2: 1424-byte packet, 1400-byte payload). The code also reads `byte_at_0x2c = data[0]` without consuming: ignore it. Minimum accepted video datagram: `datagram-1 >= 0x17+1` (the video header size is 0x17).

### 2.3 Audio-specific tail
```
0x12 1  unknown
(if bit4: +3 bytes nalu-info, skipped)
v9 : payload starts right after   (0x13, or 0x16 with the flag)
v12: 1 byte is_haptics = (value == 0x02), then payload
```
Min size: `datagram-1 >= 0x12+1` (v9) or `0x13+1` (v12).
`units_in_frame_fec` for audio is a packed word:
- `unit_size = word >> 8` (bytes per unit)
- `fec_units = (word >> 4) & 0xf`
- `source_units = word & 0xf`

Measured on a PS5 (fw 14.40, 2026-12-14): audio is always stereo, 48 kHz, 10 ms frames (header `02 10 0000bb80 000001e0 00000001`), 80-byte units (64 kbit/s), 1 source and 2 redundant units per packet. `audioEncoderProfile`, `audioChannels` and the video bitrate in the launch spec do not change it.

Checks: `fec + source == units_in_frame_total` and `data_size == unit_size * units_in_frame_total`.

### 2.4 Dispatch
- Video/audio disabled flags drop packets before reorder.
- **Audio and haptics bypass the reorder queue** and are delivered immediately.
- **Video goes through a 64-entry u16 reorder queue** keyed by `packet_index` (see 6.1). Queue start = `packet_index - unit_index` of the first video packet seen and strategy DROP_BEGIN (oldest dropped when full, and empty-queue rebase on a far jump).
- v12 haptics (is_haptics) use a separate receiver instance, own stats NULL.

### 2.5 Video profiles / adaptive stream index
`adaptive_stream_index` selects `profiles[idx]` (width, height, codec header bytes) received in stream info. On change (or first packet) the receiver switches profile and re-emits the header through the video sample callback with size and zero lost frames. Index >= profile count: packet dropped. Max 8 profiles.

---------------------------------------------------------------------------------------------------

## 3. Frame assembly and Reed-Solomon FEC (video)

### 3.1 FEC algorithm
- Code: Cauchy Reed-Solomon over GF(2^8) (INFERRED).
- Code: systematic Cauchy RS over GF(2^8): `matrix = cauchy_original_coding_matrix(k, m, w=8)`, word size 8.
- Decode: matrix decode with k, m, w=8, the Cauchy matrix, the erasure list and `size=unit_size`; erasures array is the list of missing unit indices, terminated by -1; indices 0..k-1 are data, k..k+m-1 are parity. On `res < 0` -> FEC_FAILED.
- Encode (for tests): matrix encode with the same matrix.
- Memory layout: units live at `frame_buf + unit_index * stride`, `stride = ceil16(unit_size)`. The coder sees `unit_size` bytes per unit. Rust: use any GF(2^8) Cauchy RS built on the original Cauchy coding matrix (matrix entry (i,j) = inverse of `i XOR (m+j)` in GF; INFERRED; check against the FEC vectors, see section 7).
- Equivalent notation: k = source units, m = fec units (`units_in_frame_fec`).

### 3.2 Unit size rules
Frame allocation is called with the first received packet of a new frame:
- Reject if `units_in_frame_total < units_in_frame_fec`.
- `units_source_expected = total - fec`; `units_fec_expected = max(fec, 1)`.
- `buf_size_per_unit = data_size` (this packet's decrypted payload length).
- For a video **source** unit (`unit_index < units_source_expected`): additionally `buf_size_per_unit += ntohs(first 2 bytes of payload)`. The first two bytes of every source unit are a big-endian "padding" count; the last source unit is shorter on the wire by exactly that padding, so `wire_len + padding = full unit_size`. FEC units are always full size.
- `stride = ceil16(buf_size_per_unit)`; reject zero size; reject `source+fec > UNIT_SLOTS_MAX = 512`.
- Whole frame buffer (`slots * stride + 64` padding) is `memset` to zero for every frame. That zero-fill is what makes short last-unit padding zero for FEC.

`put_unit` rejects: `unit_index >= total`, unit index >= slot count, empty payload, payload larger than `buf_size_per_unit`, duplicate unit; otherwise copies the payload to `unit_index*stride`, counts source vs fec received by `unit_index < source_expected`.

Frame payload extraction in `flush`: for each source unit in order, skip if missing, then `memmove` its bytes after the 2-byte padding header (`part = data_size - 2`) into a contiguous output; `data_size` of a unit received intact is its wire length; of a FEC-recovered unit it is `unit_size - padding_word` (padding >= unit_size is rejected and that unit is treated as missing).

### 3.3 When FEC is attempted and when a frame is abandoned
- Attempt: only at flush time and only if `units_source_received < units_source_expected`. Needs at least k total units (source + fec) which `flush_possible` guarantees.
- Flush triggers in the video receiver:
  1. After each `put_unit` of the current frame, if `flush_possible` (received source+fec >= source_expected) **or** the packet has `unit_index == total - 1`. Because the queue delivers in order and FEC units sit at the highest indices, this normally fires on the last packet of the frame (or earlier once any k units are present).
  2. When the first packet of a **newer frame_index** arrives and the previous frame was not flushed.
- A frame is "given up" when: (a) flush returns FEC_FAILED (not enough units, or decoder error) -> frame dropped (not decoded), see 4; (b) `alloc_frame`/`put_unit` errors (logged only); (c) flush FAILED result (no source units expected or already handled) -> dropped silently; (d) packets for frames older than `frame_index_cur` are discarded on arrival.
- **There is no timer** to abandon a stalled frame. A frame missing its last packet (and not recoverable earlier) is only flushed when the next frame's first packet arrives (INFERRED; costs up to one frame interval).
- Late units arriving after a flush are still `memcpy`ed and counted but never re-flushed (`frame_index_cur == frame_index_prev` guard). The `flushed` flag in the frame processor is never set to true after init, so it is effectively dead (INFERRED).
- Stats: at each new frame, the previous frame's `received` and `expected - received` unit counts are pushed into packet stats; these feed congestion reports (section 5.1).

### 3.4 Delivery and reference-frame logic (after flush)

- Slice parse (bitstream): if waiting for IDR: only an I slice clears the wait; P slices are skipped (not decoded, `frame_index_prev` advanced, IDR re-request rate-limited).
- P slice with reference frame `ref = cur - slice.reference_frame - 1` not in a 16-entry history: search older references (`i = reference_frame+1 .. 15`), patch the slice header reference by rewriting the slice's reference frame field, else count a lost frame and skip delivery. `0xff` means "no reference".
- Deliver through `video_sample_cb(frame, size, frames_lost, recovered)`; on success push frame index into the reference list.
- `frame_index_prev_complete` only advances on success; this value drives corrupt-frame ranges.

### 3.5 Audio "FEC"
Audio does not use Reed-Solomon in the receiver. Units are whole audio frames: source units are frames `frame_index + i`; FEC units are **redundant copies of earlier frames** with index `frame_index - fec_count + j`, delivered into the same jitter buffer and de-duplicated. At stream start (`frame_index_startup`, cleared once `frame_index > 0x8000`) redundant copies that would map below frame 0 are skipped. INFERRED; audio has no Reed-Solomon decode.

---------------------------------------------------------------------------------------------------

## 4. Corrupt-frame reporting and IDR request

Both are protobuf `tkproto.TakionMessage` sent as DATA chunks with `chunk_flags = 1`, `channel = 2`, data_type byte 0. Max 0x10 bytes encoded.

### 4.1 Corrupt frame
Message: `type = CORRUPTFRAME (5)`, `corrupt_payload` (field 6) `{ start: uint32 (field 1), end: uint32 (field 2) }`, frame indices are the 16-bit values zero-extended.
Wire bytes (INFERRED from proto2 encoding, nanopb emits in field order): `08 05 32 <len> 08 <varint start> 10 <varint end>`. Example start=5,end=7: `08 05 32 04 08 05 10 07`.

Triggers (both in the video receiver):
1. **Gap on new frame**: when frame N arrives that is newer than `frame_index_cur`, compute `next_expected = frame_index_prev_complete + 1`; if `N > next_expected` (serial compare) and not the special "frame 1 as the very first frame" case, send `(next_expected, N-1)`. This also fires for frames that were received but failed FEC earlier because `prev_complete` did not advance (INFERRED: a second report for the same range after an FEC failure).
2. **FEC failure at flush**: send `(prev_complete + 1, frame_index_cur)` unconditionally on FEC_FAILED.
Not reported: a missing reference frame (only counted in frames_lost, 315-323).

### 4.2 IDR request
Message: `type = IDRREQUEST (25)`, no other fields -> wire bytes `08 19` (INFERRED encoding). Same DATA chunk/channel as above.
Triggers: on FEC_FAILED **only if** `connect_info.enable_idr_on_fec_failure`: if not already waiting, send IDR request, set `waiting_for_idr`, stamp request time; otherwise rate-limited retry. A session-level API can also request an IDR.
Retry policy: while waiting, each time a frame is flushed or a P frame is skipped, `video_receiver_retry_idr_request` resends if `now - last_request >= VIDEO_IDR_RETRY_INTERVAL_MS = 1000`. It is not on a timer; it only runs when frames flush (INFERRED: if no frames arrive, no retries). While waiting, P frames are discarded, so display freezes until an I slice arrives.
Takion has no retransmit of lost video; the DATA chunk carrying the request is covered by the reliable send buffer (section 1.8).

---------------------------------------------------------------------------------------------------

## 5. Congestion, feedback state, feedback history packets

### 5.1 Congestion packet (type 5), 15 bytes, every 200 ms
Format:
```
0x00 1  0x05
0x01 2  word_0   (always 0)
0x03 2  received (u16, units/packets received since last report)
0x05 2  lost     (u16)
0x07 4  GMAC (zero before MAC)
0x0b 4  key_pos (low 32)
```
MAC computed with the key_pos field zeroed. Test vector in section 7.3.
Cadence: dedicated thread, a 200 ms timed wait; on each timeout read-and-reset stats and send. The wait is a plain 200 ms period (no jitter compensation).
Contents: `received/lost` are the sum of (a) per-video-frame unit counts pushed at frame boundaries and (b) audio `frame_index` sequence-gap accounting (`seq_received`, `seq_max - seq_min`). If `lost/total > packet_loss_max` the report is clamped so reported loss = `packet_loss_max`. Values are truncated to u16.

### 5.2 Feedback state packet (type 6), controller sticks + motion
Format:
```
0x00 1  0x06
0x01 2  state seq_num (u16, incremented per packet sent)
0x03 1  1   (number of states in packet: one)
0x04 4  key_pos (low 32, big-endian)
0x08 4  GMAC (over the whole packet with key_pos filled in)
0x0c .. payload (encrypted in place with keystream at key_pos+16)
```
Payload (plaintext): v9 = 0x19 bytes, v12 = 0x1c (version <=9 selects v9):
```
0x00 1  0xa0
0x01 6  gyro x,y,z      u16 LE each = 0xffff*(v-(-30))/60
0x07 6  accel x,y,z     u16 LE each = 0xffff*(v-(-5))/10
0x0d 4  quaternion      u32 LE compressed (3x9-bit components + index)
0x11 2  left_x   i16 as u16 BE
0x13 2  left_y
0x15 2  right_x
0x17 2  right_y
v12 only: 0x19 0x00, 0x1a 0x00, 0x1b 0x01
```
Cadence: sent when `controller_state_changed` and the sticks or motion differ from the last-sent state (button/trigger-only changes do not trigger a state packet; function `controller_state_equals_for_feedback_state`, 121-141, 299-300), **immediately on change** (the intended 8 ms minimum spacing `FEEDBACK_STATE_TIMEOUT_MIN_MS` is declared at 8 but never enforced, TODO at line 294); otherwise as a keepalive every `FEEDBACK_STATE_TIMEOUT_MAX_MS = 200 ms`.

### 5.3 Feedback history packet (type 1), button/touch events
```
0x00 1  0x01
0x01 2  history seq_num (u16 = number of the NEWEST event in the packet)
0x03 1  event_count (events in this packet; the console applies only that many of the newest, so a lower count can drop the oldest of a burst)
0x04 4  key_pos
0x08 4  GMAC
0x0c .. events (encrypted like state)
```

Events, newest first (buffer pushes at the front):
- Button: `0x80, id, [state]` (2 or 3 bytes) with ids: dpad up 0x80, down 0x81, left 0x82, right 0x83, L1 0x84, R1 0x85, L2 0x86 (3rd byte = analog value), R2 0x87 (analog), cross 0x88, moon 0x89, box 0x8a, pyramid 0x8b, for 3-byte ones state is 0xff down / 0 up; no third byte for: options 0x8c/0xac, share 0x8d/0xad, PS 0x8e/0xae, L3 0x8f/0xaf, R3 0x90/0xb0, touchpad 0x91/0xb1 (id with bit 5 (0x20) set = pressed).
- Touchpad: 5 bytes `0xd0|0xc0 (down|up), pointer_id&0x7f, x>>4, ((x&0xf)<<4)|(y>>8), y&0xff`.
Send policy: each event bumps the history seq; each event formats a packet with the new event plus up to the `FEEDBACK_HISTORY_RESEND_EVENT_COUNT = 8` before it, so 9 at most (buffer capacity 0x10), queued (max 0x40 packets) and sent as soon as the thread wakes. After the newest history packet, if nothing newer is queued, the same bytes are **re-sent with the same seq** at +20, +50, +100, +200 ms (`feedback_history_tail_ms`). Console applies only the delta by seq so duplicates are harmless. Not retransmitted via the Takion send buffer (UDP, one-shot plus the tail schedule).

---------------------------------------------------------------------------------------------------

## 6. Every wait, sleep, timer and buffer (latency-opportunity list)

### 6.1 Receive-path buffering and stalls (highest impact for video latency)
| # | Component | What | Duration/size | Notes |
|---|---|---|---|---|
| 1 | Takion | Video head-of-line wait: when the head packet_index is missing, ALL later video packets are held up to 16 ms (comment: "~1 frame at 60fps") before the gap is skipped | up to **16 ms per loss event**, starts when a gap is first seen and is not reset by later arrivals in the same burst | Biggest avoidable stall. INFERRED mitigation: do not reorder at the transport; place units by `unit_index` and let FEC decide. |
| 2 | Takion | `select` timeout equals remaining head wait, **rounded up to whole ms** | 0-1 ms extra | Use a monotonic timer with sub-ms precision |
| 3 | Takion | Video reorder queue 64 entries (DROP_BEGIN) | 64 packets | Larger than needed; bounds reorder depth |
| 4 | Takion | Data reorder queue 16 entries (DROP_END) | 16 | control path |
| 5 | Video receiver | No frame timeout: incomplete frame is flushed only on next frame's first packet | up to ~1 frame interval (INFERRED) | Add a deadline-based flush |
| 6 | Video receiver | Early flush when k of n units present or last unit index arrives | 0 | already good; FEC units are last, so with in-order data decode starts at the last source unit if no loss |
| 7 | Frame processor | Per-frame `memset` of whole frame buffer + `memmove` compaction at flush | CPU, O(frame) | Avoid zero-fill when no FEC needed |
| 8 | Takion | malloc+realloc per packet; queue entries heap-allocated | alloc | Pool buffers |
| 9 | Stream connection | Decrypt, assemble, FEC, **video sample callback on the Takion socket thread** | blocks socket reads while the callback runs (INFERRED) | Hand frames to another thread |
| 10 | Takion | SO_RCVBUF 102400 | kernel buffer | |
| 11 | Audio receiver | Audio waits for 3 frames before starting playback; buffers up to 8 | 3 frames x frame duration (frame_size from audio header; INFERRED 5-10 ms each) | Lower prefill reduces audio delay, trades glitches |
| 12 | Audio receiver | Loss concealment only when a newer frame is buffered, and if buffer holds >= 3 frames, only when the newest is >= 3 frames ahead | adds up to 3 frames when a frame is missing | tuning point |
| 13 | Audio receiver | Redundant copies delivered for loss recovery | none | no RS needed |

### 6.2 Timers and periodic senders
| # | Component | Interval | Purpose |
|---|---|---|---|
| 14 | Congestion | 200 ms | congestion report |
| 15 | Feedback sender | 200 ms max | feedback state keepalive |
| 16 | Feedback sender | 8 ms min spacing is NOT implemented | state sent immediately on change |
| 17 | Feedback sender | +20/+50/+100/+200 ms | history tail resends |
| 18 | Send buffer | 200 ms RTO, 100 ms wakeup, 25 tries | reliable DATA retransmit |
| 19 | Video receiver | 1000 ms | IDR re-request (only evaluated on frame flush) |
| 20 | Stream connection | 1000 ms | heartbeat protobuf (out-of-scope file, listed for completeness) |
| 21 | Takion | immediate | DATA_ACK, no delay timer |

### 6.3 Connection-time waits (not steady-state latency)
| # | Component | Duration |
|---|---|---|
| 22 | Takion | 5000 ms wait per INIT_ACK / COOKIE_ACK, 3 tries |
| 23 | Stream connection | 5000 ms state waits |
| 24 | Takion | up to 1000 ms drain of the PSN socket in 200 ms slices |
| 25 | Session | MTU fallback if the network test fails |

---------------------------------------------------------------------------------------------------

## 7. Test vectors

### 7.1 AV packet parse (v9 video)
Bytes (174; first 0x15 bytes are header):
```
02 00 2d 00 05 00 c0 1c 01 03 00 00 00 00 00 00
e4 10 03 67 00 29 f3 2f 98 f6 99 82 83 78 db 29
43 a9 e5 88 f2 11 04 20 e6 20 96 e9 06 ee 0d 27
a1 83 82 88 e6 21 49 02 75 74 32 5b f6 e9 dc 93
ea 31 88 0d 2b 4b 34 f9 ec 1b 26 cc bb bb 81 f2
d9 2d 8e a1 b9 e2 b3 ca b2 7d a3 31 f0 42 b7 b6
1e 8f 6d a2 70 46 fd 7e 9b 60 85 b0 ed 4f 20 b5
01 71 a9 aa 18 6b 2a 90 f3 a7 84 36 fd 6d 14 83
68 a3 9b 3a c8 d4 3a 31 a0 9b 61 de a7 ed 46 b4
a3 df 3f 44 8f ad 64 09 fc 7a e7 24 f0 d2 42 d3
57 5a 76 00 c5 e0 93 a9 f5 32 5d ee f7 9d
```
Expected: is_video; packet_index 45 (`00 2d`); frame_index 5; unit_index 6; units_in_frame_total 8; units_in_frame_fec 1; codec 3; adaptive_stream_index 0; data = packet+0x15; data_size 0x99. dword_2 = `00 c0 1c 01` = unit 6<<21 | (7)<<10 | 1.

### 7.2 Real video capture
A capture of 24 video packets (index 0..23). Each packet pairs the on-wire (encrypted) datagram with the expected decrypted payload. The checks: parse the AV header, assert `is_video`, assert `data_size` equals the expected payload length, decrypt at `key_pos + 16` (block size 16) and compare. Crypto setup for the capture: `handshake_key` `b3 14 88 57 b0 46 05 96 62 37 e0 55 b5 60 c4 06`, ecdh secret starting `aa bc 10 46 0d 6d ed 4b` and ending `5e 82 b4`, `crypt_index = 3`.
Decoded headers (first 0x18 bytes shown):
- pkt0 (126 B): `02 00 00 00 01 00 00 04 01 03 09 42 23 ba 00 00 00 80 03 98 00 84 94 fb` -> pidx 0, frame 1, unit 0 of 2 total (1 fec), codec 3, key_pos 0x80, payload at 0x15.
- pkt1 (129 B): `02 00 01 00 01 00 20 04 01 03 5a 8b 07 c4 00 00 01 00 00 00 00 23 ac 95` -> pidx 1, frame 1, unit 1 of 2, key_pos 0x100.
- pkt2 (1424 B): `12 00 02 00 02 00 00 44 01 03 c7 d7 ea d3 00 00 05 80 00 5e 00 00 00 32` -> flag 0x10 set (nalu info), frame 2, unit 0 of 18 (1 fec), key_pos 0x580, payload starts at 0x18.
- pkt3 (36 B) `12 00 03 00 02 00 20 44 ...` unit 1; pkt4 (1424 B) unit 2; pkt5 (163 B) unit 3 (all frame 2, key_pos 0xb10, 0xb30, 0x10c0).
Useful as an end-to-end check of: header offsets, key_pos high-word reconstruction, AES-CTR decrypt at `key_pos + 16`, and the 0x15 / 0x18 payload offset.

### 7.3 Congestion packet
Inputs `word_0=0x42, received=26, lost=10, key_pos=0x1e5`. Plain format:
`05 00 42 00 1a 00 0a 00 00 00 00 00 00 01 e5`
After GMAC (uses handshake key `54 65 4c 34 5c ac 56 b8 ea e6 15 2a de 1c e2 e8`, ecdh secret `00 34 f8 21 c7 d9 de a9 e9 11 ca 5a d6 7d 11 ce 4f 02 b1 ce 1e e7 c3 8d 54 39 fa 64 e3 db d8 0d`, crypt_index 2):
`05 00 42 00 1a 00 0a 64 8a 7c 74 00 00 01 e5` (GMAC = `64 8a 7c 74`).

### 7.4 Handshake as seen by a fake console
Datagram sizes: INIT = 0x21, COOKIE = 0x31. Fake INIT_ACK: a header with the client's `tag_local`, chunk 2, payload 0x30; payload `tag=0x1337, a_rwnd=0x19000, outbound=0x64, inbound=0x64, initial_seq=0x1337, cookie = 32 zero bytes`; total 0x41 bytes. Fake COOKIE_ACK: header with chunk 0xb, payload 0, 0x11 bytes. `protocol_version = 12`, crypt disabled. An empty datagram ends the receive loop; later `send_message_data` returns DISCONNECTED.

### 7.5 Send buffer
Capacity 0x30; random seq nums; 0x30 pushes succeed, the 0x31st returns OVERFLOW; random cumulative acks `ack = seq +/- [1..32]` removing all `seq <= ack` in serial order.

### 7.6 Sequence numbers
- u16: for every a, `b = a+1` gives `gt(b,a)`, `lt(a,b)`, not reverse; `b = a + 0xfff` likewise for all a; `gt(1, 0xfff5)` true, `gt(0xfff5, 1)` false.
- u32: `gt(1,0)`, `lt(0,1)`, `gt(1, 0xfffffff5)` true, reverse false.

### 7.7 Reorder queue
- Basic: size_exp 2 (4 slots), start 42, drop strategy END. Sequence: push 42, pull -> (42); push 42 again -> dropped via callback; push 46,45,44 then 43: pull fails until 43 arrives; push 47 into a full queue is dropped under END; switch to BEGIN, push 47: 43 is dropped, queue delivers 44,45,46,47 in order; then push 1337 into the now-empty queue: queue rebases; push 1338 then 2000 under BEGIN: 1338 is dropped, 2000 delivered.
- Drop: push 42,43,44; `drop(index 0)` fires callback once, head slot then not peekable/pullable; second drop no-op; `drop(2)` shrinks count to 2; push 42 again refills head and 42 then 43 are pulled.
Implementation notes: `pull` does not clear the `set` flag but new slots are cleared when the window extends; entries are indexed by `seq & (size-1)`.

### 7.8 FEC
- Harness: for each case, `stride = ceil16(unit_size)`, unit i copied to `buf + i*stride`, erased units overwritten with 0x42, FEC decode over `(frame_buffer, unit_size, stride, k, m, erasures, count)` must succeed and all k source units equal the reference.
- Case set: 64 cases of `{ k, m, erasures, units, unit_size }`. Distribution: (k=4,m=2,1400) x20, (5,2,1400) x4, (8,1,1400) x2, (3,2, unit sizes 1328..1400 in steps of 4) x ~30, and single cases (6,1), (7,2), (6,2), (6,4), (5,3), (4,3), (4,4) all at 1400. 57 cases have 2 erasures, 3 have 1, 2 have 3, 2 have 4. Unit sizes are multiples of 4 (INFERRED, may be required by word-wise region ops). Example: k=6, m=1, erasure {3}, unit_size 1400.

---------------------------------------------------------------------------------------------------

## 8. Uncertainties
- The Cauchy matrix construction is the original Cauchy coding matrix; confirm by running a Rust implementation against the FEC vectors in section 7.8 before relying on it.
- Protobuf wire bytes in section 4 are inferred from the protobuf schema.
- The effective DATA_ACK gap-block handling accepts only `payload == 0xc` bytes, which makes the `gap_ack_blocks_count` check effectively unreachable for non-zero counts; confirm on live traffic.
- Audio frame duration (affects prefill delay in 6.1 #11) is in the audio header from stream info (outside scope).
- Behavior of `word_at_0x18`, the low 5 bits of the byte at 0x14 (video) and audio byte at 0x12 is unknown.
- Key_pos advance quirk and the exact semantic of video `codec` (value 3 in tests) are unverified.
