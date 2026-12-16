# Refactor worker brief

You are executing part of a structural refactor of couchjet (PlayStation Remote Play client; Rust workspace crates/rp-*).
Read first: AGENTS.md, GLOSSARY.md, .untangle/log.md (root fixes R1..R16), and the problems-N.md sections your task names.

Rules:
- Work ONLY in your worktree (given in the task). Commit there on your branch in small commits (one per root fix or sub-step), message style: one plain sentence saying what changed. End each commit message with the line: Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>
- Do not push. Do not touch apps/ (Swift/Kotlin) or the uniffi-exported shape of crates/rp-ffi (the apps call it) unless your task says so; if a fix needs that, stop at the Rust side and list it under skipped.
- Never connect to a console or device. Never read or print ~/.config/rp.
- Before writing code against a third-party crate API you are unsure of, check its docs (context7 if available, else docs.rs).
- Behaviour must stay the same, apart from real bugs the structure fixes (list each such bug in findings).
- Fix the cause, from first principles: pieces that change together end up together; pieces that don't, aren't tied; everything depends on what changes less. No mechanical moves just to hide a lint. Remove special cases the redesign makes unnecessary; keep ones still needed.
- Do NOT do the comments pass or the tests-removal pass (a later wave does). Do keep tests compiling and passing; update tests that break only because internals moved so they check behaviour.
- Verifier, run after your last edit and report the verbatim last lines:
  cargo test --workspace 2>&1 | grep -E '^test result|FAILED|error\[' | sort | uniq -c
  cargo clippy --workspace --all-targets -- -D warnings 2>&1 | tail -3
  deslop-please --allow .harness/deslop-allow.txt 2>&1 | tail -15
  If clippy or tests fail, fix before stopping. If deslop flags a NEW item you caused, fix it. If you fix an allow-listed item, delete its line from .harness/deslop-allow.txt.
- Budget: you have limited turns. Read with targeted ranges, not whole 2000-line files. If you are running low, commit what compiles and passes, and report PARTIAL with exact remaining steps.

Return exactly:
status: DONE | PARTIAL | BLOCKED
completed: [root fix / sub-step -> commit sha]
skipped: [item, reason]
bugs_fixed: [{claim, location, evidence}]
cross_area_followups: [what another crate/app must change next]
commands_run + verbatim verifier output
uncertainties: [...]
