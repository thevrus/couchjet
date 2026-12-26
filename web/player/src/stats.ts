// Clock sync, per-frame stages, percentiles and the readout text
// (docs/web-client-plan.md 3.6). Pure: no DOM, no timers. main.ts owns the
// timers and puts formatReadout() into the overlay.

import type { AgentStatsMsg, StageName, StagePercentiles } from './proto.js';

export const WINDOW_US = 2_000_000;
export const CLOCK_SAMPLES = 9;
export const SYNC_MIN = 5;
export const STAGES: readonly StageName[] = ['agent', 'net', 'decode', 'draw', 'total'];

/** Nearest rank: sorted[ceil(p * n) - 1]. `sorted` ascending, p in (0, 1]. */
export function percentile(sorted: readonly number[], p: number): number {
  if (sorted.length === 0) return 0;
  const i = Math.min(sorted.length - 1, Math.max(0, Math.ceil(p * sorted.length) - 1));
  return sorted[i] ?? 0;
}

export function median(values: readonly number[]): number {
  if (values.length === 0) return 0;
  const s = [...values].sort((a, b) => a - b);
  const m = s.length >> 1;
  return s.length % 2 ? (s[m] ?? 0) : ((s[m - 1] ?? 0) + (s[m] ?? 0)) / 2;
}

/** NTP-style offset from PING/PONG. agent_time = browser_time + offset. */
export class ClockSync {
  readonly offsets: number[] = [];
  readonly rtts: number[] = [];
  count = 0;

  add(t0: number, t1: number, t2: number, t3: number): void {
    this.offsets.push(((t1 - t0) + (t2 - t3)) / 2);
    this.rtts.push((t3 - t0) - (t2 - t1));
    if (this.offsets.length > CLOCK_SAMPLES) {
      this.offsets.shift();
      this.rtts.shift();
    }
    this.count += 1;
  }

  get synced(): boolean { return this.offsets.length >= SYNC_MIN; }
  get offsetUs(): number { return median(this.offsets); }
  get rttUs(): number { return median(this.rtts); }
}

/** Timing record of one delivered frame, browser clock until drawn. */
export interface FrameRecord {
  arrivalUs: number;
  agentUs: number;
  recvUs: number;
  decodedUs?: number;
  drawnUs?: number;
}

/**
 * Stage values of one drawn frame, in microseconds on the agent clock.
 * `r` has arrivalUs, agentUs (from the fragments), recvUs, decodedUs, drawnUs
 * (browser clock).
 */
export function stagesOf(
  r: Required<FrameRecord>,
  offsetUs: number,
): Record<StageName, number> {
  return {
    agent: r.agentUs,
    net: r.recvUs + offsetUs - r.arrivalUs - r.agentUs,
    decode: r.decodedUs - r.recvUs,
    draw: r.drawnUs - r.decodedUs,
    total: r.drawnUs + offsetUs - r.arrivalUs,
  };
}

/** Counters main.ts owns and passes into a snapshot. */
export interface SnapshotExtra {
  worker?: boolean;
  hardware?: boolean | null;
  desynchronized?: boolean | null;
  framesReceived?: number;
  framesDropped?: number;
  agent?: AgentStatsMsg | null;
  state?: string;
}

/** The one snapshot type the overlay, CLIENT_STATS and __rpweb share. */
export interface Snapshot {
  worker: boolean;
  hardware: boolean | null;
  desynchronized: boolean | null;
  synced: boolean;
  clockSamples: number;
  offsetUs: number;
  rttUs: number;
  framesReceived: number;
  framesDecoded: number;
  framesDrawn: number;
  framesDropped: number;
  decodeErrors: number;
  fps: number;
  stages: Partial<Record<StageName, StagePercentiles>>;
  agent: AgentStatsMsg | null;
  state: string;
}

export class FrameStats {
  readonly clock = new ClockSync();
  readonly pending = new Map<number, FrameRecord>(); // frame_seq -> timing record waiting for its draw
  readonly drawn: Required<FrameRecord>[] = []; // timing records of frames drawn, oldest first
  framesDecoded = 0;
  framesDrawn = 0;
  decodeErrors = 0;

  /** A complete AU went to the decoder. */
  delivered(d: { seq: number; arrivalUs: number; agentUs: number; recvUs: number }): void {
    this.pending.set(d.seq, {
      arrivalUs: d.arrivalUs, agentUs: d.agentUs, recvUs: d.recvUs,
    });
    if (this.pending.size > 64) {
      const oldest = this.pending.keys().next().value;
      if (oldest !== undefined) this.pending.delete(oldest);
    }
  }

  /** Output callback entered for `seq`, and the draw finished. */
  drawnFrame(seq: number, decodedUs: number, drawnUs: number): void {
    this.framesDecoded += 1;
    this.framesDrawn += 1;
    const r = this.pending.get(seq);
    if (!r) return;
    this.pending.delete(seq);
    r.decodedUs = decodedUs;
    r.drawnUs = drawnUs;
    this.drawn.push(r as Required<FrameRecord>);
  }

  prune(nowUs: number): void {
    const cut = nowUs - WINDOW_US;
    let i = 0;
    while (i < this.drawn.length && (this.drawn[i]?.drawnUs ?? 0) < cut) i += 1;
    if (i) this.drawn.splice(0, i);
  }

  /**
   * The one snapshot the overlay, CLIENT_STATS and window.__rpweb share.
   * `extra` carries the counters owned elsewhere (reassembler, decoder, agent).
   */
  snapshot(nowUs: number, extra: SnapshotExtra): Snapshot {
    this.prune(nowUs);
    const synced = this.clock.synced;
    const offsetUs = this.clock.offsetUs;
    const stages: Partial<Record<StageName, StagePercentiles>> = {};
    if (synced && this.drawn.length) {
      const cols = Object.fromEntries(STAGES.map((k) => [k, [] as number[]])) as
        Record<StageName, number[]>;
      for (const r of this.drawn) {
        const s = stagesOf(r, offsetUs);
        for (const k of STAGES) cols[k].push(s[k]);
      }
      for (const k of STAGES) {
        const sorted = cols[k].sort((a, b) => a - b);
        stages[k] = { p50: percentile(sorted, 0.5), p95: percentile(sorted, 0.95) };
      }
    }
    return {
      worker: !!extra.worker,
      hardware: extra.hardware ?? null,
      desynchronized: extra.desynchronized ?? null,
      synced,
      clockSamples: this.clock.count,
      offsetUs: Math.round(offsetUs),
      rttUs: Math.round(this.clock.rttUs),
      framesReceived: extra.framesReceived ?? 0,
      framesDecoded: this.framesDecoded,
      framesDrawn: this.framesDrawn,
      framesDropped: extra.framesDropped ?? 0,
      decodeErrors: this.decodeErrors,
      fps: this.drawn.length / (WINDOW_US / 1e6),
      stages,
      agent: extra.agent ?? null,
      state: extra.state ?? '',
    };
  }
}

const ms = (us: number): string => (us / 1000).toFixed(1);
const pad = (s: string, n: number): string => s.padStart(n);

/** Overlay text. Monospace, one block. */
export function formatReadout(s: Snapshot): string {
  const lines: string[] = [];
  if (!s.synced) {
    lines.push(`syncing clock ${Math.min(s.clockSamples, SYNC_MIN)}/${SYNC_MIN}`);
  } else if (!s.stages.total) {
    lines.push('waiting for frames');
  } else {
    lines.push(`${'ms'.padEnd(7)}${pad('p50', 7)}${pad('p95', 7)}`);
    for (const k of STAGES) {
      const st = s.stages[k];
      lines.push(`${k.padEnd(7)}${pad(ms(st ? st.p50 : 0), 7)}${pad(ms(st ? st.p95 : 0), 7)}`);
    }
  }
  lines.push('');
  lines.push(`fps ${s.fps.toFixed(1)}  drop ${s.framesDropped}  err ${s.decodeErrors}  rtt ${ms(s.rttUs)}`);
  const desync = s.desynchronized === null ? '?' : s.desynchronized ? 'on' : 'off';
  const mode = s.hardware === null ? 'decoder ?' : s.hardware ? 'hardware' : 'any';
  lines.push(`${mode}  ${s.worker ? 'worker' : 'main'}  desync ${desync}`);
  if (s.agent) {
    lines.push(`agent sent ${s.agent.framesSent}  drop ${s.agent.framesDropped}  buf ${s.agent.bufferedAmount}`);
  }
  return lines.join('\n');
}

/** One console line a second. */
export function formatLogLine(s: Snapshot): string {
  const st = STAGES.map((k) => (s.stages[k]
    ? `${k} ${ms((s.stages[k] as StagePercentiles).p50)}/${ms((s.stages[k] as StagePercentiles).p95)}`
    : `${k} -`)).join('  ');
  return `rp-web ${s.worker ? 'worker' : 'main'} ${s.hardware ? 'hw' : 'any'} `
    + `${s.synced ? '' : 'syncing '}${st}  fps ${s.fps.toFixed(1)} drawn ${s.framesDrawn} `
    + `drop ${s.framesDropped} err ${s.decodeErrors} rtt ${ms(s.rttUs)}`;
}
