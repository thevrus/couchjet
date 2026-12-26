// Hono app for the web player (docs/web-client-plan.md): the local
// API/static server, and the shape of the future Cloudflare signalling
// Worker (section 7). It does not proxy the WebSocket or carry video:
// in dev, Vite proxies `/ws` to the Rust agent; on a LAN, the agent
// itself serves the built player over HTTPS. A LAN browser needs that
// HTTPS for a WebCodecs secure context, which a plain local HTTP
// server cannot give it.

import { Hono } from 'hono';
import * as z from 'zod/mini';
import { readFile, stat } from 'node:fs/promises';
import path from 'node:path';

export const HealthSchema = z.object({
  ok: z.literal(true),
  service: z.literal('rp-web-player'),
});
export type Health = z.infer<typeof HealthSchema>;

export interface ServerConfig {
  /** Directory with the Vite build output to serve. */
  distDir: string;
}

const MIME: Record<string, string> = {
  html: 'text/html; charset=utf-8',
  js: 'text/javascript',
  mjs: 'text/javascript',
  css: 'text/css',
  json: 'application/json',
  svg: 'image/svg+xml',
  png: 'image/png',
  ico: 'image/x-icon',
  wasm: 'application/wasm',
};

function contentType(name: string): string {
  const e = name.slice(name.lastIndexOf('.') + 1).toLowerCase();
  return MIME[e] ?? 'application/octet-stream';
}

/** Read one file out of distDir, or null. Path segments are checked, never trusted. */
async function readDistFile(distDir: string, urlPath: string): Promise<Response | null> {
  let rel: string;
  try {
    rel = decodeURIComponent(urlPath).replace(/^\/+/, '');
  } catch {
    return null;
  }
  const parts = rel.split('/').filter((p) => p !== '' && p !== '.');
  if (parts.length === 0 || parts.some((p) => p === '..')) return null;
  const root = path.resolve(distDir);
  const full = path.resolve(root, ...parts);
  if (full !== root && !full.startsWith(root + path.sep)) return null;
  try {
    const st = await stat(full);
    if (!st.isFile()) return null;
    const bytes = await readFile(full);
    return new Response(bytes, {
      headers: { 'Content-Type': contentType(full) },
    });
  } catch {
    return null;
  }
}

export function createApp(config: ServerConfig): Hono {
  const app = new Hono();

  // Same headers as the agent's HTTP layer (plan 3.2): no-store keeps a
  // stale player out of caches, cross-origin isolation gives
  // performance.now() its fine resolution.
  app.use(async (c, next) => {
    await next();
    c.header('Cache-Control', 'no-store');
    c.header('Cross-Origin-Opener-Policy', 'same-origin');
    c.header('Cross-Origin-Embedder-Policy', 'require-corp');
  });

  app.get('/api/health', (c) => {
    const body: Health = z.parse(HealthSchema, { ok: true, service: 'rp-web-player' });
    return c.json(body);
  });

  app.get('/*', async (c) => {
    const urlPath = c.req.path;
    if (urlPath.startsWith('/api/')) return c.json({ error: 'not found' }, 404);
    const file = await readDistFile(config.distDir, urlPath);
    if (file) return file;
    // SPA fallback: extensionless paths get the player page itself.
    const last = urlPath.split('/').pop() ?? '';
    if (!last.includes('.')) {
      const index = await readDistFile(config.distDir, '/index.html');
      if (index) return index;
    }
    return c.json({ error: 'not found' }, 404);
  });

  return app;
}
