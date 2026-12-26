import { test, expect } from 'vitest';
import { createVideo, MAX_RECOVERIES } from '../src/decoder.js';
import type { VideoHooks } from '../src/decoder.js';

// A WebGL2 stand-in: every method succeeds, every constant is a placeholder.
function fakeCanvas(): HTMLCanvasElement {
  const gl = new Proxy({}, {
    get: (_, k) => (k === 'getContextAttributes' ? () => ({ desynchronized: true }) : () => true),
  });
  return {
    width: 0, height: 0, getContext: () => gl,
  } as unknown as HTMLCanvasElement;
}

interface FakeInit {
  output(frame: unknown): void;
  error(e: Error): void;
}

interface FakeDecoder {
  init: FakeInit;
  state: string;
  decodeQueueSize: number;
  cfg?: VideoDecoderConfig;
}

// Installs a fake VideoDecoder. supported(cfg) decides isConfigSupported.
function fakeDecoders(supported: (cfg: VideoDecoderConfig) => boolean): FakeDecoder[] {
  const made: FakeDecoder[] = [];
  const g = globalThis as unknown as Record<string, unknown>;
  g.VideoDecoder = class {
    static async isConfigSupported(cfg: VideoDecoderConfig) {
      return { supported: supported(cfg), config: cfg };
    }
    init: FakeInit;
    state = 'unconfigured';
    decodeQueueSize = 0;
    cfg?: VideoDecoderConfig;
    constructor(init: FakeInit) {
      this.init = init;
      made.push(this as unknown as FakeDecoder);
    }
    addEventListener(): void {}
    configure(cfg: VideoDecoderConfig): void {
      this.cfg = cfg;
      this.state = 'configured';
    }
    close(): void {
      this.state = 'closed';
    }
    decode(): void {}
  };
  g.EncodedVideoChunk = class {
    type: string;
    timestamp: number;
    data: Uint8Array;
    constructor(c: { type: string; timestamp: number; data: Uint8Array }) {
      this.type = c.type;
      this.timestamp = c.timestamp;
      this.data = c.data;
    }
  };
  return made;
}

function hooksLog(): { hooks: VideoHooks; errors: string[]; fatal: string[] } {
  const log = { errors: [] as string[], fatal: [] as string[], hooks: null as unknown as VideoHooks };
  log.hooks = {
    onFrame() {},
    onError: (m: string) => log.errors.push(m),
    onFatal: (m: string) => log.fatal.push(m),
    onQueue() {},
  };
  return log;
}

const chunk = { seq: 1, key: true, data: new Uint8Array([0, 0, 0, 1, 0x65]) };

test('an unsupported codec makes no decoder and asks for nothing', async () => {
  const made = fakeDecoders(() => false);
  const log = hooksLog();
  const v = createVideo(fakeCanvas(), log.hooks);
  const r = await v.configure('hvc1.1.6.L120.B0');
  expect(made.length).toBe(0);
  expect(r.failed).toBeTruthy();
  expect(log.fatal.length).toBe(1);
  expect(v.decode(chunk)).toBe(true); // dropped quietly, not "not ready"
  expect(log.errors.length).toBe(0);
});

test('software fallback is used only when it is supported', async () => {
  const made = fakeDecoders((cfg) => cfg.hardwareAcceleration === 'no-preference');
  const log = hooksLog();
  const v = createVideo(fakeCanvas(), log.hooks);
  const r = await v.configure('avc1.4d4020');
  expect(r).toEqual({ hardware: false });
  expect(made.length).toBe(1);
  expect(made[0]?.cfg?.hardwareAcceleration).toBe('no-preference');
  expect(v.ready).toBe(true);
});

test('NotSupportedError stops without a rebuild', async () => {
  const made = fakeDecoders(() => true);
  const log = hooksLog();
  const v = createVideo(fakeCanvas(), log.hooks);
  await v.configure('avc1.4d4020');
  made[0]!.init.error(Object.assign(new Error('no'), { name: 'NotSupportedError' }));
  expect(made.length).toBe(1);
  expect(log.fatal.length).toBe(1);
  expect(log.errors.length).toBe(0);
  expect(v.failed).not.toBeNull();
});

test('rebuilds are capped, and a new configure starts over', async () => {
  const made = fakeDecoders(() => true);
  const log = hooksLog();
  const v = createVideo(fakeCanvas(), log.hooks);
  await v.configure('avc1.4d4020');
  for (let i = 0; i <= MAX_RECOVERIES; i++) {
    made[made.length - 1]!.init.error(new Error('decode failed'));
  }
  expect(log.errors.length).toBe(MAX_RECOVERIES);
  expect(log.fatal.length).toBe(1);
  expect(made.length).toBe(1 + MAX_RECOVERIES);
  await v.configure('avc1.4d4020');
  expect(v.failed).toBeNull();
  expect(v.ready).toBe(true);
});
