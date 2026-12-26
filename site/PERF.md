# Performance log — Lighthouse 100 without changing how it looks

Goal: Performance median (3 runs) = 100 on mobile and desktop, no visual
change (design lock green), Accessibility / Best Practices / SEO no lower
than baseline. Site: https://couchjet.app (Astro 7.4.13, static, on
Cloudflare Pages). Key pages: `/`, `/install`, `/guides`,
`/guides/ps5-remote-play-on-mac`. Interactions that must keep working:
download menu, FAQ toggles, copy-code button, hero gloss, hover/press.

## Baseline (2026-12-19, branch perf/lighthouse-100 from 936ca66)

Deployed https://couchjet.app, this Mac (host load varies; see variance note):

| Page | Mobile | Desktop | Notes |
| --- | --- | --- | --- |
| `/` | 90 median (71, 90, 100) | 100 | all-categories run: A11y/BP/SEO 100; LCP 1.0s, CLS 0, TBT 2760ms on the 71 run |
| `/install` | 78 (1 run) | — | TBT 1000ms |
| `/guides` | 100 (1 run) | — | TBT 0ms |
| `/guides/ps5-remote-play-on-mac` | 100 (1 run) | — | TBT 0ms |

Local production build (`astro preview`, worktree of HEAD): mobile median
100, desktop median 100 (`./lh.sh`). Local numbers on this machine swing
with host load from other sessions (load avg ~4.4 when measured), so the
deployed/preview medians and the metric each fix targets are the evidence,
not a single local score.

Top mobile audit by savings on deployed `/`: `bootup-time` /
`mainthread-work-breakdown` — script evaluation in the 64K `motion` bundle
(3060ms total on the slowest run, 722ms and 313ms on the next two).
`/install` shows the same attribution. Guides pages, which load no Motion
JS, already score 100.

## Research notes

- Stack (from `site/package.json` + `astro.config.mjs`): Astro 7.4.13,
  `@tailwindcss/vite` 4.3.5, `build.format: "file"`, Cloudflare Pages
  (`bun run deploy` = wrangler pages deploy, project `couchjet`).
- Motion 12.23.12 (motion.dev/docs/animate): `motion/mini` is WAAPI-only
  (~3.2KB) and cannot do independent transforms (`x/y/rotate/scale`), SVG
  `pathLength`, unregistered CSS variables, or number `onUpdate`
  animations; `type: "spring"` strings are unsupported
  (motion.dev/troubleshooting/mini-spring). This site uses all of those
  (feature-icon path draws, hover transforms, count-up, `--gx/--r` vars),
  so mini is not a drop-in. Named imports from `motion` tree-shake to a
  64K chunk (24K gzip); a namespace dynamic import balloons to 132K.
- PostHog is already dynamically imported
  (`src/lib/analytics/posthog.ts`) and is not on the critical path.
- Astro bundles component `<script>`s as deferred modules; the Motion
  chunk is shared by every component that imports `src/lib/motion.ts`.

## Design lock

`design-lock.spec.ts`: 4 key pages × 390px/1440px full-page screenshots
(prompt template), plus interaction tests (download menu, FAQ, copy-code
on `/install`). Baseline recorded, then re-run green unchanged (10 passed).

Masked, with reason: `canvas[data-gloss]` — `src/lib/gloss.ts` seeds the
shader with `Math.random()` per visit, so the hero backdrop differs every
load by design. Nothing else is masked.

## Fixes

1. `perf: lazy-load Motion after load/idle instead of at first paint`
   `src/lib/motion.ts` is now a facade with the same synchronous API;
   the real Motion bundle loads after window load + idle (or first
   pointer/key press) and queued calls replay in order. Initial Motion
   chunk: 64K → 3.7K. Design lock green (8/8 screenshots, download-menu,
   FAQ and copy-code interactions pass). Local `/` medians stay 100/100;
   the lazy chunk no longer appears in bootup-time.
   Note: the copy-code interaction was first written against the wrong
   page (skipped at baseline), then fixed to `/install/mac` with clipboard
   permissions — strengthening, screenshots unchanged.
2. `perf: run install hero UA swap inline before paint`
   `/install` mobile CLS was 0.098 (reproduced on unmodified baseline):
   the deferred UA script changed the hero button label, the row wrapped
   (48px → 84px) and `main` shifted 36px. The swap now runs in a parser-
   blocking inline script right after the hero row; final layout for
   every UA is unchanged (design lock green). `/install` mobile after:
   100, 100, 100 with CLS 0 (was 100, 97, 97 with CLS 0.098).
3. `perf: start decorative gloss shader at idle, poster covers until then`
   `Gloss.astro` deferred `startGloss` to `requestIdleCallback`
   (timeout 2000ms). Poster fallback is the designed no-WebGL state, so
   nothing changes visually (design lock green; canvases masked there
   for seed randomness). Home mobile TBT 90–140ms → 20ms; medians after
   all fixes, local build: `/` 100/100, `/install` 100/100.

## Summary

Scores before → after (local production build, median of 3; deployed
baseline in the table at the top — local runs on this loaded machine
swing, so treat single-run deltas with care):

| Page | Mobile before | Mobile after | Desktop after |
| --- | --- | --- | --- |
| `/` | 100 (local) / 90 (deployed median) | 100 | 100 |
| `/install` | 97 median locally (CLS 0.098) / 78 deployed (1 run) | 100 | 100 |
| `/guides`, article | 100 | unchanged | — |

All-categories local runs after: Performance, Accessibility,
Best Practices, SEO all 100 on `/` and `/install` — nothing lower than
baseline. Design lock: 11/11 green after every fix (8 screenshots +
download menu, FAQ, copy-code). Masked in the lock: gloss canvases only
(random shader seed per visit).

Kept fixes: (1) lazy-load Motion behind the `motion.ts` facade,
(2) install hero UA swap inline before paint, (3) gloss shader starts
at idle. Each is its own `perf:` commit with the design lock re-run.

Open blockers: preview deploy + deployed medians + PageSpeed API check
still pending — see below. Work is on branch `perf/lighthouse-100` in
worktree `../couchjet-perf` (from 936ca66); the dirty spacing-token
changes on `main` are untouched and will need a merge with fix (2)'s
file, `site/src/pages/install.astro`.

## Blockers

- PageSpeed Insights API (keyless) returns 429 quota-exceeded, so the
  `strategy=mobile|desktop` check needs a Google API key.
- Preview deploy needs a login to the project's Cloudflare account.
