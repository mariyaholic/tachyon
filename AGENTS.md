# tachyon — agent instructions

## What this repo is

Tachyon (atlas `mh-sugu-001`) indexes file names from the NTFS change journal into SQLite FTS5
trigrams and finds them as you type. M0 indexes names only.

## Build / test

`cargo fmt --all --check`, `cargo clippy --workspace --all-targets`, `cargo test --workspace`.

## Layout

`crates/core` (types, ranking, db, migration 0001), `crates/idx` (`tachyon-idx`, the only part that
opens a volume handle), `crates/app` (`tachyon` CLI, verbs, palette model, `theme.rs`),
`docs/spec-m0.md`.

## Conventions

The palette paints only from `crates/app/src/theme.rs` (canon tokens). The palette process never
needs a volume handle.

## Gotchas

Tachyon owns migration 0001 of `sugu.sqlite`, which Clipbase builds on.

<!-- uika:law:begin -->
## Uika estate law (generated; never this block)
- **Session start:** on open-ended resumption or multi-file edits, run mtime freshness scan and read `WORKSTACK.md` (`LEARNINGS.md` before heavy builds if present); skip on scoped/named targets.
- **Posture:** near-autopilot, secrets locked, self-edit lock full (governance files locked; `WORKSTACK.md` thread edits allowed, never its `Verification` section).
- **Git & names:** `<harness>.<role>` ({claude, codex, opencode, cline, gemini, commandcode, dsh, freebuff, mimo, hermes}; {tower, scout, impl, review, judge}; model is a field); branch `<feat|fix|docs|chore>/<kebab>` (<= 4 words). Never push or rewrite main.
- **Prose (ADR-0062):** direct claims with numbers and file names, noun-phrase headers, no metaphors (`skills/plain-prose`).
- **Native rendering (ADR-0077):** Chromium/WebView2 for prototyping/testing only; ship native rendering in live builds (`skills/native-rendering`).
- **Incidents & finish (ADR-0071):** log Encore SIM in `LEARNINGS.md` (if present) on failures, OOM, timeouts, or workarounds; update `WORKSTACK.md` with `From→To / Done / Next / Files / Verify / Blockers` and run repo tests (or `uika session check` if `uika` is on PATH).
<!-- uika:generated from estate.json; edit the source, not this file -->
<!-- uika:docs v1 · sha256:122c69acf9d1 -->
<!-- uika:law:end -->
