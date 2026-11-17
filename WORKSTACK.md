# WORKSTACK

## Threads

### backlog-f01-f29 (open)
- From→To: claude.tower → claude.impl
- Done: backlog written (`docs/feature-backlog.md`, F01–F29, R01–R09); baseline architecture written (`docs/architecture-baseline.md`, decisions D1–D5)
- Next: implement F01–F29 per the baseline; then claude.tower reviews; then a state-machine record and debug pass
- Files: docs/feature-backlog.md, docs/architecture-baseline.md, crates/*
- Verify: fmt --check; clippy -D warnings on host and x86_64-pc-windows-gnu; cargo test --workspace
- Blockers: D1 (palette-owned tachyon-ui.sqlite) and D4 (dark-only until canon light tokens) await owner confirmation; Windows-only behaviour is compile-checked only

## Verification
- (runbook pending)
