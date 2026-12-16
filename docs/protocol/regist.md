# PlayStation Remote Play: Registration (PIN pairing)

Items that are not confirmed on hardware are marked **INFERRED**.
All test vectors in section 5 and the key/IV derivations in section 2 were cross-checked
by an independent Python reimplementation (HMAC-SHA256, AES-128-CFB128 via openssl). Those checks matched byte for byte (pre-10 payload ciphertext, PS4/PS5 regist bright, PS4/PS5 regist IV).

Scope: local-network PIN registration. The PSN "holepunch/RUDP" variant (no PIN) is specified briefly in section 6.

---------------------------------------------------------------------------

## 0. Targets

| Name | Value |
|---|---|
| PS4_UNKNOWN | 0 |
| PS4_8 | 800 |
| PS4_9 | 900 |
| PS4_10 | 1000 |
| PS5_UNKNOWN | 1000000 |
| PS5_1 | 1000100 |

A target is PS5 when `t >= 1000000`.
RP-Version strings: PS4_8 "8.0", PS4_9 "9.0", PS4_10 "10.0", PS5_1 "1.0", anything else NULL.

Everything below branches on `target < PS4_10` ("pre10": includes PS4_UNKNOWN=0, PS4_8, PS4_9) versus `>= PS4_10` (PS4_10, PS5_*).

---------------------------------------------------------------------------

## 1. Message sequence

Constants: port 9295, search request sleep 100 ms, search timeout 3000 ms, response timeout 3000 ms.

Sequence executed by `regist_thread_func`, non-PSN path:

1. Generate 16 random bytes `ambassador`. This is the per-registration nonce used by the crypto. Failure aborts.
2. Build the encrypted payload (section 1.3).
3. Build the HTTP request header (section 1.2), with Host/`HOST:` value `"10.0.2.15"` when no local addr is supplied. A random private IPv4 is fine.
4. Resolve `info.host` with `getaddrinfo`. If the host string contains `':'` family AF_INET6, otherwise AF_INET, `SOCK_DGRAM`.
5. **UDP search** on port 9295:
   - Create UDP socket to `host:9295`. In non-broadcast mode the socket is `connect()`ed and the request is `send()`; in broadcast mode (`info.broadcast`) `SO_BROADCAST` is set, the socket is bound to ANY:0 and `sendto_broadcast` is used.
   - Send the ASCII string **including its NUL terminator**: PS5 `"SRC3\0"`, PS4 `"SRC2\0"` (5 bytes). Only one datagram is sent; there is no retransmission.
   - Wait up to 3000 ms total for a datagram, reading up to 0xff bytes. Accept the first datagram with length >= 4 whose first 4 bytes equal `"RES3"` (PS5) or `"RES2"` (PS4). Other datagrams are ignored and the wait continues until the deadline. Remaining bytes are ignored (not parsed).
   - The sender's address (`recv_addr`, filled by `recvfrom`) is the address used for TCP.
6. Sleep 100 ms: the PS4 doesn't accept requests immediately. A stop request during the sleep means cancel.
7. **TCP connect** to `recv_addr`. Non-blocking socket, connect timeout 3000 ms. The port is whatever `recvfrom` returned, i.e. the console's UDP source port. **INFERRED**: this is 9295 (the same port the search went to), because no other TCP port is known. Treat TCP/9295 as the target and verify on hardware.
8. Send the HTTP header bytes, then the payload bytes, each with a 3000 ms timeout. Two separate sends on the same TCP stream (equivalent to one concatenated request).
9. Receive response (section 3).
10. Close TCP socket, emit event SUCCESS/FAILED/CANCELED. On success `host.console_pin = info.console_pin` is copied, a bookkeeping field not from the wire.

Pre-requisite on the console: the user must keep the PS5 "Link Device" or PS4 "Add Device" screen with the PIN code open; otherwise the search gets ECONNREFUSED. The PIN (`info.pin`, u32, decimal 8 digits typed by the user) is entered as a number (the test vectors use 13374201).

### 1.1 PS4 vs PS5 and per-firmware differences (summary table)

| Aspect | PS4_UNKNOWN/8/9 (pre10) | PS4_10 / PS4 unknown >=10 | PS5_* |
|---|---|---|---|
| UDP search probe / reply | `SRC2` / `RES2` | same | `SRC3` / `RES3` |
| HTTP path | PS4_8, PS4_9: `/sce/rp/regist`; **PS4_UNKNOWN(0) and PS4_10: `/sie/ps4/rp/sess/rgst`** | `/sie/ps4/rp/sess/rgst` | `/sie/ps5/rp/sess/rgst` (PS5_UNKNOWN and PS5_1) |
| `RP-Version:` header | PS4_8: none; PS4_9: `9.0` (sent when `target >= PS4_9`) | `10.0` | `1.0` for PS5_1; PS5_UNKNOWN has no version string, so do not use it |
| Payload crypto | pre10 scheme (2.2) | keys_0/keys_1 table scheme (2.3) | same scheme, PS5 tables |
| aeropause position | 16 bytes at 0x11c | 8+8 bytes at 0xc7 and 0x191 | same as PS4_10 |
| Inner header | `Client-Type: Windows` + `Np-Online-Id` or `Np-AccountId` | `Client-Type: <64 hex>` + `Np-AccountId` (always; the online id is dropped) | same as PS4_10 |
| HMAC key for IV | `hmac_key_ps4_pre10` (PS4_8, PS4_9) | `hmac_key_ps4` | `hmac_key_ps5` **only for exactly PS5_1**; PS5_UNKNOWN falls to default = `hmac_key_ps4`. Quirk; stick to PS5_1 |
| Response keys | `PS4-RegistKey`, `PS4-Mac`, `PS4-Nickname` | same | `PS5-RegistKey`, `PS5-Mac`, `PS5-Nickname` |

The actual `target` is chosen by the caller (the session code, out of scope). In the session code the default is `PS5_1` for PS5 and `PS4_10` for PS4.

### 1.2 HTTP request header

Exact text template:

```
POST <path> HTTP/1.1\r\n HTTP/1.1\r\n
HOST: <local_addr>\r\n
User-Agent: remoteplay Windows\r\n
Connection: close\r\n
Content-Length: <payload_size decimal>\r\n
```

Note the first line is literally `POST <path> HTTP/1.1\r\n HTTP/1.1\r\n`. A duplicated ` HTTP/1.1` sits on a continuation line (leading space). This matches the official client; reproduce it byte for byte. Header key `HOST` is upper case.

Then, only if `target >= PS4_9`: `RP-Version: <ver>\r\n`, then the terminating `\r\n`.
The header buffer is 0x100 bytes.

Example (PS5, payload 0x1e0+N bytes): `POST /sie/ps5/rp/sess/rgst HTTP/1.1\r\n HTTP/1.1\r\nHOST: 10.0.2.15\r\nUser-Agent: remoteplay Windows\r\nConnection: close\r\nContent-Length: <n>\r\nRP-Version: 1.0\r\n\r\n`.

### 1.3 Request body (payload) layout

Buffer is 0x400 bytes; minimum 0x1e0 else BUF_TOO_SMALL. `inner_header_off = 0x1e0`.

| Offset | Len | Content |
|---|---|---|
| 0x000 | 0x1e0 | filled with ASCII `'A'` (0x41) (can be random) |
| pre10: 0x11c | 16 | `aeropause_ps4_pre10(ambassador)` |
| >=10: 0x0c7 | 8 | `aeropause[8..16]` |
| >=10: 0x191 | 8 | `aeropause[0..8]` |
| 0x1e0 | M | AES-128-CFB128 encrypted inner header text (section 1.4), counter 0 |

Total body size = `0x1e0 + M`; that is the `Content-Length`.

For >=10 the table offsets are read from the filler bytes *before* the aeropause is written: `key_0_off = buf[0x18D] & 0x1F`, `key_1_off = buf[0] >> 3`. With the default `'A'` fill: `key_0_off = 0x41 & 0x1f = 1`, `key_1_off = 0x41 >> 3 = 8` (derived arithmetic). If you randomize the filler, you must keep `buf[0]` and `buf[0x18D]` in the final payload since the console must recompute these offsets. **INFERRED** (the console reading them; the client only proves the derivation). Safest: use 'A'.

### 1.4 Inner header plaintext (before encryption)

- Online-ID form (pre10 only, when an online id is given):
  `Client-Type: Windows\r\nNp-Online-Id: <id>\r\n`
- Account-ID form: `Client-Type: <ct>\r\nNp-AccountId: <b64>\r\n` where `<ct>` is `"Windows"` for pre10 or the constant 64-hex string
  `dabfa2ec873de5839bee8d3f4c0239c4282c07c25c6077a2931afcf0adc0d34f` for >=10, and `<b64>` = base64 of the 8-byte `psn_account_id` into a 16-byte buffer. **INFERRED**: standard base64 with `=` padding (12 chars).
- For >=10 the online-ID is always dropped, so only the account-id form is possible.
- Neither id present: INVALID_DATA.
- No trailing NUL is included: `M = inner_header_size` (the length of the formatted text).
- Encrypted in place with counter 0.

---------------------------------------------------------------------------

## 2. Cryptography

Primitives:

- **IV**: `HMAC-SHA256(key = hmac_key[16 bytes], msg = ambassador[16] || counter as u64 big-endian[8])`, take the **first 16 bytes**.
- **Cipher**: AES-128 in **CFB128** (full-block feedback), no padding, key = `bright` (16 bytes), IV as above; output length == input length; the AES key is set up for encryption in both directions (CFB uses the forward cipher to decrypt too).
- Encrypt and decrypt with the same `(bright, ambassador, counter)`. Registration always uses counter = **0** for both the request inner header and the response. So request and response share the same key and IV (keystream reuse is the protocol's design; do not "fix").
- `hmac_key` selection by `rpcrypt->target`:
  - `PS5_1` -> `hmac_key_ps5` = `46 46 87 b3 49 ca 8c e8 59 c5 27 0f 5d 7a 69 d6`
  - `PS4_8`, `PS4_9` -> `hmac_key_ps4_pre10` = `ac 07 88 83 c8 3a 1f e8 11 46 3a f3 9e e3 e3 77`
  - anything else -> `hmac_key_ps4` = `20 d6 6f 59 04 ea 7c 14 e5 57 ff c5 2e 48 8a c8`
  These 16-byte constants are small enough to copy (verified against the test vectors).
- For pre10 registration the crypto target is forced to PS4_9, so pre10 always uses the pre10 HMAC key regardless of the real version.

Crypto state is `{ target, bright[16], ambassador[16] }`. `ambassador` is the random 16 bytes the client generates in registration. `bright` is derived from the PIN (below).

### 2.1 Common table convention

All `keys_0` / `keys_1` tables are 512 byte arrays treated as a 16 x 32 matrix; entry `(i, off) = table[i*0x20 + off]`, i = 0..15, off = 0..0x1f. A derivation picks column `off` (a 5-bit value) and reads 16 bytes down the column.

### 2.2 Pre-10 (PS4 8.x/9.x)

`bright`:
```
regist_aes_key = 3f 1c c4 b6 dc bb 3e cc 50 ba ed ef 97 34 c7 c9
bright = regist_aes_key
bright[0] ^= (pin >> 24) & 0xff
bright[1] ^= (pin >> 16) & 0xff
bright[2] ^= (pin >> 8)  & 0xff
bright[3] ^=  pin        & 0xff
ambassador = the random nonce
```
`aeropause_ps4_pre10(ambassador)`, `echo_b` = `e1 ec 9c 3a dd bd 08 85 fc 0e 1d 78 90 32 c0 04`:
```
aeropause[i] = ((ambassador[i] - i - 0x29) as u8) ^ echo_b[i]      (all u8 wrapping)
```

### 2.3 >= 10 (PS4_10, PS5_1)

Tables used (each `[u8; 512]`, copy mechanically):

| Symbol | Used for |
|---|---|
| `ps4_keys_0` | `bright` derivation (PS4) |
| `ps5_keys_0` | `bright` derivation (PS5) |
| `ps4_keys_1` | `aeropause` (PS4) |
| `ps5_keys_1` | `aeropause` (PS5) |

Use a `static [u8; 512]` for each of the four. The PSN variants of the derivations use byte-identical tables, so one copy of each is enough.

Derivation:
```
if target < PS4_10: error INVALID_DATA
keys_0 = is_ps5 ? ps5_keys_0 : ps4_keys_0 ; key_0_off must be < 0x20 else INVALID_DATA
bright[i] = keys_0[i*0x20 + key_0_off]                                  for i in 0..16
bright[0xc] ^= (pin >> 24) & 0xff
bright[0xd] ^= (pin >> 16) & 0xff
bright[0xe] ^= (pin >> 8)  & 0xff
bright[0xf] ^=  pin        & 0xff
crypt.ambassador = ambassador, crypt.target = target

aeropause:
  keys_1 = is_ps5 ? ps5_keys_1 : ps4_keys_1
  wurzelbert (u8) = is_ps5 ? (-0x2d as u8 = 0xD3) : 0x29
  aeropause[i] = ((ambassador[i] ^ keys_1[i*0x20 + key_1_off]) + wurzelbert + i) as u8 (wrapping)
```
Note the PIN XOR bytes differ in position between pre10 (bytes 0..3) and >=10 (bytes 12..15). Note that `init_regist` for pre10 targets returns INVALID_DATA, so the two schemes cannot be mixed.

### 2.4 End-to-end pseudo-code (client side, non-PSN)

```
ambassador = random16()
if target < PS4_10:
    bright = pre10_bright(pin); aero = pre10_aeropause(ambassador)
    payload[0x11c..0x12c] = aero
else:
    payload = [0x41; 0x1e0]
    k0 = payload[0x18d] & 0x1f ; k1 = payload[0] >> 3
    bright = keys_0[col k0] with pin XOR at bytes 12..15
    aero = aeropause(ambassador, k1)
    payload[0xc7..0xcf] = aero[8..16] ; payload[0x191..0x199] = aero[0..8]
iv0 = HMAC_SHA256(hmac_key(target), ambassador || 0u64_be)[..16]
payload[0x1e0..] = AES128_CFB128_encrypt(bright, iv0, inner_header_plaintext)
```
Response: `plain = AES128_CFB128_decrypt(bright, iv0, response_body)` with the same bright/iv0.

---------------------------------------------------------------------------

## 3. Response handling and parsing

1. Read the HTTP response header from the TCP socket into a 1500 byte buffer (`buf[1500]`). The reader reads until the 4 byte sequence `\r\n\r\n`, with a state machine; per-wait timeout is derived from a 3000 ms deadline. Errors: buffer full without terminator -> BUF_TOO_SMALL; timeout -> TIMEOUT; peer closed -> DISCONNECTED; other recv error -> NETWORK. `header_size` = bytes up to and including `\r\n\r\n`; `received_size` can be larger (body bytes already received in the same recv).
2. Response parse: must start with exactly `"HTTP/1.1 "` (9 bytes) else INVALID_DATA; reads status code with `strtol(base 10)`; code 0 -> INVALID_DATA; the status line must be followed by more data; then header lines parsed as in 3.1.
3. If status != 200: log; look for header `RP-Application-Reason` (case-sensitive), parse as hex, and log the matching text. Result: UNKNOWN. Known reason codes: `0x80108b09` regist failed (probably wrong PIN), `0x80108b02` invalid PSN ID, `0x80108b10` remote in use, `0x80108b15` remote play crashed, `0x80108b11` RP-Version mismatch, `0x80108bff` unknown.
4. Read `Content-Length` (case-sensitive match) as an integer (base 0). Value 0 or missing -> `INVALID_RESPONSE`. `content_size > 1500 - header_size` -> BUF_TOO_SMALL.
5. Read from the socket until `buf_filled_size >= content_size + header_size`, separate 3000 ms deadline starting here. Timeout -> TIMEOUT; zero/err recv -> NETWORK; EAGAIN/EWOULDBLOCK is retried.
6. Decrypt body in place: decrypt with counter 0, where `payload_size = buf_filled_size - header_size`. The return value is **not** checked. Note it can exceed `content_size` if extra bytes were received (not trimmed; **INFERRED** harmless).
7. Parse the decrypted body as HTTP-style header lines.

### 3.1 Header parse semantics

Input: NUL-tolerant byte buffer (stops at the first `\0`). Lines are `Key: value` terminated by `\r` or `\n` (each of CR and LF counts as a terminator; consecutive ones produce empty "lines" that are skipped). Rules:
- Key ends at the first `:`; empty key -> INVALID_DATA. One optional single space after `:` is skipped. If the buffer ends right after `:` (or after the space) -> INVALID_DATA.
- A terminator reached before any `:` on a non-empty line -> INVALID_DATA.
- Empty value (terminator immediately after `: `) -> INVALID_DATA.
- **A final header whose line is not terminated by CR/LF is silently dropped.** Always terminate every line with `\r\n`.
- Keys are compared case-sensitively. Duplicate keys: all are processed in list order, which is **reverse of wire order** (entries are prepended), so with duplicates the *earliest* line is processed last and wins for overwrite-style fields.

### 3.2 Fields extracted

| Wire key | Dest field | Format / limits | Required |
|---|---|---|---|
| `AP-Ssid` | `ap_ssid` `char[0x30]` | string; if `len >= 0x30` log error and skip | no |
| `AP-Bssid` | `ap_bssid` `char[0x20]` | string; `len >= 0x20` skipped | no |
| `AP-Key` | `ap_key` `char[0x50]` | string; `len >= 0x50` skipped | no |
| `AP-Name` | `ap_name` `char[0x20]` | string; `len >= 0x20` skipped | no |
| `PS5-Nickname` / `PS4-Nickname` | `server_nickname` `char[0x20]` | string; `len >= 0x20` skipped; key depends on **target** | no |
| `PS5-RegistKey` / `PS4-RegistKey` | `rp_regist_key` `char[0x10]` | **hex string** -> bytes (even length, case-insensitive hex digits); up to 16 bytes allowed, shorter is zero padded (the field is zeroed first); odd length / non-hex / more than 32 hex chars -> logged, key zeroed, `regist_key_found` stays false | **yes** |
| `RP-KeyType` | `rp_key_type` `u32` | integer, base 0 (so `"0x.."` hex, `"0.."` octal, else decimal) | no (default 0) |
| `RP-Key` | `rp_key` `u8[0x10]` | hex string that must decode to **exactly 16 bytes** (32 hex chars), else logged and zeroed | **yes** |
| `PS5-Mac` / `PS4-Mac` | `server_mac` `u8[6]` | hex string decoding to **exactly 6 bytes** (12 hex chars, no separators), else zeroed | **yes** |
| `RP-SupportCmd` | (log only) | integer, base 0, logged | no |
| anything else | ignored (logged as unknown) | | |

The registered host record also carries the `target` and the PIN, both filled by the caller, not from the wire.
Failure if any of RegistKey, RP-Key, Mac is missing/invalid: INVALID_RESPONSE.
String copies use `strlen` and require a NUL, so values are plain text (the AP fields are normally empty/placeholder on newer consoles, **INFERRED**).

Outputs to persist for later streaming sessions: `rp_regist_key` (16 bytes, used as the "regist key"), `rp_key` (16 bytes, the "RP key"), `rp_key_type`, `server_mac`, `server_nickname`, and the `target`.

Note RegistKey is a hex string on the wire of the raw bytes, not the printable key text. **INFERRED** that later session code uses these raw 16 bytes (session code not in scope).

---------------------------------------------------------------------------

## 4. Errors and timeouts

| Stage | Timeout / condition | Result (error code) |
|---|---|---|
| random gen | fails | FAILED |
| payload format | buf < 0x1e0 -> BUF_TOO_SMALL; table/offset error -> INVALID_DATA; no ids -> INVALID_DATA | FAILED |
| request header format | `< 0` or `>= 0x100` | FAILED |
| getaddrinfo | non-zero | FAILED |
| UDP search | 3000 ms total without matching `RESx` -> TIMEOUT; `send` error -> NETWORK; ICMP refused on recv (ECONNREFUSED / WSAECONNRESET) -> NETWORK with the "keep Link Device / Add Device screen open" hint | FAILED |
| post-search sleep | 100 ms | canceled if stop requested |
| TCP connect | 3000 ms | FAILED (or CANCELED on stop) |
| TCP send header / payload | 3000 ms each | FAILED |
| response header | 3000 ms | FAILED; DISCONNECTED/NETWORK/BUF_TOO_SMALL per H |
| response not "HTTP/1.1 " or code==0 | | INVALID_DATA |
| HTTP status != 200 | | UNKNOWN; reason code logged if `RP-Application-Reason` present |
| Content-Length missing/0 | | INVALID_RESPONSE |
| content > 1500 - header | | BUF_TOO_SMALL |
| response body | 3000 ms deadline | TIMEOUT / NETWORK |
| parse | missing RegistKey/RP-Key/Mac | INVALID_RESPONSE |
| stop pipe | user cancel at any wait | CANCELED event |

Final events: canceled, failed, success. Wrong PIN manifests as HTTP non-200 (reason 0x80108b09) **or** as decrypt garbage (**INFERRED**: with a wrong PIN `bright` differs, the console cannot decrypt the inner header and replies non-200; the client cannot detect it other than through that reply).

Rust implementer notes: treat the HTTP-over-TCP exchange as `Connection: close`; read response header to `\r\n\r\n`, then exactly `Content-Length` body bytes.

---------------------------------------------------------------------------

## 5. Test vectors (copied exactly; all verified by independent reimplementation)

### 5.1 Registration vectors

Shared inputs:
- `ambassador` = `13 37 de ad be ef c0 ff ee 42 63 68 69 61 6b 69`
- `pin` = `13374201` (decimal u32)
- `psn_id` = `"TestUser1337"`

**aeropause_ps4_pre10**: the pre-10 aeropause of `ambassador` is
`0b e1 2f bb 4c 7c 99 4a 41 1e 2d 4c a4 19 f4 35`.

**pin_bright_ps4_pre10**: `init_regist_ps4_pre10(ambassador, pin)` -> `rpcrypt.bright` =
`3f d0 d6 4f dc bb 3e cc 50 ba ed ef 97 34 c7 c9`.

**request_payload_ps4_pre10**: build the payload for PS4_9 with `ambassador`, online id `TestUser1337` and PIN 13374201. Expected size = 530 (0x212 = 0x1e0 + 50) and bytes:
- bytes `0x000..0x11b` (284 bytes): `0x41`
- bytes `0x11c..0x12b` (16 bytes): `0b e1 2f bb 4c 7c 99 4a 41 1e 2d 4c a4 19 f4 35` (the aeropause above)
- bytes `0x12c..0x1df` (180 bytes): `0x41`
- bytes `0x1e0..0x211` (50 bytes, ciphertext):
  `f2 fd 4d dc 86 21 da 3d 9f 35 f3 df 82 58 65 08 6f b5 ee d1 1e dd dd aa 5a ce 28 df 2f 13 9c 0c 66 6f ec 1c 4a dc 85 1d 2b c7 77 72 08 b4 f3 37 58 64`
  Plaintext (50 bytes) = ASCII `Client-Type: Windows\r\nNp-Online-Id: TestUser1337\r\n`, key = bright from 5.1, IV = `82 d0 4e 57 4b 5b 5d 30 bf c0 bb 72 7b 57 55 97` (computed with the pre10 HMAC key and counter 0).

(There is no full >=10 payload vector. The >=10 pieces are covered by 5.2.)

### 5.2 Crypto vectors

**bright_ambassador_ps4_pre10**, target PS4_9 (auth flow, not registration, but shows the pre10 transform):
- nonce `43 09 67 ae 36 4b 1c 45 26 62 37 7a bf 3f e9 39`
- morning `d2 78 9f 51 85 a7 99 a2 44 52 77 9c 2b 83 cf 07`
- bright expected `a4 4e 2a 16 5e 20 d3 0f aa 11 8b c7 7c a7 dc 11`
- ambassador expected `1d a8 b9 1f 6e 26 64 2e bc 08 8b 00 4f 01 5b 52`

**bright_ambassador**, target PS4_10 (auth flow; requires the keys_a/keys_b tables, **not needed for registration**; listed for completeness; the tables are `keys_a_ps4`, `keys_a_ps5`, `keys_b_ps4` and `keys_b_ps5`, each `[u8; 0x70*0x20 = 3584]`):
- nonce `ae 92 e7 64 88 26 51 ef 89 01 8c fa 69 6c 69 38`
- morning `74 a5 9c 96 93 c2 08 3b a6 a8 4b a0 50 fa 8e 5a`
- ambassador expected `92 be e2 19 b9 d5 b1 ab c6 49 45 77 a4 21 e9 bd`
- bright expected `67 40 8c 5e 65 66 5a d2 91 a8 32 eb e2 d9 0a bb`

**iv_ps4_pre10**: `init_auth(PS4_9, nonce, morning)` with nonce/morning of the pre10 test above:
- IV(counter=0) = `06 29 be 04 e9 91 1c 48 b4 5c 02 6d b7 b7 88 46`
- IV(counter=0x0102030405060708) = `3f d0 83 0a c7 30 fc 56 75 2d be b8 2c 68 a7 04`

**iv_regist_ps4**: `init_regist(PS4_10, ambassador, key_0_off=0, pin=0)`, ambassador = `3e 7e 7a 82 59 73 ad ab 2f 69 43 46 bd 44 da b5`, IV(counter 0) = `ac 48 99 77 f9 2a c5 5b b9 09 3c 33 b6 11 3c 46`.

**iv_regist_ps5**: `init_regist(PS5_1, <same ambassador>, 0, 0)`, IV(counter 0) = `90 44 40 82 73 f8 04 4d ca 76 7b 5a 16 39 4d 64`.

**bright_regist_ps4**: `init_regist(PS4_10, ambassador = dc a1 c8 4d fe 50 d6 57 22 da 09 65 42 31 e7 c2, key_0_off = 0x1e, pin = 78703893)`, expected bright = `ed fc 1d c5 a2 fe 2d 7f 09 19 85 75 33 6c 13 16`.

**bright_regist_ps5**: same inputs with `PS5_1`, expected bright = `e2 9d 64 4c 14 1b 9d 61 74 31 a5 6d 34 cf c1 7f`.

**encrypt_ps4_pre10**: `init_auth(PS4_9, nonce, morning)` (pre10 nonce/morning), `encrypt(counter = 0x0102030405060708, in-place)`:
- a (5 bytes): in `13 37 c0 ff ee` -> `40 48 63 eb b4`
- b (16): in `df a8 a3 d2 6a d7 f3 4c 4f 87 4c eb 8c 57 fb 3f` -> `8c d7 00 c6 30 25 3a 18 15 20 eb 26 f7 ed ab 15`
- c (20): in `08 0d 80 c7 b2 2b 9f f3 e2 d7 c8 a5 b0 92 d5 00 8d e6 d7 74` -> `5b 72 23 d3 e8 d9 56 a7 b8 70 6f 68 cb 28 85 2a 06 a5 d2 e0`
- d (32): in `a1 06 91 1b 49 74 e0 73 03 e8 47 42 08 4d 83 4e f3 26 14 7b de 2d f6 7d 47 96 8c 3b 66 95 7e 5d` -> `f2 79 32 0f 13 86 29 27 59 4f e0 8f 73 f7 d3 64 9d 80 7e 90 d1 f5 d8 18 e7 be 16 29 fb 48 2b f8`

**decrypt_ps4_pre10**: same key setup, `decrypt(counter = 0x0102030405060708)`:
- a (4): `8d d2 1d fb` -> `de ad be ef`
- b (16): `eb 22 4e b7 73 94 6a 31 6e dd e5 87 29 dc d5 6b` -> `b8 5d ed a3 29 66 a3 65 34 7a 42 4a 52 66 85 41`
- c (20): `2b d8 1d 86 39 0e 2d d7 de 2d b5 bc ba 5e e9 78 ee c9 3b 18` -> `78 a7 be 92 63 fc e4 83 84 8a 12 71 c1 e4 b9 52 f2 bb cd 39`
- d (32): `2b 80 da a0 5e 8d 2e 1d e1 95 16 b1 ed d2 c3 8a b8 cc 6c 42 57 8d c5 7d f1 5c 04 42 97 25 3a 91` -> `78 ff 79 b4 04 7f e7 49 bb 32 b1 7c 96 68 93 a0 86 a6 56 38 79 2a a8 03 67 9b f2 82 2d 1a 08 29`

Test-vector gaps: no vector for a full >=10 request payload, `aeropause` (>=10) or response parsing. Suggested self-made checks: re-implement `aeropause` and the PS4/PS5 regist derivation and compare with the `bright_regist` and `iv_regist` vectors above. The response parser has no vectors.

---------------------------------------------------------------------------

## 6. Registration through PSN (no PIN)

Implemented for PS5 and PS4; the PS4-over-PSN pairing path is wired through the apps but has not been checked against a live PS4. Not yet checked against a console as a pairing of its own (every `rp play --psn` session runs the same exchange).

**Inputs.** A PSN session with the console and the first hole punched (`rp_psn::Remote::punch`). `Remote::regist_secret()` gives `customData1` (published by the console to the session), `data1` and `data2` (the random values this client sent with the start command) and the 8-byte account id. These stand in for the PIN.

**Request.** `Request::new_psn` (`crates/rp-proto/src/console/regist.rs`) builds the same header and payload as section 1, with the PSN derivation: `customData1` is encrypted as the regist cipher does at counter 0 with bright=`data1`, ambassador=`data2` (AES-CFB128), and XORed into the `keys_0` column instead of the PIN, and the PSN aeropause (`aeropause[i] = ((ambassador[i] - i + w) as u8) ^ keys_1[i*0x20+off]`, `w` = 0x2B for PS5, -0x29 for PS4). The identity is always the account id. The Host header names the local address of the punched socket (`DEFAULT_LOCAL_ADDR` if it cannot be read). `new_psn` refuses targets below `PS4_10`; the engine asks for the console's own newest target, so this path serves a PS4 as well as a PS5 (the PS4-over-PSN path is wired through the apps but not yet checked against a live PS4).

**Transport.** One RUDP exchange on the punched socket (`RudpChannel`): INIT and COOKIE handshake, the request as one session message, the whole response in one datagram, then an ack and the console's FINISH. The response is parsed as in section 3.

**Two callers, one helper.** `regist_on` in `crates/rp-core/src/engine/reach/psn.rs` runs the steps above for both:
- `rp play --psn`: the session request and control login follow on the same channel. The keys live only for that session.
- `rp_core::register_remote` (`rp psn register`): stops after registration. No session request and no control connection. It returns the keys together with the link, and the caller saves the keys before it drops the link (dropping leaves the PSN session, a network call a second Ctrl-C could cut short). `RegistFile::from_result` turns the result into a normal `.regist` file (target, nickname, MAC, both keys), saved by `RegistFile::save` like a PIN pairing.

**Existing pairings.** Without `--replace` the CLI checks twice. Before PSN it refuses, with nothing changed, when a `.regist` file has the typed console name as its nickname. The MAC is known only from the console's answer, so the MAC check runs after the console has registered this device. A clash then (same MAC, or the console's own nickname) leaves the old file untouched and writes the new keys to a side file, `<mac>.regist.new` (`.new2`... if taken), created new with mode 0600 (`RegistFile::save_aside`). Readers look only at `.regist` files, so the side file is unused until a person moves the old pairing out and renames it. A failed save goes to the side file too. With `--replace`, `save` moves older files for the same MAC to `.bak`. A file for another console that only shares the nickname is left as it is.

**Errors.** No RUDP answer is "console unreachable". An HTTP error from the console is reported as "The console did not accept this PSN account for Remote Play" with the code and reason from section 4.

**Open questions** (need a console):
- Do PSN-registered keys work for a LAN TCP session (`rp play <ip> <file>`), or only through PSN?
- Does each registration add a new linked-device entry on the PS5 (Settings > System > Remote Play), so repeated runs pile up entries, or does the console reuse one per account and device?

Unused by registration: the inverse of `aeropause` (note it uses the PSN formula: `ambassador[i] = ((aeropause[i] ^ k) + i - w)`, so it inverts the PSN aeropause, not the plain one).

---------------------------------------------------------------------------

## 7. Checklist for the Rust port

1. Constants: 4 tables x 512 B (`ps4_keys_0`, `ps5_keys_0`, `ps4_keys_1`, `ps5_keys_1`), `echo_b`, `regist_aes_key`, 3 HMAC keys, `client_type` string.
2. Crates: `hmac` + `sha2` (HMAC-SHA256), `aes` + `cfb-mode` (or `cipher`'s CFB128 full-block variant), `rand`, `base64` (account ID).
3. Implement `iv(ambassador, counter)`, `crypt(bright, iv, data)` (same function both ways with CFB decrypt/encrypt, **not** CTR/CBC).
4. Implement payload builder (1.3/1.4) and the three derivations (2.2, 2.3).
5. UDP SRC2/SRC3 -> RES2/RES3 probe, 100 ms sleep, TCP connect, send, read response, decrypt (counter 0), parse (3.1/3.2).
6. Validate against 5.1 and 5.2 vectors before touching hardware.
