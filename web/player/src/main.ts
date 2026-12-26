// Page wiring: query params, signalling, DataChannels, decode path, gamepad,
// clock sync and the readout. Contract: docs/web-client-plan.md section 3.

import * as P from './proto.js';
import { Reassembler } from './reassembly.js';
import type { DeliveredFrame } from './reassembly.js';
import { createVideo } from './decoder.js';
import type { FrameDrawn, VideoHooks } from './decoder.js';
import { startGamepadPoll } from './gamepad.js';
import { FrameStats, formatReadout, formatLogLine } from './stats.js';
import type { Snapshot } from './stats.js';
import { parsePlayerParams, parseServerMessage, stringifyClientMessage } from './signalling.js';
import type { WorkerOut } from './worker.js';

declare global {
  interface Window {
    __rpweb?: { snapshot: () => Snapshot };
  }
}

const params = parsePlayerParams(location.search);
const token: string | undefined = params.k;
const useWorker = params.worker === '1';

function must<T extends HTMLElement>(id: string): T {
  const el = document.getElementById(id);
  if (!el) throw new Error(`#${id} is missing`);
  return el as T;
}

const canvas = must<HTMLCanvasElement>('screen');
const statusEl = must('status');
const readoutEl = must('readout');

const re = new Reassembler();
const stats = new FrameStats();

let control: RTCDataChannel | null = null;
let hardware: boolean | null = null; // null until a decoder is configured
let desynchronized: boolean | null = null;
let agentStats: P.AgentStatsMsg | null = null;
let agentState = '';
let workerQueue = 0;
let controllerSeq = 0;
let lastIdrAt = 0;
let lastIdrReason: number = P.IDR_NEW_CONFIG;
let drawing = false;
let decoderFailed = false; // no IDR requests until the next CONFIG

function status(text: string): void {
  statusEl.textContent = text;
}

// ---- control channel sends ----

function sendControl(bytes: Uint8Array<ArrayBuffer>): void {
  if (control && control.readyState === 'open') control.send(bytes);
}

function sendIdr(reason: number): void {
  if (decoderFailed) return;
  lastIdrReason = reason;
  lastIdrAt = performance.now();
  sendControl(P.encodeIdrRequest(reason, re.configId, re.lastSeq));
}

// Rule 7: while waiting for a key frame, ask again every 500 ms.
window.setInterval(() => {
  if (re.waitingKey && re.configId && performance.now() - lastIdrAt >= 500) sendIdr(lastIdrReason);
}, 100);

// ---- decode path: on this page or in a worker, same hooks ----

const hooks: VideoHooks & { notReady(): void } = {
  onFrame(f: FrameDrawn) {
    stats.drawnFrame(f.seq, f.decodedUs, f.drawnUs);
    if (f.key) sendControl(P.encodeDecodedOk(re.configId, f.seq));
    if (!drawing) {
      drawing = true;
      refreshStatus();
    }
  },
  onError(message: string) {
    stats.decodeErrors += 1;
    console.warn('rp-web decoder error', message);
    re.requireKey();
    sendIdr(P.IDR_DECODE_ERROR);
  },
  onFatal(message: string) {
    stats.decodeErrors += 1;
    decoderFailed = true;
    console.error('rp-web decoder stopped', message);
    status(`${message}. Video is off until the agent sends a new stream config.`);
  },
  onQueue(size: number) {
    workerQueue = size;
  },
  notReady() {
    re.requireKey();
    sendIdr(P.IDR_NEW_CONFIG);
  },
};

/** The decode path main.ts drives, on this page or in the worker. */
interface SinkLike {
  queueSize(): number;
  configure(codec: string): void | Promise<void>;
  decode(d: DeliveredFrame): void;
}

function mainSink(): SinkLike {
  const video = createVideo(canvas, hooks);
  desynchronized = video.desynchronized;
  return {
    queueSize: () => video.queueSize,
    configure: (codec: string) =>
      video.configure(codec).then((r) => {
        if (!r.stale) hardware = r.hardware;
      }),
    decode(d: DeliveredFrame) {
      if (!video.decode(d)) hooks.notReady();
    },
  };
}

function workerSink(): SinkLike {
  const offscreen = canvas.transferControlToOffscreen();
  const worker = new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' });
  worker.onmessage = (e: MessageEvent<WorkerOut>) => {
    const m = e.data;
    if (m.type === 'hook') {
      const arg = m.arg;
      if (m.name === 'onFrame' && arg !== undefined && typeof arg === 'object') {
        hooks.onFrame(arg as FrameDrawn);
      } else if (m.name === 'onError' && typeof arg === 'string') {
        hooks.onError(arg);
      } else if (m.name === 'onFatal' && typeof arg === 'string') {
        hooks.onFatal(arg);
      } else if (m.name === 'onQueue' && typeof arg === 'number') {
        hooks.onQueue(arg);
      } else if (m.name === 'notReady') {
        hooks.notReady();
      }
    } else if (m.type === 'ready') {
      desynchronized = m.desynchronized;
    } else if (m.type === 'configured') {
      hardware = m.hardware;
    } else if (m.type === 'fatal') {
      status(`The worker could not start: ${m.message}`);
    }
  };
  worker.onerror = (e: ErrorEvent) => status(`The worker failed: ${e.message}`);
  worker.postMessage({ type: 'init', canvas: offscreen }, [offscreen]);
  return {
    queueSize: () => workerQueue,
    configure: (codec: string) => worker.postMessage({ type: 'config', codec }),
    decode(d: DeliveredFrame) {
      // d.data owns its whole buffer (reassembly allocates one per frame).
      const buf = d.data.buffer as ArrayBuffer;
      worker.postMessage({ type: 'chunk', seq: d.seq, key: d.key, data: buf }, [buf]);
    },
  };
}

// ---- incoming messages ----

let sink: SinkLike | null = null;

function onVideo(ev: MessageEvent): void {
  const recvUs = P.browserNowUs();
  const f = P.decodeFragment(ev.data as ArrayBuffer);
  if (!f) return;
  const r = re.push(f, { decodeQueueSize: sink ? sink.queueSize() : 0, recvUs });
  if (r.idr) sendIdr(r.idr);
  if (r.deliver) {
    stats.delivered(r.deliver);
    sink?.decode(r.deliver);
  }
}

function onControl(ev: MessageEvent): void {
  const t3 = P.browserNowUs();
  const buf = ev.data as ArrayBuffer;
  if (!(buf instanceof ArrayBuffer) || buf.byteLength < 1) return;
  switch (new Uint8Array(buf)[0]) {
    case P.T_PONG: {
      const p = P.decodePong(buf);
      if (p) stats.clock.add(p.t0, p.t1, p.t2, t3);
      break;
    }
    case P.T_CONFIG: {
      const c = P.decodeConfig(buf);
      if (!c) break;
      console.info('rp-web config', c.configId, c.codecString, `${c.width}x${c.height}@${c.fps}`);
      re.setConfig(c.configId, c.header);
      decoderFailed = false;
      sink?.configure(c.codecString);
      sendIdr(P.IDR_NEW_CONFIG);
      break;
    }
    case P.T_AGENT_STATS:
      agentStats = P.decodeAgentStats(buf) ?? agentStats;
      break;
    case P.T_STATE: {
      const s = P.decodeState(buf);
      if (s) {
        agentState = s.text ? `${s.name}: ${s.text}` : s.name;
        refreshStatus();
      }
      break;
    }
    default:
      break;
  }
}

// ---- clock sync pings: every 250 ms for 2 s, then once a second ----

function startPings(): void {
  const opened = performance.now();
  const tick = (): void => {
    if (!control || control.readyState !== 'open') return;
    sendControl(P.encodePing(P.browserNowUs()));
    window.setTimeout(tick, performance.now() - opened < 2000 ? 250 : 1000);
  };
  tick();
}

// ---- signalling and the peer ----

let pc: RTCPeerConnection | null = null;

function refreshStatus(): void {
  if (decoderFailed || !control || control.readyState !== 'open') return;
  const what = drawing ? 'playing' : 'waiting for video';
  status(`${agentState || 'connected'}, ${what}. S toggles the readout.`);
}

async function startPeer(ws: WebSocket): Promise<void> {
  pc = new RTCPeerConnection({ iceServers: [] });
  const videoCh = pc.createDataChannel('video', { ordered: false, maxRetransmits: 0 });
  const controlCh = pc.createDataChannel('control', { ordered: true });
  control = controlCh;
  videoCh.binaryType = 'arraybuffer';
  controlCh.binaryType = 'arraybuffer';
  videoCh.onmessage = onVideo;
  controlCh.onmessage = onControl;
  controlCh.onopen = () => {
    refreshStatus();
    startPings();
  };
  controlCh.onclose = () => status('The control channel closed. Reload to reconnect.');

  pc.onicecandidate = (e) => {
    const cand = e.candidate;
    if (!cand || !cand.candidate) return;
    try {
      ws.send(stringifyClientMessage({
        type: 'candidate',
        candidate: cand.candidate,
        sdpMid: cand.sdpMid ?? '0',
        sdpMLineIndex: cand.sdpMLineIndex ?? 0,
      }));
    } catch {
      // Our own message failed validation: drop the candidate, ICE continues.
    }
  };
  pc.onconnectionstatechange = () => {
    const s = pc ? pc.connectionState : '';
    if (s === 'failed') status('The connection to the agent failed. Reload to try again.');
    else if (s === 'disconnected') status('Lost the agent, waiting for it to come back');
    else if (s === 'connecting') status('Connecting to the agent');
    else if (s === 'connected') refreshStatus();
  };

  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  ws.send(stringifyClientMessage({ type: 'offer', sdp: offer.sdp ?? '' }));
  status('Offer sent, waiting for the agent');
}

function connect(): void {
  if (!token) {
    status('This page needs the link rp-web printed, the one that ends in ?k=');
    return;
  }
  const proto = location.protocol === 'https:' ? 'wss' : 'ws';
  const ws = new WebSocket(`${proto}://${location.host}/ws?k=${encodeURIComponent(token)}`);
  status('Reaching the agent');
  ws.onopen = () => {
    startPeer(ws).catch((e: unknown) =>
      status(`Could not start WebRTC: ${e instanceof Error ? e.message : String(e)}`));
  };
  ws.onmessage = async (e: MessageEvent) => {
    const m = parseServerMessage(String(e.data));
    if (!m) return;
    if (m.type === 'answer' && pc) {
      await pc.setRemoteDescription({ type: 'answer', sdp: m.sdp });
      status('Answer in, connecting');
    } else if (m.type === 'error') {
      status(`Agent: ${m.message}`);
    }
  };
  ws.onclose = (e: CloseEvent) => {
    if (pc) pc.close();
    status(e.code === 1006 && !pc
      ? 'The agent refused the connection. Check the link and its token.'
      : 'The agent closed the connection. Reload to reconnect.');
  };
}

// ---- gamepad ----

startGamepadPoll((s) => {
  controllerSeq = (controllerSeq + 1) & 0xffff;
  sendControl(P.encodeController(controllerSeq, s));
});

// ---- readout and CLIENT_STATS ----

function snapshot(): Snapshot {
  return stats.snapshot(P.browserNowUs(), {
    worker: useWorker,
    hardware,
    desynchronized,
    framesReceived: re.framesReceived,
    framesDropped: re.framesDropped,
    agent: agentStats,
    state: agentState,
  });
}

window.__rpweb = { snapshot };

let ticks = 0;
window.setInterval(() => {
  const s = snapshot();
  if (!readoutEl.hidden) readoutEl.textContent = formatReadout(s);
  ticks += 1;
  if (ticks % 4 === 0) {
    sendControl(P.encodeClientStats(s));
    console.log(formatLogLine(s));
  }
}, 250);

window.addEventListener('keydown', (e: KeyboardEvent) => {
  if (e.code === 'KeyS' && !e.repeat && !e.metaKey && !e.ctrlKey && !e.altKey) {
    readoutEl.hidden = !readoutEl.hidden;
  }
});

// ---- start ----

if (typeof VideoDecoder === 'undefined') {
  status(isSecureContext
    ? 'This browser has no WebCodecs video decoder.'
    : 'WebCodecs needs https or localhost. Open the https link rp-web printed.');
} else {
  try {
    sink = useWorker ? workerSink() : mainSink();
    connect();
  } catch (e) {
    status(`Could not set up drawing: ${e instanceof Error ? e.message : String(e)}`);
  }
}
