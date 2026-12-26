// ?worker=1: decode and draw in a Dedicated Worker on the transferred
// OffscreenCanvas. The DataChannels stay on the page, which posts each
// complete AU here with its buffer transferred.
//
// page -> worker: { type: 'init', canvas }, { type: 'config', codec },
//                 { type: 'chunk', seq, key, data }
// worker -> page: { type: 'ready', desynchronized }, { type: 'configured', hardware },
//                 { type: 'hook', name, arg } for each decoder hook (main.ts `hooks`),
//                 { type: 'fatal', message }

import { createVideo } from './decoder.js';
import type { FrameDrawn, VideoHandle } from './decoder.js';

/** Hook names the worker can relay to the page, plus the page-only `notReady`. */
export type HookName = 'onFrame' | 'onError' | 'onFatal' | 'onQueue' | 'notReady';

export type WorkerIn =
  | { type: 'init'; canvas: OffscreenCanvas }
  | { type: 'config'; codec: string }
  | { type: 'chunk'; seq: number; key: boolean; data: ArrayBuffer };

export type WorkerOut =
  | { type: 'ready'; desynchronized: boolean }
  | { type: 'configured'; hardware: boolean }
  | { type: 'fatal'; message: string }
  | { type: 'hook'; name: HookName; arg?: FrameDrawn | string | number | undefined };

interface WorkerScope {
  onmessage: ((e: MessageEvent<WorkerIn>) => void) | null;
  postMessage(message: WorkerOut): void;
}

const scope = self as unknown as WorkerScope;

let video: VideoHandle | null = null;

scope.onmessage = async (e: MessageEvent<WorkerIn>): Promise<void> => {
  const m = e.data;
  if (m.type === 'init') {
    try {
      video = createVideo(m.canvas, {
        onFrame: (f: FrameDrawn) => scope.postMessage({ type: 'hook', name: 'onFrame', arg: f }),
        onError: (message: string) =>
          scope.postMessage({ type: 'hook', name: 'onError', arg: message }),
        onFatal: (message: string) =>
          scope.postMessage({ type: 'hook', name: 'onFatal', arg: message }),
        onQueue: (size: number) =>
          scope.postMessage({ type: 'hook', name: 'onQueue', arg: size }),
      });
      scope.postMessage({ type: 'ready', desynchronized: video.desynchronized });
    } catch (err) {
      scope.postMessage({
        type: 'fatal',
        message: err instanceof Error ? err.message : String(err),
      });
    }
  } else if (m.type === 'config' && video) {
    const r = await video.configure(m.codec);
    if (!r.stale) scope.postMessage({ type: 'configured', hardware: r.hardware });
  } else if (m.type === 'chunk' && video) {
    if (!video.decode({ seq: m.seq, key: m.key, data: new Uint8Array(m.data) })) {
      scope.postMessage({ type: 'hook', name: 'notReady' });
    }
  }
};

export {};
