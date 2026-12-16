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

## Wave 1 (step 4), reason/opus medium, each in own worktree
| id | worktree/branch | agent | status |
|---|---|---|---|
| W1a rp-proto R1/R2/R3/R14/R16 | couchjet-w1a untangle/w1a | a441f6a6caaa7dd50 | DONE, merged |
| W1b rp-media R8 | couchjet-w1b untangle/w1b | ac21ce1d8c9158b24 | DONE, merged |
| W1c rp-cli/psn R12/R4psn/R11 | couchjet-w1c untangle/w1c | a531f29d5f64c4d8f | DONE, merged |

## Wave 2
| id | worktree/branch | route | status |
|---|---|---|---|
| W2a rp-core R4 + R1/R2 consumers + rp-media Codec drop | couchjet-w2a untangle/w2a | reason/opus medium | DONE, merged |
| W1d rp-cli Button/Console + rp-media window poll | couchjet-w1d untangle/w1d | build/sonnet medium | PARTIAL, merged (step 3 deferred) |
| W2b rp-core R5/R6/R7 (+carried) | couchjet-w2b untangle/w2b | reason/opus medium | DONE, merged |
| gates on refactor/untangle after W2a | - | bg shell bj96i7tgz | HARNESS_GATES: PASS (test,lint,typecheck,build,swifttest) |
| W2c rp-core R9/R10/R11 + carried | couchjet-w2c untangle/w2c | reason/opus medium | DONE, merged |
| W4 Rust cleanup (deferred items) | couchjet-w4 untangle/w4 | reason/opus medium | DONE, merged (steps 3-5 finished in resumed session) |
| gates after W2c | - | bg shell b6tcn2mqg | HARNESS_GATES: PASS (test,lint,typecheck,build,swifttest) |
| gates after W4 merge | - | foreground | HARNESS_GATES: PASS (test,lint,typecheck,build,swifttest) |
| Wave 3 (rp-ffi + apps + PS4 internet) | couchjet-untangle direct | this session | DONE, gates PASS; gradle compile+unit tests pass |
