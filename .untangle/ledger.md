# Untangle ledger (worktree /Users/vr/Developer/couchjet-untangle, branch refactor/untangle from main 8077a09)
Additions chosen: Comments, Tests.
Baseline: cargo test --workspace all pass (649 pass, 6 ignored). deslop baseline: .untangle/deslop-baseline.txt
Note: main checkout has uncommitted edits in apps/apple (Controllers, Library, QuickMenu, StreamView), docs/windows-client-plan.md, site/ — not ours.

## Dispatches (step 2, problem listing; reason/opus medium, read-only)
| # | area | status | output |
|---|---|---|---|
| 1 | rp-proto | PARTIAL (8 fixes) | .untangle/problems-1.md |
| 2 | rp-core rp-net | PARTIAL (10 fixes) | .untangle/problems-2.md |
| 3 | rp-media rp-audio | PARTIAL (9 fixes) | .untangle/problems-3.md |
| 4 | rp-cli rp-psn rp-mic rp-bench | PARTIAL (10 fixes) | .untangle/problems-4.md |
| 5 | rp-ffi + apps/apple | PARTIAL (9 fixes) | .untangle/problems-5.md |
| 6 | apps/android | PARTIAL (8 fixes) | .untangle/problems-6.md |
