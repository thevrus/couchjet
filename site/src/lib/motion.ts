// One door to Motion (motion.dev) for every animation on the page.
// With reduced motion on, `go` jumps straight to the end state, so nothing moves and nothing is left half-drawn.
//
// The real Motion bundle (64K) is loaded lazily — after window load + idle,
// or on the first pointer/key press — instead of blocking first paint and
// Lighthouse's Total Blocking Time. Every call made before it arrives is
// queued and replayed in order, so callers keep the synchronous API and
// content stays visible without JS (see the resting states in components).
import type { animate as animateFn } from "motion";

type Real = typeof import("./motion-real");
type Target = Parameters<typeof animateFn>[0];
type Props = Record<string, unknown>;
type Ctl = ReturnType<typeof animateFn>;

export const reduced = () => matchMedia("(prefers-reduced-motion: reduce)").matches;

/** Named curves. `out` is a long, soft settle; `soft` a shorter one; `inOut` for loops. */
export const ease = {
  out: [0.16, 1, 0.3, 1],
  soft: [0.22, 1, 0.36, 1],
  roll: [0.2, 0.9, 0.2, 1],
  inOut: [0.45, 0, 0.55, 1],
  draw: [0.5, 0, 0.15, 1],
  ui: [0.23, 1, 0.32, 1],
  hover: [0.25, 0.1, 0.25, 1],
} as const;

/** A calm spring: settles without a visible bounce unless `bounce` is raised. */
export const spring = (visualDuration = 0.5, bounce = 0) => ({ type: "spring", visualDuration, bounce });

/** Delay the i-th target by i-steps of `seconds` (Motion's `stagger`, inlined). */
export const stagger = (seconds = 0.1) => (i: number) => i * seconds;

let real: Real | undefined;
let loading: Promise<Real> | undefined;
const pending: Array<(m: Real) => void> = [];

function load(): Promise<Real> {
  if (real) return Promise.resolve(real);
  loading ??= import("./motion-real").then((m) => {
    real = m;
    for (const cb of pending.splice(0)) cb(m);
    return m;
  });
  return loading;
}

function ready(cb: (m: Real) => void) {
  if (real) cb(real);
  else pending.push(cb);
}

{
  const start = () => void load();
  const idle = () => {
    const ric = (
      window as unknown as {
        requestIdleCallback?: (cb: () => void, o?: { timeout: number }) => void;
      }
    ).requestIdleCallback;
    if (ric) ric(start, { timeout: 2000 });
    else setTimeout(start, 300);
  };
  if (document.readyState === "complete") idle();
  else addEventListener("load", idle, { once: true });
  for (const ev of ["pointerdown", "keydown", "touchstart"] as const) {
    addEventListener(ev, start, { once: true, passive: true });
  }
}

/** Returned by `animate` before Motion loads: forwards controls when ready. */
export interface Anim {
  play(): void;
  pause(): void;
  stop(): void;
  cancel(): void;
  readonly finished: Promise<unknown>;
}

const reals = new WeakMap<object, unknown>();

/** Animate. With reduced motion, only fades play (short); everything that moves jumps to its end state. */
export function animate(target: Target, props: Props | number, opts: Props = {}): Anim {
  let ctl: Ctl | undefined;
  const ops: Array<() => void> = [];
  const queue =
    (op: (c: Ctl) => void) =>
    () =>
      void (ctl ? op(ctl) : ops.push(() => op(ctl!)));
  const proxy: Anim = {
    play: queue((c) => c.play()),
    pause: queue((c) => c.pause()),
    stop: queue((c) => c.stop()),
    cancel: queue((c) => c.cancel()),
    get finished() {
      return ctl
        ? (ctl as { finished: Promise<unknown> }).finished
        : load().then(() => (ctl as { finished: Promise<unknown> }).finished);
    },
  };
  reals.set(proxy, proxy);
  ready((m) => {
    ctl = m.animate(target as never, props as never, opts as never);
    reals.set(proxy, ctl);
    for (const op of ops.splice(0)) op();
  });
  return proxy;
}

export function go(target: Target, props: Props, opts: Props = {}): Anim {
  if (!reduced()) return animate(target, props, opts);
  const calm = new Set(["opacity", "color", "backgroundColor", "filter"]);
  const fade: Props = {};
  const jump: Props = {};
  for (const [k, v] of Object.entries(props)) (calm.has(k) ? fade : jump)[k] = v;
  if (Object.keys(jump).length) animate(target, jump, { duration: 0 });
  return animate(target, fade, { duration: 0.15, ease: "linear" });
}

/** Put an element in a state with no animation. */
export const set = (target: Target, props: Props): Anim =>
  animate(target, props, { duration: 0 });

function deferred<T extends (...args: never[]) => unknown>(fn: (m: Real) => T) {
  let off: (() => void) | undefined;
  let stopped = false;
  ready((m) => {
    if (!stopped) off = fn(m) as () => void;
  });
  return () => {
    stopped = true;
    off?.();
  };
}

export function hover(el: Element, fn: Parameters<Real["hover"]>[1]) {
  return deferred((m) => m.hover(el as never, fn as never));
}

export function press(el: Element, fn: Parameters<Real["press"]>[1]) {
  return deferred((m) => m.press(el as never, fn as never));
}

export function inView(
  el: Element | Element[],
  fn: Parameters<Real["inView"]>[1],
  opts?: Parameters<Real["inView"]>[2],
) {
  return deferred((m) => m.inView(el as never, fn as never, opts as never));
}

export function scroll(anim: Anim, opts?: Parameters<Real["scroll"]>[1]) {
  ready((m) => m.scroll((reals.get(anim) ?? anim) as never, opts as never));
  return { stop() {} };
}

/**
 * Press feedback: the element sinks to `sunk` while held and returns to `rest` on release.
 * `rest` is set up front: from a computed `none`, Motion would start a scale from zero.
 */
export function pressable(el: HTMLElement, sunk = "scale(0.97)", rest = "scale(1)") {
  set(el, { transform: rest });
  press(el, () => {
    go(el, { transform: sunk }, { duration: 0.12, ease: ease.ui });
    return () => go(el, { transform: rest }, { duration: 0.16, ease: ease.ui });
  });
}

/** The chevron of a <details> turns over as it opens and closes. */
export function turnOnToggle(details: HTMLDetailsElement, chevron: Element | null) {
  if (chevron) details.addEventListener("toggle", () => go(chevron, { rotate: details.open ? 180 : 0 }, spring(0.35, 0)));
}

/** Run an endless animation only while `el` is on screen: started on first sight, paused whenever it leaves. */
export function whileSeen(el: Element, start: () => { play(): void; pause(): void }) {
  let loop: ReturnType<typeof start> | undefined;
  inView(el, () => {
    if (loop) loop.play();
    else loop = start();
    return () => loop!.pause();
  });
}
