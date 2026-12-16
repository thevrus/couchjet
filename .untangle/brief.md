# Problem-listing brief (read-only)

Repo: /Users/vr/Developer/couchjet-untangle (a git worktree of couchjet: a PlayStation Remote Play client. Rust workspace in crates/rp-*, Apple app in apps/apple (Swift, calls Rust via crates/rp-ffi), Android app in apps/android (Kotlin, also via rp-ffi)).
Do NOT edit any source file. Do NOT run anything that connects to a console/device (no `rp play`, no devicectl/adb). You may run cargo check, grep, git log, and deslop-please. The only file you write is your output file.

Goal: list every place in YOUR AREA where the code answers this wrong: **should these pieces change together?** Three ways to get it wrong:

Hidden links (must change together, but the code doesn't show it):
- copies of logic or values (constants, tables, parsers, enums duplicated across files/crates/languages, incl. Rust<->Swift/Kotlin)
- a module reading a global/env var/file set by another module
- a feature split across folders/files by layer when one change needs all of them
- a call order or convention callers just have to know

Needless links (tied together, change for different reasons):
- callers depending on internals (pub fields, leaking types)
- stable code importing more volatile code (wrong dependency direction)
- a general function with a parameter only one workflow understands
- shallow modules whose interface changes whenever internals do

Surplus (no reason of its own to change):
- pass-through wrappers
- extension points/config for things that never vary
- dead code (check with grep across the whole repo, incl. apps/ and examples/benches)

Special cases (record every one; they reveal missing design): an `if` for one value, a parameter for one specific caller, a swallowed error (`let _ =`, `.ok()`, `catch {}`, `try?`), a retry or sleep, a disabled/#[ignore] test, platform/console-model special-casing (PS4 vs PS5) scattered rather than in one place.

Also list, separately:
- COMMENTS that only restate the implementation (remove candidates). Do NOT list comments that explain something outside the code (console/Sony protocol behaviour, OS quirks, measurements) — those stay.
- TESTS that would not catch a real bug: tests that repeat the implementation, tests tied to internals rather than behaviour, tests that can't fail.

Use git as evidence: `git log --format= --name-only -- <path> | sort | uniq -c | sort -rn | head` and co-change of files (`git log --format=%H -- A` vs B) show what changes together.
Existing known debt is listed in .harness/deslop-allow.txt and AGENTS.md (some field leaks are kept on purpose: Ctrl::out, RudpChannel::read_timeout, VtMetalSink::synchronous, Inner::link, Inner::ps4). Read AGENTS.md and GLOSSARY.md first.

Be concrete: every item has file:line and one sentence saying what must change together (or why it is tied needlessly) and what breaks. No vague items ("could be cleaner"). Prefer depth over coverage of trivia, but cover the whole area. After listing, propose root fixes: group problems under the ONE fix behind several of them, as if the system had known today's requirements from the start; say what moves where and what the new interface is. Flag fixes that cross into another area.

Output: write markdown to the output file named in your task, with sections: ## Fixes (each fix with its problems nested beneath), ## Unattached problems, ## Special cases kept (needed by the system, with reason), ## Restating comments (file:line list), ## Weak tests (file:test name, which kind, why).
Then reply with exactly:
status: DONE | PARTIAL | BLOCKED
completed: [...]  skipped: [...] (with reason)
counts: {fixes, problems, special_cases, comments, weak_tests}
top3: the three highest-leverage fixes, one line each
uncertainties: [...]
