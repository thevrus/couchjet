import { test, expect } from 'vitest';
import { mapGamepad, sameState, pickPad, IDLE } from '../src/gamepad.js';
import type { GamepadLike } from '../src/gamepad.js';

function pad({
  pressed = [] as number[], values = {} as Record<number, number>,
  axes = [0, 0, 0, 0] as number[], count = 18,
} = {}): GamepadLike & { connected: boolean; mapping: string } {
  const buttons = Array.from({ length: count }, (_, i) => ({
    pressed: pressed.includes(i), value: values[i] ?? (pressed.includes(i) ? 1 : 0),
  }));
  return { connected: true, mapping: 'standard', buttons, axes };
}

// Every row of the button table in 3.5.
const ROWS: readonly (readonly [number, number, string])[] = [
  [0, 0x0001, 'CROSS'], [1, 0x0002, 'MOON'], [2, 0x0004, 'BOX'], [3, 0x0008, 'PYRAMID'],
  [14, 0x0010, 'DPAD_LEFT'], [15, 0x0020, 'DPAD_RIGHT'], [12, 0x0040, 'DPAD_UP'],
  [13, 0x0080, 'DPAD_DOWN'], [4, 0x0100, 'L1'], [5, 0x0200, 'R1'], [10, 0x0400, 'L3'],
  [11, 0x0800, 'R3'], [9, 0x1000, 'OPTIONS'], [8, 0x2000, 'SHARE'], [17, 0x4000, 'TOUCHPAD'],
  [16, 0x8000, 'PS'],
];

for (const [index, bit, name] of ROWS) {
  test(`button ${name}: buttons[${index}] sets 0x${bit.toString(16)}`, () => {
    expect(mapGamepad(pad({ pressed: [index] })).buttons).toBe(bit);
  });
}

test('L2 and R2 have no bit, they go to l2 and r2', () => {
  const s = mapGamepad(pad({ pressed: [6, 7], values: { 6: 1, 7: 0.5 } }));
  expect(s.buttons).toBe(0);
  expect(s.l2).toBe(255);
  expect(s.r2).toBe(128);
});

test('pressed is what counts, not value', () => {
  expect(mapGamepad(pad({ values: { 0: 0.9 } })).buttons).toBe(0);
});

test('touchpad and PS are optional (16-button pad)', () => {
  const s = mapGamepad(pad({ pressed: [0], count: 16 }));
  expect(s.buttons).toBe(0x0001);
});

test('axes: clamp, scale to 32767, no flip', () => {
  const s = mapGamepad(pad({ axes: [-1, 1, 0.5, -2] }));
  expect(s.leftX).toBe(-32767);
  expect(s.leftY).toBe(32767); // down stays positive
  expect(s.rightX).toBe(16384);
  expect(s.rightY).toBe(-32767); // clamped
});

test('the golden CONTROLLER state of 3.7 comes out of a pad', () => {
  const s = mapGamepad(pad({ pressed: [0, 12, 9], values: { 6: 1 }, axes: [-1, 1, 0, 256 / 32767] }));
  expect(s).toEqual({
    buttons: 0x1041, l2: 255, r2: 0, leftX: -32767, leftY: 32767, rightX: 0, rightY: 256,
  });
});

test('sameState compares all fields', () => {
  expect(sameState(IDLE, { ...IDLE })).toBe(true);
  for (const k of Object.keys(IDLE) as (keyof typeof IDLE)[]) {
    expect(sameState(IDLE, { ...IDLE, [k]: 1 })).toBe(false);
  }
});

test('pickPad takes the first connected standard pad', () => {
  const a = { connected: true, mapping: '' };
  const b = { connected: false, mapping: 'standard' };
  const c = { connected: true, mapping: 'standard', id: 'c' };
  expect(pickPad([null, a, b, c])).toBe(c);
  expect(pickPad([a, b])).toBeNull();
});
