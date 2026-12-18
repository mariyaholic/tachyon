<!-- encore:sim -->
# Learnings (Encore SIM Memory, ADR-0071)

New entries follow the Structured Incident Memory schema (`arXiv:2611.18856v1`):
`Area` (`skills|video|deploy|design|state-machines|delegation|cli|security|data`), `Problem cluster`, `Root cause`, `Rationale`, `Predicted vs observed`, and `Provenance`.

## 2026-12-18 — SQLite default busy backoff vs parallel walk chunk yields
- **Area:** `state-machines`
- **Problem cluster:** `walk::tests::another_writer_gets_in_between_chunks` failed intermittently when the parallel directory walk yielded only after cumulative write-lock time exceeded `WALK_CHUNK_TIME` (250 ms).
- **Root cause:** SQLite's `sqliteDefaultBusyCallback` backs off in steps `{1, 2, 5, 10, 15, 20, 25, 25, 25, 50, 50, 100}` ms. With rows pre-buffered from parallel workers, two consecutive 2,000-row chunks held the lock for ~240 ms with <1 ms between commits, leaving the competing writer asleep in a 50–100 ms busy step until after the last `stop()` poll.
- **Rationale:** Triggering `WALK_YIELD` (100 ms) inside `YieldPacer::after_flush` whenever either `held_since_yield >= WALK_CHUNK_TIME` or `chunks_since_yield >= 2` (resetting when disk I/O naturally leaves a >= 100 ms gap) guarantees a concurrent writer enters within two chunks in both debug and release builds while halving sleep overhead on fast disks.
- **Predicted vs observed:** Predicted a 250 ms cumulative hold threshold would trigger after two debug chunks; observed two chunks taking ~240 ms total and skipping the yield until after row 6,001. With the 2-chunk cap in `after_flush`, `another_writer_gets_in_between_chunks` passed 5/5 runs and fresh 40,600-entry walk time dropped from 9,382.7 ms to 2,744.8 ms.
- **Provenance:** PR #17 (`fix/gui-index-hardening`), `crates/idx/src/walk.rs`.

## 2026-12-18 — POSIX walk paths rejected by AccessFilter due to backslash join
- **Area:** `data`
- **Problem cluster:** Short (`mo`), filter (`ext:pdf`), and smart queries returned exit code 7 (`NoMatch`) with `filtered_by_access = 200` on Linux walk indexes while FTS queries succeeded.
- **Root cause:** `tachyon_core::paths::join_child_path` unconditionally joined parent and child with `\`, turning `/tmp/bench` + `dir` into `/tmp/bench\dir`. Short, filter, and smart drivers reconstruct paths via `resolve_frn_path`, so `AccessFilter` probed a nonexistent path containing backslashes.
- **Rationale:** Detecting POSIX roots (`parent.starts_with('/') && !parent.contains('\\')`) in `join_child_path` selects `/` on POSIX mounts while keeping `\` on Windows paths (`C:\`, `\\server\share`).
- **Predicted vs observed:** Predicted baseline Linux benchmark queries for `mo` and `ext:pdf` would return exit 0; observed exit 7 on both before the fix and exit 0 with 9.95 ms / 10.85 ms latency afterward.
- **Provenance:** PR #17 (`fix/gui-index-hardening`), `crates/core/src/paths.rs`.
