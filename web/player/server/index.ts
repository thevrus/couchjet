// Entry point for `pnpm server`. Config comes from the environment and is
// validated with Zod Mini at startup, so a bad port or host fails
// immediately instead of half-binding later.

import { serve } from '@hono/node-server';
import * as z from 'zod/mini';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createApp } from './app.js';

const defaultDist = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'dist');

const EnvSchema = z.object({
  PORT: z._default(
    z.pipe(z.coerce.number(), z.int().check(z.minimum(1), z.maximum(65535))),
    8787,
  ),
  HOST: z._default(z.string().check(z.minLength(1)), '127.0.0.1'),
  PLAYER_DIST: z._default(z.string().check(z.minLength(1)), defaultDist),
});

const env = z.parse(EnvSchema, process.env);
const app = createApp({ distDir: env.PLAYER_DIST });

serve({ fetch: app.fetch, port: env.PORT, hostname: env.HOST }, (info) => {
  console.log(`rp-web-player server on http://${info.address}:${info.port} serving ${env.PLAYER_DIST}`);
});
