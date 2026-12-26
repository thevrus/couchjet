// Fragment reassembly, rules 1 to 6 of docs/web-client-plan.md section 3.4.
// Pure: no DOM, no timers. Rule 7 (resend every 500 ms) and rule 8 (decoder
// errors) live in main.ts, which calls requireKey().

import {
  FRAG_PAYLOAD,
  MAX_AU,
  IDR_FRAGMENT_LOST,
  IDR_FALLING_BEHIND,
} from './proto.js';
import type { Fragment } from './proto.js';

/** One complete access unit handed to the decoder. */
export interface DeliveredFrame {
  seq: number;
  key: boolean;
  data: Uint8Array;
  configId: number;
  arrivalUs: number;
  agentUs: number;
  frameIndex: number;
  recvUs: number;
}

export interface PushResult {
  deliver: DeliveredFrame | null;
  idr: number;
}

export interface PushOptions {
  decodeQueueSize?: number;
  recvUs?: number;
}

interface Partial {
  key: boolean;
  auLen: number;
  fragCount: number;
  got: Uint8Array;
  have: number;
  prefix: number;
  data: Uint8Array;
  arrivalUs: number;
  agentUs: number;
  frameIndex: number;
}

// Shared 'nothing to do' result of push(). Frozen: callers only read it.
const NONE: PushResult = Object.freeze({ deliver: null, idr: 0 });

export const MAX_PARTIALS = 3;
export const MAX_DECODE_QUEUE = 4;

/** True when `a` comes after `b` in wrapping u32 order. */
export function seqAfter(a: number, b: number): boolean {
  const d = (a - b) >>> 0;
  return d !== 0 && d < 0x80000000;
}

export class Reassembler {
  configId = 0;
  header: Uint8Array = new Uint8Array(0);
  lastDelivered: number | null = null;
  waitingKey = true;
  readonly partials = new Map<number, Partial>();
  framesReceived = 0;
  framesDropped = 0;

  /** On CONFIG: new id and header, wait for a key frame. */
  setConfig(configId: number, header: Uint8Array): void {
    this.configId = configId;
    this.header = header;
    this.partials.clear();
    this.waitingKey = true;
  }

  /** Decoder trouble or not ready: discard deltas until the next key frame. */
  requireKey(): void {
    this.waitingKey = true;
  }

  /** `lastDelivered` as IDR_REQUEST carries it. */
  get lastSeq(): number {
    return this.lastDelivered ?? 0;
  }

  /**
   * Feed one decoded FRAGMENT (proto.decodeFragment).
   * Returns { deliver, idr }: `deliver` is null or the AU to decode, `idr` is 0
   * or the IDR_REQUEST reason to send now.
   */
  push(f: Fragment, { decodeQueueSize = 0, recvUs = 0 }: PushOptions = {}): PushResult {
    if (!this.valid(f)) return NONE;

    let p = this.partials.get(f.frameSeq);
    if (p) {
      if (p.auLen !== f.auLen || p.fragCount !== f.fragCount || p.key !== f.key) return NONE;
      if (p.got[f.fragIndex]) return NONE; // duplicate
    } else {
      if (this.partials.size >= MAX_PARTIALS) this.evictOldest();
      p = this.newPartial(f);
      this.partials.set(f.frameSeq, p);
    }

    p.got[f.fragIndex] = 1;
    p.have += 1;
    p.data.set(f.payload, p.prefix + f.fragIndex * FRAG_PAYLOAD);
    if (f.agentDelayUs > p.agentUs) p.agentUs = f.agentDelayUs;
    if (p.have < p.fragCount) return NONE;

    // Complete.
    const s = f.frameSeq;
    this.partials.delete(s);
    this.framesReceived += 1;
    for (const seq of this.partials.keys()) {
      if (seqAfter(s, seq)) {
        this.partials.delete(seq);
        this.framesDropped += 1;
      }
    }

    if (!p.key) {
      if (this.waitingKey) {
        this.framesDropped += 1;
        return NONE;
      }
      if (decodeQueueSize > MAX_DECODE_QUEUE) return this.discard(IDR_FALLING_BEHIND);
      if (this.lastDelivered === null || s !== ((this.lastDelivered + 1) >>> 0)) {
        return this.discard(IDR_FRAGMENT_LOST);
      }
    }

    this.lastDelivered = s;
    if (p.key) this.waitingKey = false;
    return {
      deliver: {
        seq: s,
        key: p.key,
        data: p.data,
        configId: this.configId,
        arrivalUs: p.arrivalUs,
        agentUs: p.agentUs,
        frameIndex: p.frameIndex,
        recvUs,
      },
      idr: 0,
    };
  }

  valid(f: Fragment): boolean {
    if (!f || f.configId !== this.configId || this.configId === 0) return false;
    if (f.auLen < 1 || f.auLen > MAX_AU) return false;
    if (f.fragCount !== Math.ceil(f.auLen / FRAG_PAYLOAD) || f.fragIndex >= f.fragCount) return false;
    const want = f.fragIndex === f.fragCount - 1
      ? f.auLen - (f.fragCount - 1) * FRAG_PAYLOAD
      : FRAG_PAYLOAD;
    if (f.payload.length !== want) return false;
    if (this.lastDelivered !== null && !seqAfter(f.frameSeq, this.lastDelivered)) return false;
    return true;
  }

  newPartial(f: Fragment): Partial {
    // A key frame is decoded as header + AU, so leave room for the header up front.
    const prefix = f.key ? this.header.length : 0;
    const data = new Uint8Array(prefix + f.auLen);
    if (prefix) data.set(this.header, 0);
    return {
      key: f.key,
      auLen: f.auLen,
      fragCount: f.fragCount,
      got: new Uint8Array(f.fragCount),
      have: 0,
      prefix,
      data,
      arrivalUs: f.arrivalUs,
      agentUs: f.agentDelayUs,
      frameIndex: f.frameIndex,
    };
  }

  evictOldest(): void {
    let oldest: number | null = null;
    for (const seq of this.partials.keys()) {
      if (oldest === null || seqAfter(oldest, seq)) oldest = seq;
    }
    if (oldest !== null) this.partials.delete(oldest);
    this.framesDropped += 1;
  }

  discard(reason: number): PushResult {
    this.framesDropped += 1;
    this.waitingKey = true;
    return { deliver: null, idr: reason };
  }
}
