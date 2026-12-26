// Gamepad API standard mapping to CONTROLLER (docs/web-client-plan.md 3.5).
// mapGamepad and sameState are pure. startGamepadPoll is the 4 ms loop.

import type { ControllerFields } from './proto.js';

// [standard mapping index, rp_proto::controller BUTTON_* bit]
export const BUTTON_MAP: readonly (readonly [number, number])[] = [
  [0, 0x0001], // CROSS
  [1, 0x0002], // MOON (circle)
  [2, 0x0004], // BOX (square)
  [3, 0x0008], // PYRAMID (triangle)
  [14, 0x0010], // DPAD_LEFT
  [15, 0x0020], // DPAD_RIGHT
  [12, 0x0040], // DPAD_UP
  [13, 0x0080], // DPAD_DOWN
  [4, 0x0100], // L1
  [5, 0x0200], // R1
  [10, 0x0400], // L3
  [11, 0x0800], // R3
  [9, 0x1000], // OPTIONS
  [8, 0x2000], // SHARE (Create)
  [17, 0x4000], // TOUCHPAD click, when present
  [16, 0x8000], // PS, when present
];

export const IDLE: ControllerFields = Object.freeze({
  buttons: 0, l2: 0, r2: 0, leftX: 0, leftY: 0, rightX: 0, rightY: 0,
});

const FIELDS: readonly (keyof ControllerFields)[] = [
  'buttons', 'l2', 'r2', 'leftX', 'leftY', 'rightX', 'rightY',
];

const clamp = (v: number, lo: number, hi: number): number => Math.max(lo, Math.min(hi, v));
const axis = (axes: readonly number[], i: number): number =>
  Math.round(clamp(Number(axes[i]) || 0, -1, 1) * 32767);
const trigger = (buttons: readonly GamepadButtonLike[], i: number): number =>
  Math.round(clamp(buttons[i] ? Number(buttons[i].value) || 0 : 0, 0, 1) * 255);

/** The part of a Gamepad button mapGamepad reads. */
export interface GamepadButtonLike {
  pressed: boolean;
  value: number;
}

/** The part of a Gamepad mapGamepad reads, so tests can pass plain objects. */
export interface GamepadLike {
  buttons?: readonly GamepadButtonLike[];
  axes?: readonly number[];
}

/** One standard-mapping Gamepad (or a plain object shaped like one) to a CONTROLLER state. */
export function mapGamepad(gp: GamepadLike): ControllerFields {
  const b = gp.buttons ?? [];
  const a = gp.axes ?? [];
  let buttons = 0;
  for (const [index, bit] of BUTTON_MAP) {
    const btn = b[index];
    if (btn && btn.pressed) buttons |= bit;
  }
  return {
    buttons,
    l2: trigger(b, 6),
    r2: trigger(b, 7),
    // Both the Gamepad API and the console have down as positive: no flip.
    leftX: axis(a, 0),
    leftY: axis(a, 1),
    rightX: axis(a, 2),
    rightY: axis(a, 3),
  };
}

export function sameState(a: ControllerFields, b: ControllerFields): boolean {
  return FIELDS.every((k) => a[k] === b[k]);
}

/** The part of a Gamepad pickPad reads. */
export interface PadLike {
  connected: boolean;
  mapping: string;
}

/** First connected pad with the standard mapping, or null. */
export function pickPad<T extends PadLike>(pads: readonly (T | null)[]): T | null {
  for (const gp of pads) {
    if (gp && gp.connected && gp.mapping === 'standard') return gp;
  }
  return null;
}

/**
 * Poll every `intervalMs` on a setTimeout loop (never requestAnimationFrame).
 * `send(state)` is called only when a field changed, and once with IDLE when
 * the pad goes away. Returns a stop function.
 */
export function startGamepadPoll(
  send: (state: ControllerFields) => void,
  intervalMs = 4,
): () => void {
  let last: ControllerFields = IDLE;
  let hadPad = false;
  let timer = 0;
  const tick = (): void => {
    const gp = pickPad(navigator.getGamepads ? navigator.getGamepads() : []);
    if (gp) {
      hadPad = true;
      const s = mapGamepad(gp);
      if (!sameState(s, last)) {
        last = s;
        send(s);
      }
    } else if (hadPad) {
      hadPad = false;
      last = IDLE;
      send(IDLE);
    }
    timer = window.setTimeout(tick, intervalMs);
  };
  timer = window.setTimeout(tick, intervalMs);
  return () => window.clearTimeout(timer);
}
