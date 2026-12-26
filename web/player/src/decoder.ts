// WebCodecs VideoDecoder plus WebGL2 drawing from the output callback.
// Used by the page (main mode) and by worker.ts (?worker=1). No DOM access
// beyond the canvas it is given, so it runs on an OffscreenCanvas too.

import { browserNowUs } from './proto.js';

const VS = `#version 300 es
out vec2 uv;
void main() {
  // One triangle that covers the screen: (-1,-1) (3,-1) (-1,3).
  vec2 p = vec2(float((gl_VertexID & 1) << 2) - 1.0, float((gl_VertexID & 2) << 1) - 1.0);
  // Texture row 0 is the top of the picture.
  uv = vec2((p.x + 1.0) * 0.5, 1.0 - (p.y + 1.0) * 0.5);
  gl_Position = vec4(p, 0.0, 1.0);
}`;

const FS = `#version 300 es
precision mediump float;
uniform sampler2D tex;
in vec2 uv;
out vec4 color;
void main() { color = vec4(texture(tex, uv).rgb, 1.0); }`;

/** One drawn frame, reported to hooks.onFrame. */
export interface FrameDrawn {
  seq: number;
  key: boolean;
  decodedUs: number;
  drawnUs: number;
}

/**
 * Decoder events.
 * onFrame(f) after each draw.
 * onError(message) after a decoder error or a throwing decode(), once a new
 *   decoder is in place (the caller asks for an IDR).
 * onFatal(message) when no decoder can be made: an unsupported codec,
 *   NotSupportedError, or MAX_RECOVERIES failures in a row. Decoding stops
 *   until the next configure(), and the caller must not ask for IDRs.
 * onQueue(size) on every dequeue.
 */
export interface VideoHooks {
  onFrame(f: FrameDrawn): void;
  onError(message: string): void;
  onFatal(message: string): void;
  onQueue(size: number): void;
}

/** One access unit to decode. `data` is header + AU for a key frame. */
export interface DecodeInput {
  seq: number;
  key: boolean;
  data: Uint8Array;
}

export interface ConfigureResult {
  hardware: boolean;
  stale?: boolean | undefined;
  failed?: string | undefined;
}

export interface VideoHandle {
  readonly desynchronized: boolean;
  readonly hardware: boolean;
  readonly queueSize: number;
  readonly ready: boolean;
  readonly failed: string | null;
  /** On CONFIG. Resolves to { hardware } once the new decoder is configured. */
  configure(codecString: string): Promise<ConfigureResult>;
  /** Returns false when no decoder is configured yet. A failed decoder drops the frame. */
  decode(d: DecodeInput): boolean;
}

type AnyCanvas = HTMLCanvasElement | OffscreenCanvas;

function compile(gl: WebGL2RenderingContext, type: number, src: string): WebGLShader {
  const s = gl.createShader(type);
  if (!s) throw new Error('createShader failed');
  gl.shaderSource(s, src);
  gl.compileShader(s);
  if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(String(gl.getShaderInfoLog(s)));
  return s;
}

function setupGl(canvas: AnyCanvas): WebGL2RenderingContext {
  const gl = canvas.getContext('webgl2', {
    desynchronized: true,
    preserveDrawingBuffer: true,
    antialias: false,
    alpha: false,
  }) as WebGL2RenderingContext | null;
  if (!gl) throw new Error('WebGL2 is not available');
  const prog = gl.createProgram();
  if (!prog) throw new Error('createProgram failed');
  gl.attachShader(prog, compile(gl, gl.VERTEX_SHADER, VS));
  gl.attachShader(prog, compile(gl, gl.FRAGMENT_SHADER, FS));
  gl.linkProgram(prog);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) throw new Error(String(gl.getProgramInfoLog(prog)));
  gl.useProgram(prog);
  gl.bindVertexArray(gl.createVertexArray());
  const tex = gl.createTexture();
  gl.activeTexture(gl.TEXTURE0);
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  gl.uniform1i(gl.getUniformLocation(prog, 'tex'), 0);
  return gl;
}

// Rebuilds in a row without a drawn frame before giving up on the decoder.
export const MAX_RECOVERIES = 5;

async function supported(cfg: VideoDecoderConfig): Promise<boolean> {
  try {
    return (await VideoDecoder.isConfigSupported(cfg)).supported === true;
  } catch {
    return false;
  }
}

export function createVideo(canvas: AnyCanvas, hooks: VideoHooks): VideoHandle {
  const gl = setupGl(canvas);
  const attrs = gl.getContextAttributes();
  const desynchronized = !!(attrs && attrs.desynchronized);

  let decoder: VideoDecoder | null = null;
  let config: VideoDecoderConfig | null = null;
  let ready = false;
  let gen = 0;
  let hardware = false;
  let failed: string | null = null; // why decoding stopped, or null
  let recoveries = 0;
  const keys = new Set<number>();

  function draw(frame: VideoFrame): void {
    const w = frame.displayWidth;
    const h = frame.displayHeight;
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
      gl.viewport(0, 0, w, h);
    }
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, frame);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    gl.flush();
  }

  function makeDecoder(): void {
    if (!config) throw new Error('decoder without a config');
    const mine = gen;
    const d = new VideoDecoder({
      output(frame) {
        const decodedUs = browserNowUs();
        const seq = frame.timestamp;
        if (mine !== gen) {
          frame.close();
          return;
        }
        try {
          draw(frame);
        } finally {
          frame.close();
        }
        const drawnUs = browserNowUs();
        recoveries = 0;
        const key = keys.delete(seq);
        hooks.onFrame({ seq, key, decodedUs, drawnUs });
      },
      error(e) {
        if (mine !== gen) return;
        recover(e && e.message ? e.message : String(e), e ? e.name : undefined);
      },
    });
    d.addEventListener('dequeue', () => {
      if (mine === gen) hooks.onQueue(d.decodeQueueSize);
    });
    d.configure(config);
    decoder = d;
  }

  // Invalidates the current decoder's callbacks and closes it.
  function teardown(): void {
    gen += 1;
    keys.clear();
    if (decoder && decoder.state !== 'closed') decoder.close();
    decoder = null;
  }

  function fail(message: string): void {
    teardown();
    ready = false;
    failed = message;
    hooks.onFatal(message);
  }

  // Rule 8: a new decoder with the stored config. main.ts asks for the IDR.
  // An unsupported config or a run of failures stops instead of looping.
  function recover(message: string, name?: string): void {
    if (name === 'NotSupportedError') {
      fail(message);
      return;
    }
    recoveries += 1;
    if (recoveries > MAX_RECOVERIES) {
      fail(`${message} (${MAX_RECOVERIES} decoder rebuilds in a row failed)`);
      return;
    }
    teardown();
    try {
      makeDecoder();
    } catch (e) {
      fail(`${message} then ${e instanceof Error ? e.message : String(e)}`);
      return;
    }
    hooks.onError(message);
  }

  return {
    desynchronized,
    get hardware() { return hardware; },
    get queueSize() { return decoder ? decoder.decodeQueueSize : 0; },
    get ready() { return ready; },
    get failed() { return failed; },

    async configure(codecString) {
      teardown();
      const mine = gen;
      ready = false;
      failed = null;
      recoveries = 0;
      const cfg: VideoDecoderConfig = {
        codec: codecString,
        optimizeForLatency: true,
        hardwareAcceleration: 'prefer-hardware',
      };
      const hw = await supported(cfg);
      let sw = false;
      if (!hw) {
        cfg.hardwareAcceleration = 'no-preference';
        sw = await supported(cfg);
      }
      if (mine !== gen) return { hardware: hw, stale: true };
      hardware = hw;
      config = cfg;
      if (!hw && !sw) {
        fail(`This browser cannot decode ${codecString}`);
        return { hardware, failed: failed ?? undefined };
      }
      try {
        makeDecoder();
      } catch (e) {
        fail(`The decoder would not start: ${e instanceof Error ? e.message : String(e)}`);
        return { hardware, failed: failed ?? undefined };
      }
      ready = true;
      return { hardware };
    },

    decode(d) {
      if (failed) return true;
      if (!ready || !decoder) return false;
      try {
        if (d.key) keys.add(d.seq);
        decoder.decode(new EncodedVideoChunk({
          type: d.key ? 'key' : 'delta',
          timestamp: d.seq,
          data: d.data,
        }));
      } catch (e) {
        recover(e instanceof Error ? e.message : String(e));
      }
      return true;
    },
  };
}
