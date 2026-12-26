import { test, expect } from 'vitest';
import {
  parseServerMessage, stringifyClientMessage, parsePlayerParams,
} from '../src/signalling.js';

// The exact JSON the Rust agent sends (crates/rp-web/src/http.rs Out enum).
test('agent answer and error parse', () => {
  expect(parseServerMessage('{"type":"answer","sdp":"v=0 ..."}'))
    .toEqual({ type: 'answer', sdp: 'v=0 ...' });
  expect(parseServerMessage('{"type":"error","message":"m"}'))
    .toEqual({ type: 'error', message: 'm' });
});

test('unknown or malformed agent messages are dropped', () => {
  expect(parseServerMessage('not json')).toBeNull();
  expect(parseServerMessage('{"type":"candidate","candidate":"x"}')).toBeNull();
  expect(parseServerMessage('{"type":"answer"}')).toBeNull();
  expect(parseServerMessage('{"type":"answer","sdp":""}')).toBeNull();
  expect(parseServerMessage('42')).toBeNull();
});

test('offer and candidate serialize for the agent', () => {
  expect(stringifyClientMessage({ type: 'offer', sdp: 'v=0 ...' }))
    .toBe('{"type":"offer","sdp":"v=0 ..."}');
  // Extra fields are fine for the agent's serde enum, which ignores them.
  const c = JSON.parse(stringifyClientMessage({
    type: 'candidate',
    candidate: 'candidate:1 1 udp 1 1.2.3.4 5 typ host',
    sdpMid: '0',
    sdpMLineIndex: 0,
  })) as Record<string, unknown>;
  expect(c).toEqual({
    type: 'candidate',
    candidate: 'candidate:1 1 udp 1 1.2.3.4 5 typ host',
    sdpMid: '0',
    sdpMLineIndex: 0,
  });
});

test('an empty sdp offer is refused by our own schema', () => {
  expect(() => stringifyClientMessage({ type: 'offer', sdp: '' })).toThrow();
});

test('page params: token and worker flag', () => {
  const token = 'a'.repeat(32);
  expect(parsePlayerParams(`?k=${token}`)).toEqual({ k: token });
  expect(parsePlayerParams(`?k=${token}&worker=1`)).toEqual({ k: token, worker: '1' });
  expect(parsePlayerParams('')).toEqual({});
  expect(parsePlayerParams('?worker=1')).toEqual({ worker: '1' });
  // A malformed token reads as no token, so main.ts shows its hint text.
  expect(parsePlayerParams('?k=XYZ')).toEqual({});
  expect(parsePlayerParams(`?k=${'A'.repeat(32)}`)).toEqual({});
});
