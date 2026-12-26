import { test, expect } from 'vitest';
import { percentile, median, ClockSync, FrameStats, stagesOf, formatReadout } from '../src/stats.js';

test('percentile is nearest rank', () => {
  const s = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
  expect(percentile(s, 0.5)).toBe(5);
  expect(percentile(s, 0.95)).toBe(10);
  expect(percentile([7], 0.5)).toBe(7);
  expect(percentile([7], 0.95)).toBe(7);
  expect(percentile([], 0.5)).toBe(0);
  const h = Array.from({ length: 100 }, (_, i) => i + 1);
  expect(percentile(h, 0.95)).toBe(95);
  expect(percentile(h, 0.5)).toBe(50);
});

test('median', () => {
  expect(median([3, 1, 2])).toBe(2);
  expect(median([4, 1, 3, 2])).toBe(2.5);
});

test('clock sync: offset and rtt, median of the last 9, synced at 5', () => {
  const c = new ClockSync();
  // Agent is 1000 us ahead, 200 us each way, 10 us in the agent.
  const ahead = 1000;
  for (let i = 0; i < 4; i++) {
    const t0 = 1e15 + i * 1e6;
    c.add(t0, t0 + 200 + ahead, t0 + 210 + ahead, t0 + 410);
  }
  expect(c.synced).toBe(false);
  c.add(1e15, 1e15 + 1200, 1e15 + 1210, 1e15 + 410);
  expect(c.synced).toBe(true);
  expect(c.offsetUs).toBe(ahead);
  expect(c.rttUs).toBe(400);
  // One wild sample does not move the median.
  c.add(0, 999999, 999999, 0);
  expect(c.offsetUs).toBe(ahead);
  for (let i = 0; i < 20; i++) c.add(0, 0, 0, 0);
  expect(c.offsets.length).toBe(9);
});

test('stage definitions', () => {
  const s = stagesOf(
    { arrivalUs: 10000, agentUs: 300, recvUs: 9500, decodedUs: 12000, drawnUs: 12400 },
    1000,
  );
  expect(s).toEqual({ agent: 300, net: 200, decode: 2500, draw: 400, total: 3400 });
});

test('snapshot: no stages until synced, then p50/p95 over the last 2 s', () => {
  const st = new FrameStats();
  for (let i = 0; i < 10; i++) {
    st.delivered({ seq: i, arrivalUs: 1000, agentUs: 100, recvUs: 1500 });
    st.drawnFrame(i, 2000 + i * 100, 2500 + i * 100);
  }
  let s = st.snapshot(5000, {});
  expect(s.stages).toEqual({});
  expect(formatReadout(s)).toMatch(/^syncing/);
  for (let i = 0; i < 5; i++) st.clock.add(0, 0, 0, 0);
  s = st.snapshot(5000, { framesDropped: 2 });
  expect(s.synced).toBe(true);
  expect(s.framesDrawn).toBe(10);
  expect(s.framesDropped).toBe(2);
  expect(s.stages.agent?.p50).toBe(100);
  expect(s.stages.total?.p50).toBe(1500 + 400);
  expect(s.stages.total?.p95).toBe(1500 + 900);
  expect(formatReadout(s)).toMatch(/total\s+1\.9\s+2\.4/);
  // Older than 2 s falls out of the window.
  s = st.snapshot(2_002_600, {});
  expect(s.stages.total?.p50).toBe(2000); // frames 1 to 9 remain
  s = st.snapshot(9_000_000, {});
  expect(s.stages.total).toBeUndefined();
});
