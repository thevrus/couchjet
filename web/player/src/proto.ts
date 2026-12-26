// Wire contract of docs/web-client-plan.md section 3. Pure: no DOM, no timers.
// All integers little-endian, all timestamps u64 microseconds.

export const T_FRAGMENT = 0x01;
export const T_CONFIG = 0x10;
export const T_PONG = 0x11;
export const T_AGENT_STATS = 0x12;
export const T_STATE = 0x13;
export const T_PING = 0x20;
export const T_IDR_REQUEST = 0x21;
export const T_DECODED_OK = 0x22;
export const T_CLIENT_STATS = 0x23;
export const T_CONTROLLER = 0x30;

export const FRAG_HEADER = 32;
export const FRAG_PAYLOAD = 16352;
export const MAX_AU = 4194304;

export const IDR_FRAGMENT_LOST = 1;
export const IDR_DECODE_ERROR = 2;
export const IDR_NEW_CONFIG = 3;
export const IDR_FALLING_BEHIND = 4;

export const STATE_NAMES: readonly string[] = [
  'demo', 'waking', 'connecting', 'streaming', 'reconnecting', 'ended',
];

/** The eight CONTROLLER fields of section 3.5, as gamepad.ts produces them. */
export interface ControllerFields {
  buttons: number;
  leftX: number;
  leftY: number;
  rightX: number;
  rightY: number;
  l2: number;
  r2: number;
}

/** FRAGMENT header fields (section 3.4), without the payload. */
export interface FragFields {
  key: boolean;
  configId: number;
  frameSeq: number;
  arrivalUs: number;
  agentDelayUs: number;
  auLen: number;
  fragIndex: number;
  fragCount: number;
  frameIndex: number;
}

/** A decoded FRAGMENT: header fields plus the payload view into the message. */
export interface Fragment extends FragFields {
  payload: Uint8Array;
}

export interface ConfigMsg {
  configId: number;
  codec: number;
  fps: number;
  width: number;
  height: number;
  codecString: string;
  header: Uint8Array;
}

export interface PongMsg {
  t0: number;
  t1: number;
  t2: number;
}

export interface AgentStatsMsg {
  framesSubmitted: number;
  framesSent: number;
  framesDropped: number;
  idrRequests: number;
  bufferedAmount: number;
}

export interface StateMsg {
  state: number;
  name: string;
  text: string;
}

export type StageName = 'agent' | 'net' | 'decode' | 'draw' | 'total';

export interface StagePercentiles {
  p50: number;
  p95: number;
}

/** What encodeClientStats needs: the snapshot shape of stats.ts. */
export interface ClientStatsInput {
  worker?: boolean;
  hardware?: boolean | null;
  synced?: boolean;
  framesReceived?: number;
  framesDecoded?: number;
  framesDrawn?: number;
  framesDropped?: number;
  decodeErrors?: number;
  offsetUs?: number;
  rttUs?: number;
  stages?: Partial<Record<StageName, StagePercentiles>>;
}

/** Browser clock of section 3.1. Works in the page and in a worker. */
export function browserNowUs(): number {
  return Math.round((performance.timeOrigin + performance.now()) * 1000);
}

function u64(view: DataView, o: number): number {
  return Number(view.getBigUint64(o, true));
}

function setU64(view: DataView, o: number, v: number): void {
  view.setBigUint64(o, BigInt(Math.max(0, Math.round(v))), true);
}

function viewOf(buf: ArrayBuffer | Uint8Array): DataView {
  if (buf instanceof ArrayBuffer) return new DataView(buf);
  return new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
}

/** FRAGMENT header (0x01). Returns null when shorter than the fixed part. */
export function decodeFragment(buf: ArrayBuffer | Uint8Array): Fragment | null {
  const v = viewOf(buf);
  if (v.byteLength < FRAG_HEADER || v.getUint8(0) !== T_FRAGMENT) return null;
  return {
    key: (v.getUint8(1) & 1) === 1,
    configId: v.getUint8(2),
    frameSeq: v.getUint32(4, true),
    arrivalUs: u64(v, 8),
    agentDelayUs: v.getUint32(16, true),
    auLen: v.getUint32(20, true),
    fragIndex: v.getUint16(24, true),
    fragCount: v.getUint16(26, true),
    frameIndex: v.getUint16(28, true),
    payload: new Uint8Array(v.buffer, v.byteOffset + FRAG_HEADER, v.byteLength - FRAG_HEADER),
  };
}

/** FRAGMENT encoder. The agent owns this message, the player only needs it in tests. */
export function encodeFragment(f: FragFields, payload: Uint8Array = new Uint8Array(0)): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(FRAG_HEADER + payload.length);
  const v = new DataView(out.buffer);
  v.setUint8(0, T_FRAGMENT);
  v.setUint8(1, f.key ? 1 : 0);
  v.setUint8(2, f.configId);
  v.setUint32(4, f.frameSeq >>> 0, true);
  setU64(v, 8, f.arrivalUs);
  v.setUint32(16, f.agentDelayUs >>> 0, true);
  v.setUint32(20, f.auLen >>> 0, true);
  v.setUint16(24, f.fragIndex, true);
  v.setUint16(26, f.fragCount, true);
  v.setUint16(28, f.frameIndex & 0xffff, true);
  out.set(payload, FRAG_HEADER);
  return out;
}

/** CONFIG (0x10). */
export function decodeConfig(buf: ArrayBuffer | Uint8Array): ConfigMsg | null {
  const v = viewOf(buf);
  if (v.byteLength < 12 || v.getUint8(0) !== T_CONFIG) return null;
  const n = v.getUint8(8);
  const m = v.getUint16(10, true);
  if (v.byteLength < 12 + n + m) return null;
  const bytes = new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
  return {
    configId: v.getUint8(1),
    codec: v.getUint8(2),
    fps: v.getUint8(3),
    width: v.getUint16(4, true),
    height: v.getUint16(6, true),
    codecString: String.fromCharCode(...bytes.subarray(12, 12 + n)),
    header: bytes.slice(12 + n, 12 + n + m),
  };
}

/** PONG (0x11). */
export function decodePong(buf: ArrayBuffer | Uint8Array): PongMsg | null {
  const v = viewOf(buf);
  if (v.byteLength < 32 || v.getUint8(0) !== T_PONG) return null;
  return { t0: u64(v, 8), t1: u64(v, 16), t2: u64(v, 24) };
}

/** AGENT_STATS (0x12). */
export function decodeAgentStats(buf: ArrayBuffer | Uint8Array): AgentStatsMsg | null {
  const v = viewOf(buf);
  if (v.byteLength < 24 || v.getUint8(0) !== T_AGENT_STATS) return null;
  return {
    framesSubmitted: v.getUint32(4, true),
    framesSent: v.getUint32(8, true),
    framesDropped: v.getUint32(12, true),
    idrRequests: v.getUint32(16, true),
    bufferedAmount: v.getUint32(20, true),
  };
}

/** STATE (0x13). */
export function decodeState(buf: ArrayBuffer | Uint8Array): StateMsg | null {
  const v = viewOf(buf);
  if (v.byteLength < 4 || v.getUint8(0) !== T_STATE) return null;
  const state = v.getUint8(1);
  const len = Math.min(v.getUint16(2, true), v.byteLength - 4);
  const text = new TextDecoder().decode(new Uint8Array(v.buffer, v.byteOffset + 4, len));
  return { state, name: STATE_NAMES[state] ?? `state ${state}`, text };
}

/** PING (0x20). */
export function encodePing(t0: number): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(16);
  out[0] = T_PING;
  setU64(new DataView(out.buffer), 8, t0);
  return out;
}

/** IDR_REQUEST (0x21). */
export function encodeIdrRequest(reason: number, configId: number, lastSeq: number): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(8);
  const v = new DataView(out.buffer);
  v.setUint8(0, T_IDR_REQUEST);
  v.setUint8(1, reason);
  v.setUint8(2, configId);
  v.setUint32(4, lastSeq >>> 0, true);
  return out;
}

/** DECODED_OK (0x22). */
export function encodeDecodedOk(configId: number, frameSeq: number): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(8);
  const v = new DataView(out.buffer);
  v.setUint8(0, T_DECODED_OK);
  v.setUint8(1, configId);
  v.setUint32(4, frameSeq >>> 0, true);
  return out;
}

/** CONTROLLER (0x30). `s` is the object gamepad.ts produces. */
export function encodeController(seq: number, s: ControllerFields): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(20);
  const v = new DataView(out.buffer);
  v.setUint8(0, T_CONTROLLER);
  v.setUint16(2, seq & 0xffff, true);
  v.setUint32(4, s.buttons & 0xffff, true);
  v.setInt16(8, s.leftX, true);
  v.setInt16(10, s.leftY, true);
  v.setInt16(12, s.rightX, true);
  v.setInt16(14, s.rightY, true);
  v.setUint8(16, s.l2);
  v.setUint8(17, s.r2);
  return out;
}

const I32_MAX = 0x7fffffff;
const clampI32 = (x: number): number => Math.max(-I32_MAX - 1, Math.min(I32_MAX, Math.round(x || 0)));
const clampU32 = (x: number): number => Math.max(0, Math.min(0xffffffff, Math.round(x || 0)));

/** CLIENT_STATS (0x23) from the snapshot of stats.ts. */
export function encodeClientStats(s: ClientStatsInput): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(76);
  const v = new DataView(out.buffer);
  v.setUint8(0, T_CLIENT_STATS);
  v.setUint8(1, (s.worker ? 1 : 0) | (s.hardware ? 2 : 0) | (s.synced ? 4 : 0));
  v.setUint32(4, clampU32(s.framesReceived ?? 0), true);
  v.setUint32(8, clampU32(s.framesDecoded ?? 0), true);
  v.setUint32(12, clampU32(s.framesDrawn ?? 0), true);
  v.setUint32(16, clampU32(s.framesDropped ?? 0), true);
  v.setUint32(20, clampU32(s.decodeErrors ?? 0), true);
  v.setBigInt64(24, BigInt(Math.round(s.offsetUs || 0)), true);
  v.setUint32(32, clampU32(s.rttUs ?? 0), true);
  const stageOrder: StageName[] = ['agent', 'net', 'decode', 'draw', 'total'];
  let o = 36;
  for (const name of stageOrder) {
    const st = s.stages?.[name];
    v.setInt32(o, clampI32(st ? st.p50 : 0), true);
    v.setInt32(o + 4, clampI32(st ? st.p95 : 0), true);
    o += 8;
  }
  return out;
}
