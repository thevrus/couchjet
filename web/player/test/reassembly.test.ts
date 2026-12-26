import { test, expect } from 'vitest';
import { FRAG_PAYLOAD, decodeFragment, encodeFragment } from '../src/proto.js';
import type { Fragment } from '../src/proto.js';
import { Reassembler, seqAfter } from '../src/reassembly.js';
import type { DeliveredFrame } from '../src/reassembly.js';

const HEADER = new Uint8Array([0, 0, 0, 1, 0x67, 0, 0, 0, 1, 0x68]);

// An AU whose byte i is (seq + i) & 0xff, cut into wire fragments.
function frags(
  seq: number, len: number,
  { key = false, configId = 1, arrivalUs = 1000, delays = [] as number[] } = {},
): { au: Uint8Array; out: Fragment[] } {
  const au = new Uint8Array(len).map((_, i) => (seq + i) & 0xff);
  const count = Math.max(1, Math.ceil(len / FRAG_PAYLOAD));
  const out: Fragment[] = [];
  for (let i = 0; i < count; i++) {
    const payload = au.subarray(i * FRAG_PAYLOAD, Math.min(len, (i + 1) * FRAG_PAYLOAD));
    out.push(decodeFragment(encodeFragment({
      key, configId, frameSeq: seq, arrivalUs, agentDelayUs: delays[i] ?? 100,
      auLen: len, fragIndex: i, fragCount: count, frameIndex: seq & 0xffff,
    }, payload))!);
  }
  return { au, out };
}

function fresh(): Reassembler {
  const r = new Reassembler();
  r.setConfig(1, HEADER);
  return r;
}

function feed(
  r: Reassembler, list: Fragment[],
  opts?: { decodeQueueSize?: number; recvUs?: number },
): { delivered: DeliveredFrame[]; idr: number[] } {
  const results = list.map((f) => r.push(f, opts));
  return {
    delivered: results.flatMap((x) => (x.deliver ? [x.deliver] : [])),
    idr: results.map((x) => x.idr).filter((x) => x !== 0),
  };
}

test('wrapping sequence compare', () => {
  expect(seqAfter(1, 0)).toBe(true);
  expect(seqAfter(0, 0)).toBe(false);
  expect(seqAfter(0, 0xffffffff)).toBe(true);
  expect(seqAfter(0xffffffff, 0)).toBe(false);
});

test('in order: key then deltas, key data is header + AU, delta is AU alone', () => {
  const r = fresh();
  const k = frags(10, 40000, { key: true, delays: [50, 300, 70] });
  const d = frags(11, 500);
  const res = feed(r, [...k.out, ...d.out], { recvUs: 77 });
  expect(res.delivered.length).toBe(2);
  expect(res.idr).toEqual([]);
  const [a, b] = res.delivered as [DeliveredFrame, DeliveredFrame];
  expect(a.key).toBe(true);
  expect(a.seq).toBe(10);
  expect(a.agentUs).toBe(300); // agent stage is the largest agent_delay_us
  expect(a.recvUs).toBe(77);
  expect([...a.data.subarray(0, HEADER.length)]).toEqual([...HEADER]);
  expect(a.data.subarray(HEADER.length)).toEqual(k.au);
  expect(b.key).toBe(false);
  expect(b.data).toEqual(d.au);
  expect(r.lastDelivered).toBe(11);
  expect(r.waitingKey).toBe(false);
  expect(r.framesReceived).toBe(2);
  expect(r.framesDropped).toBe(0);
});

test('deltas before the first key frame are discarded', () => {
  const r = fresh();
  const res = feed(r, frags(5, 100).out);
  expect(res.delivered.length).toBe(0);
  expect(r.framesDropped).toBe(1);
  expect(r.waitingKey).toBe(true);
});

test('a lost fragment: the frame never completes, the next one is a gap with reason 1', () => {
  const r = fresh();
  feed(r, frags(1, 100, { key: true }).out);
  const lossy = frags(2, 40000).out;
  lossy.splice(1, 1); // fragment 1 of 3 is lost
  const res = feed(r, [...lossy, ...frags(3, 100).out]);
  expect(res.delivered.length).toBe(0);
  expect(res.idr).toEqual([1]);
  expect(r.waitingKey).toBe(true);
  // frame 2 (partial, older) and frame 3 (gap) both count.
  expect(r.framesDropped).toBe(2);
  expect(r.partials.size).toBe(0);
  // Frames after the gap are discarded until a key frame.
  expect(feed(r, frags(4, 100).out).delivered.length).toBe(0);
  const k = feed(r, frags(5, 100, { key: true }).out);
  expect(k.delivered[0]?.seq).toBe(5);
  expect(r.waitingKey).toBe(false);
});

test('a lost whole frame gives a gap', () => {
  const r = fresh();
  feed(r, frags(1, 100, { key: true }).out);
  const res = feed(r, frags(3, 100).out);
  expect(res.idr).toEqual([1]);
  expect(res.delivered.length).toBe(0);
});

test('reordered fragments across two frames still deliver both, in order', () => {
  const r = fresh();
  feed(r, frags(1, 100, { key: true }).out);
  const a = frags(2, 20000).out;
  const b = frags(3, 20000).out;
  const res = feed(r, [a[1]!, b[1]!, a[0]!, b[0]!]);
  expect(res.delivered.map((d) => d.seq)).toEqual([2, 3]);
  expect(res.idr).toEqual([]);
});

test('duplicates are ignored, old and delivered frames are ignored', () => {
  const r = fresh();
  const k = frags(1, 20000, { key: true }).out;
  const res = feed(r, [k[0]!, k[0]!, k[1]!, k[1]!]);
  expect(res.delivered.length).toBe(1);
  expect(r.framesReceived).toBe(1);
  // frame_seq not after last_delivered
  expect(feed(r, frags(1, 100).out).delivered.length).toBe(0);
  expect(feed(r, frags(0, 100).out).delivered.length).toBe(0);
  expect(r.partials.size).toBe(0);
});

test('at most 3 partial frames, a fourth evicts the oldest', () => {
  const r = fresh();
  feed(r, frags(1, 100, { key: true }).out);
  for (const s of [5, 3, 4]) r.push(frags(s, 20000).out[0]!);
  expect(r.partials.size).toBe(3);
  r.push(frags(6, 20000).out[0]!);
  expect(r.partials.size).toBe(3);
  expect(r.partials.has(3)).toBe(false); // oldest by sequence is evicted
  expect(r.framesDropped).toBe(1);
});

test('wrong config_id and broken layout are ignored', () => {
  const r = fresh();
  expect(feed(r, frags(1, 100, { key: true, configId: 2 }).out).delivered.length).toBe(0);
  const good = frags(1, 100, { key: true }).out[0]!;
  expect(r.push({ ...good, fragCount: 2 }).deliver).toBeNull();
  expect(r.push({ ...good, fragIndex: 1 }).deliver).toBeNull();
  expect(r.push({ ...good, auLen: 0 }).deliver).toBeNull();
  expect(r.push({ ...good, auLen: 4194305, fragCount: 257 }).deliver).toBeNull();
  expect(r.push({ ...good, payload: good.payload.subarray(1) }).deliver).toBeNull();
  expect(r.partials.size).toBe(0);
  expect(r.push(good).deliver?.seq).toBe(1);
  // Before any CONFIG nothing is accepted.
  expect(new Reassembler().push(good).deliver).toBeNull();
});

test('a new CONFIG waits for a key frame again', () => {
  const r = fresh();
  feed(r, frags(1, 100, { key: true }).out);
  r.setConfig(2, HEADER);
  expect(feed(r, frags(2, 100, { configId: 2 }).out).delivered.length).toBe(0);
  expect(feed(r, frags(3, 100, { key: true, configId: 2 }).out).delivered.length).toBe(1);
});

test('rule 6: a delta while the decoder queue is above 4 is discarded with reason 4', () => {
  const r = fresh();
  feed(r, frags(1, 100, { key: true }).out);
  expect(feed(r, frags(2, 100).out, { decodeQueueSize: 4 }).delivered.length).toBe(1);
  const res = feed(r, frags(3, 100).out, { decodeQueueSize: 5 });
  expect(res.idr).toEqual([4]);
  expect(res.delivered.length).toBe(0);
  expect(r.waitingKey).toBe(true);
  // A key frame is not held back by the queue.
  expect(feed(r, frags(4, 100, { key: true }).out, { decodeQueueSize: 9 }).delivered.length).toBe(1);
});

test('sequence numbers wrap', () => {
  const r = fresh();
  feed(r, frags(0xffffffff, 100, { key: true }).out);
  const res = feed(r, frags(0, 100).out);
  expect(res.delivered.map((d) => d.seq)).toEqual([0]);
});

test('requireKey discards deltas until the next key frame', () => {
  const r = fresh();
  feed(r, frags(1, 100, { key: true }).out);
  r.requireKey();
  expect(feed(r, frags(2, 100).out).delivered.length).toBe(0);
  expect(r.lastSeq).toBe(1);
});
