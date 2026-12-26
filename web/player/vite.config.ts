import { defineConfig } from 'vitest/config';

// Dev and prod split (docs/web-client-plan.md):
// - `pnpm dev` (Vite) serves the player with HMR and proxies `/ws` to the
//   Rust agent and `/api` to the Hono server, so the page stays same-origin.
// - The Rust agent (rp-web) serves the built `dist/` over HTTPS on a LAN.
//   Hono is the local API/static server and the shape of the future
//   Cloudflare signalling Worker, not the LAN front door: a LAN browser
//   needs the agent's HTTPS for a WebCodecs secure context.
const wsTarget = process.env.RP_WEB_WS_TARGET ?? 'ws://127.0.0.1:8080';
const apiTarget = process.env.RP_API_TARGET ?? 'http://127.0.0.1:8787';

export default defineConfig({
  server: {
    proxy: {
      '/ws': { target: wsTarget, ws: true },
      '/api': { target: apiTarget },
    },
  },
  build: {
    outDir: 'dist',
  },
  test: {
    environment: 'node',
    include: ['test/*.test.ts'],
  },
});
