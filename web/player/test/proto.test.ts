import { test, expect } from 'vitest';
import * as P from '../src/proto.js';

const hex = (u8: Uint8Array): string =>
  Array.from(u8, (b) => b.toString(16).padStart(2, '0')).join(' ');
const bytes = (s: string): Uint8Array =>
  new Uint8Array(s.trim().split(/\s+/).map((h) => parseInt(h, 16)));

test('CONTROLLER golden bytes (3.7)', () => {
  const out = P.encodeController(1, {
    buttons: 0x1041, leftX: -32767, leftY: 32767, rightX: 0, rightY: 256, l2: 255, r2: 0,
  });
  expect(hex(out)).toBe('30 00 01 00 41 10 00 00 01 80 ff 7f 00 00 00 01 ff 00 00 00');
});

test('FRAGMENT golden header decodes and re-encodes (3.7)', () => {
  const golden = bytes(`01 01 02 00 04 03 02 01 00 80 98 28 17 65 06 00
    fa 00 00 00 20 4e 00 00 01 00 02 00 ff ff 00 00`);
  const f = P.decodeFragment(golden)!;
  expect(f.key).toBe(true);
  expect(f.configId).toBe(2);
  expect(f.frameSeq).toBe(0x01020304);
  expect(f.arrivalUs).toBe(1800000000000000);
  expect(f.agentDelayUs).toBe(250);
  expect(f.auLen).toBe(20000);
  expect(f.fragIndex).toBe(1);
  expect(f.fragCount).toBe(2);
  expect(f.frameIndex).toBe(65535);
  expect(f.payload.length).toBe(0);
  expect(hex(P.encodeFragment(f))).toBe(hex(golden));
  // Its payload would be the last 3648 bytes of the AU.
  expect(20000 - P.FRAG_PAYLOAD).toBe(3648);
});

test('PING golden bytes (3.7)', () => {
  expect(hex(P.encodePing(1800000000000123)))
    .toBe('20 00 00 00 00 00 00 00 7b 80 98 28 17 65 06 00');
});

test('IDR_REQUEST and DECODED_OK golden bytes (3.7)', () => {
  expect(hex(P.encodeIdrRequest(1, 2, 7))).toBe('21 01 02 00 07 00 00 00');
  expect(hex(P.encodeDecodedOk(2, 8))).toBe('22 02 00 00 08 00 00 00');
});

test('CONFIG decodes codec string and header', () => {
  const codec = 'avc1.4d4020';
  const header = [0, 0, 0, 1, 0x67, 0x4d, 0x40, 0x20, 0, 0, 0, 1, 0x68, 0xee];
  const u8 = new Uint8Array(12 + codec.length + header.length);
  const v = new DataView(u8.buffer);
  v.setUint8(0, 0x10); v.setUint8(1, 3); v.setUint8(2, 0); v.setUint8(3, 60);
  v.setUint16(4, 1280, true); v.setUint16(6, 720, true);
  v.setUint8(8, codec.length); v.setUint16(10, header.length, true);
  u8.set([...codec].map((c) => c.charCodeAt(0)), 12);
  u8.set(header, 12 + codec.length);
  const c = P.decodeConfig(u8.buffer)!;
  expect({ id: c.configId, codec: c.codecString, w: c.width, h: c.height, fps: c.fps })
    .toEqual({ id: 3, codec, w: 1280, h: 720, fps: 60 });
  expect([...c.header]).toEqual(header);
  expect(P.decodeConfig(u8.slice(0, 11).buffer)).toBeNull();
});

test('PONG, AGENT_STATS and STATE decode', () => {
  const pong = new Uint8Array(32);
  const pv = new DataView(pong.buffer);
  pong[0] = 0x11;
  pv.setBigUint64(8, 10n, true); pv.setBigUint64(16, 20n, true); pv.setBigUint64(24, 30n, true);
  expect(P.decodePong(pong.buffer)).toEqual({ t0: 10, t1: 20, t2: 30 });

  const st = new Uint8Array(24);
  const sv = new DataView(st.buffer);
  st[0] = 0x12;
  [1, 2, 3, 4, 5].forEach((x, i) => sv.setUint32(4 + i * 4, x, true));
  expect(P.decodeAgentStats(st.buffer)).toEqual({
    framesSubmitted: 1, framesSent: 2, framesDropped: 3, idrRequests: 4, bufferedAmount: 5,
  });

  const text = new TextEncoder().encode('no route');
  const s = new Uint8Array(4 + text.length);
  s[0] = 0x13; s[1] = 5; s[2] = text.length; s.set(text, 4);
  expect(P.decodeState(s.buffer)).toEqual({ state: 5, name: 'ended', text: 'no route' });
});

test('CLIENT_STATS layout', () => {
  const out = P.encodeClientStats({
    worker: true, hardware: false, synced: true,
    framesReceived: 1, framesDecoded: 2, framesDrawn: 3, framesDropped: 4, decodeErrors: 5,
    offsetUs: -1234, rttUs: 900,
    stages: {
      agent: { p50: 10, p95: 11 }, net: { p50: -20, p95: 21 }, decode: { p50: 30, p95: 31 },
      draw: { p50: 40, p95: 41 }, total: { p50: 50, p95: 51 },
    },
  });
  expect(out.length).toBe(76);
  const v = new DataView(out.buffer);
  expect(out[0]).toBe(0x23);
  expect(out[1]).toBe(0b101);
  expect([4, 8, 12, 16, 20].map((o) => v.getUint32(o, true))).toEqual([1, 2, 3, 4, 5]);
  expect(v.getBigInt64(24, true)).toBe(-1234n);
  expect(v.getUint32(32, true)).toBe(900);
  const st: number[] = [];
  for (let o = 36; o < 76; o += 4) st.push(v.getInt32(o, true));
  expect(st).toEqual([10, 11, -20, 21, 30, 31, 40, 41, 50, 51]);
  // No data yet: stages are 0.
  const empty = P.encodeClientStats({ stages: {} });
  expect([...empty.subarray(36)].every((b) => b === 0)).toBe(true);
});
