import { test, expect, beforeAll, afterAll } from 'vitest';
import { mkdtemp, mkdir, writeFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import * as z from 'zod/mini';
import { createApp, HealthSchema } from '../server/app.js';

let distDir: string;
let app: ReturnType<typeof createApp>;

beforeAll(async () => {
  distDir = await mkdtemp(path.join(tmpdir(), 'rp-web-player-'));
  await mkdir(path.join(distDir, 'assets'));
  await writeFile(path.join(distDir, 'index.html'), '<h1>player</h1>');
  await writeFile(path.join(distDir, 'assets', 'app.js'), 'console.log(1)');
  app = createApp({ distDir });
});

afterAll(async () => {
  await rm(distDir, { recursive: true, force: true });
});

test('GET /api/health returns the schema shape with isolation headers', async () => {
  const res = await app.request('/api/health');
  expect(res.status).toBe(200);
  expect(z.parse(HealthSchema, await res.json())).toEqual({ ok: true, service: 'rp-web-player' });
  expect(res.headers.get('cache-control')).toBe('no-store');
  expect(res.headers.get('cross-origin-opener-policy')).toBe('same-origin');
  expect(res.headers.get('cross-origin-embedder-policy')).toBe('require-corp');
});

test('GET / serves the built index page', async () => {
  const res = await app.request('/');
  expect(res.status).toBe(200);
  expect(res.headers.get('content-type')).toContain('text/html');
  expect(await res.text()).toBe('<h1>player</h1>');
});

test('GET nested asset serves JavaScript', async () => {
  const res = await app.request('/assets/app.js');
  expect(res.status).toBe(200);
  expect(res.headers.get('content-type')).toBe('text/javascript');
  expect(await res.text()).toBe('console.log(1)');
});

test('extensionless unknown paths fall back to the player page', async () => {
  const res = await app.request('/play');
  expect(res.status).toBe(200);
  expect(await res.text()).toBe('<h1>player</h1>');
});

test('unknown assets and api routes are JSON 404s', async () => {
  const asset = await app.request('/assets/missing.js');
  expect(asset.status).toBe(404);
  expect(await asset.json()).toEqual({ error: 'not found' });
  const api = await app.request('/api/nope');
  expect(api.status).toBe(404);
  expect(await api.json()).toEqual({ error: 'not found' });
});

test('path traversal never escapes the dist directory', async () => {
  for (const p of ['/%2e%2e%2findex.html', '/assets/%2e%2e%2f%2e%2e%2fetc%2fpasswd']) {
    const res = await app.request(p);
    expect(res.status).toBe(404);
  }
});
