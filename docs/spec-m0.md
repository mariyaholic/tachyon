# Tachyon — architecture detail and M0 build contract

Author: Buffy (freebuff.impl). Owner: Maria. Date: 2026-11-12. Status: implementation specification;
latency and memory numbers are acceptance targets, not measurements — no Tachyon code exists.

Authority: [atlas card `mh-sugu-001`, suite `sugu`](../app-atlas/sugu.md) · [suite architecture §2 Kern, §3 classes,
§4 ladder, §5 sugu](../app-suite-architecture.md) · [sibling spec: Iro](iro-m0.md) (ledger style) ·
[Moji hardening](moji-hardening-0.3.md) (probe/exit convention).

Registry claim to beat, verbatim: **"<= 30 MB working set · 1M filenames indexed < 8 s · query
< 20 ms · 0% idle CPU"**.

Tachyon is the suite's search spine: type, get the thing, from an index that keeps itself current. M0
is the **filename** index only — no content, no previews, no plugins. Content search is H2 and is
where the registry's `tachyon_content` table is born; M0 must not create it empty "for later".

## 1. Crate layout — two binaries, one library

Tachyon is the first resident app in the atlas with a privileged component, so the crate is split in
the manifest, not at runtime: the indexer needs a volume handle; the palette must never need one.

```text
tachyon/
  Cargo.toml                     # workspace: [tachyon-core, tachyon, tachyon-idx]
  Cargo.lock
  crates/core/src/lib.rs         # shared types, ranking, db, paths — no Windows-only code
  crates/core/src/db/mod.rs
  crates/core/src/db/migrations.rs
  crates/core/migrations/0001.sql
  crates/core/src/rank.rs        # fuzzy scoring, tie-breaks
  crates/core/src/query.rs       # FTS + fallback, result shaping
  crates/core/src/paths.rs       # FRN chain -> path, cached
  crates/core/src/probe.rs       # Kern probe document
  crates/core/src/exit.rs        # Exit enum
  crates/core/src/config.rs
  crates/app/src/main.rs         # palette (egui), tray, hotkey, single-instance
  crates/app/src/palette.rs
  crates/app/src/tray.rs
  crates/app/src/actions.rs      # open / reveal / copy path / run verb
  crates/idx/src/main.rs         # indexer: USN reader + walk mode + service host
  crates/idx/src/usn.rs          # FSCTL_READ_USN_JOURNAL, MFT record parsing
  crates/idx/src/walk.rs         # fallback enumeration
  crates/idx/src/service.rs      # Windows service wrapper (cfg windows)
  tests/                         # see §9
```

```toml
[dependencies]                    # crates/core
kern-core   = { path = "../../kern/core" }
kern-db     = { path = "../../kern/db" }
kern-probe  = { path = "../../kern/probe" }
kern-hotkeys= { path = "../../kern/hotkeys" }   # crates/app only
rusqlite = { version = "0.37", features = ["bundled"] }
clap = { version = "4", features = ["derive"] }
thiserror = "2"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
egui = { version = "0.31", default-features = false, features = ["default_fonts"] }   # app only
eframe = { version = "0.31", default-features = false, features = ["glow"] }           # app only
[target.'cfg(windows)'.dependencies]
windows = { version = "0.61", features = [
  "Win32_Foundation","Win32_Storage_FileSystem","Win32_System_IO",
  "Win32_System_Ioctl","Win32_Security","Win32_System_Threading",
  "Win32_UI_Shell","Win32_UI_WindowsAndMessaging","Win32_System_Services"] }
```

`bundled` SQLite is required: the FTS5 build must be verified at open
(`sqlite_compileoption_used('ENABLE_FTS5') = 1`), and the trigram tokenizer needs ≥ 3.34, which
`rusqlite 0.37`'s bundle provides.

## 2. Two index modes, chosen by privilege — stated up front

| Mode | Needs | Speed | Coverage | When |
|---|---|---|---|---|---|
| `usn` | one elevated install of `tachyon-idx` as a **per-machine service** (or a single elevated `tachyon index --volume`) | 1M filenames < 8 s initial, incremental in ms | every NTFS volume with the USN journal enabled | default when installed |
| `walk` | nothing | 1M filenames ≈ 45–90 s cold, incremental on a 15 min timer | any directory, including network shares and exFAT | fallback, and the only mode for non-NTFS roots |

The registry's kill criterion ("if USN journal reading needs elevation on current Windows; then the
indexer falls back to a slow walk and the 8 s claim is withdrawn") is **exactly this table**: the
8 s claim is scoped to `usn`, the palette works identically in `walk`, and `tachyon status` prints
which mode is live and *why*. The palette never asks for elevation; installing the service is the one
elevated action, done once, and it is removable (`tachyon service remove`).

M0 ships both modes. Shipping only `walk` would make the 8 s budget a lie; shipping only `usn` would
make the app unusable for anyone who will not elevate.

## 3. Index design

### 3.1 USN path (no MFT scrape, no kernel driver)

M0 reads the change journal, not the MFT: it is the API Microsoft documents for this
(`FSCTL_READ_USN_JOURNAL`), it needs no driver, and it gives `(FRN, parent FRN, name, reason)` at
every change. Full paths are reconstructed by walking `parent_frn` up to the root, with an in-memory
LRU of resolved FRN → path (8,192 entries, ~1 MB).

1. Open `\\.\C:` with `GENERIC_READ` + `FILE_SHARE_READ|WRITE|DELETE`. Failure `ERROR_ACCESS_DENIED`
   ⇒ report `walk` as the available mode, never retry in a loop.
2. `FSCTL_QUERY_USN_JOURNAL` for `UsnJournalID` and `NextUsn`.
3. First run: enumerate the MFT **once** through `FSCTL_ENUM_USN_DATA` (this is what makes the
   initial 1M in < 8 s possible; a directory walk is not). Store every record.
4. Incremental: `FSCTL_READ_USN_JOURNAL` from the stored `next_usn` in 1 MB buffers, batch-upserting
   512 records per transaction. Persist `next_usn` **after** the transaction commits — a crash
   re-reads a window, which is idempotent (upserts), never loses a file.
5. Journal deleted/recreated (`USN_REASON_JOURNAL_DELETE` or an ID mismatch): rebuild the volume from
   scratch and record the event in `tachyon_events`.
6. Rename: USN delivers old-name and new-name records with `FILE_RENAME_OLD_NAME`/`NEW_NAME`; apply
   both. A rename across directories changes `parent_frn`, which the same record carries.
7. Deletion: `FILE_DELETE` removes the row and every row whose `parent_frn` is that FRN (a directory
   delete arrives as one record; children are removed in a recursive CTE).

### 3.2 Walk path

Breadth-first `ReadDirectoryChangesW`-free enumeration with a bounded work queue (64 dirs),
`FILE_FLAG_BACKUP_SEMANTICS`, reparse points skipped by default (`--follow-links` opts in, cycle
detection by `(volume serial, FRN)`). Incremental runs stat directories and descend only where
`mtime` moved; a full rescan is `--rebuild`. Synthetic ids for walk entries are
`xxh3(volume_id || canonical_path)` — stable across runs, unlike an FRN.

### 3.3 Storage — `sugu.sqlite`, migration 0001

Written **only** by `tachyon-idx`; the palette opens it read-only (`SQLITE_OPEN_READONLY`,
`query_only=1`). That is the writer rule for this ledger and it is enforced in code by two distinct
open functions.

**Tachyon is the first writer of `sugu.sqlite` and owns migration 0001.** Clipbase shares the same
file and follows in 0002 with its own `clipbase_*` tables only (see [Clipbase M0](clipbase-m0.md) §3).
The discipline, binding on both: an app creates only tables it owns, in the next migration it is
allowed to author; `PRAGMA user_version` is never lowered; a file whose version exceeds the app's
known maximum is refused (exit 4, `ledger.newer`); migrations run in `BEGIN IMMEDIATE` under the
migrate lock so a concurrent start exits 6 rather than interleaving. Tachyon's known maximum is 1
until 0002 exists on disk; from then on it knows 2 and idles at the higher number. Neither app may
add an index to the other's tables — that is a new migration by the owner.

```sql
-- migrations/0001.sql   (user_version = 1)
CREATE TABLE tachyon_volumes (
  id           INTEGER PRIMARY KEY,             -- 1..N, stable
  mount        TEXT NOT NULL UNIQUE,            -- "C:\\", "D:\\", or "\\\\nas\\share"
  serial       INTEGER,                         -- NTFS volume serial, NULL in walk mode
  mode         TEXT NOT NULL CHECK(mode IN ('usn','walk')),
  journal_id   INTEGER,                         -- USN journal id, NULL in walk mode
  next_usn     INTEGER NOT NULL DEFAULT 0,
  root_frn     INTEGER,                         -- 5 on NTFS
  indexed_at   INTEGER,
  state        TEXT NOT NULL CHECK(state IN ('idle','indexing','stale','error'))
);

CREATE TABLE tachyon_files (
  volume_id  INTEGER NOT NULL REFERENCES tachyon_volumes(id) ON DELETE CASCADE,
  frn        INTEGER NOT NULL,                  -- FRN (usn) or xxh3 (walk)
  parent_frn INTEGER NOT NULL,
  name       TEXT NOT NULL,                     -- the leaf name only
  depth      INTEGER NOT NULL,
  kind       TEXT NOT NULL CHECK(kind IN ('file','dir','link')),
  size       INTEGER,
  mtime      INTEGER,
  attrs      INTEGER NOT NULL DEFAULT 0,        -- FILE_ATTRIBUTE_* bitmask
  PRIMARY KEY (volume_id, frn)
) WITHOUT ROWID;

CREATE INDEX tachyon_files_parent ON tachyon_files(volume_id, parent_frn);
CREATE INDEX tachyon_files_mtime  ON tachyon_files(mtime DESC) WHERE kind = 'file';
CREATE INDEX tachyon_files_size   ON tachyon_files(size DESC)  WHERE kind = 'file';

CREATE VIRTUAL TABLE tachyon_fts USING fts5(
  name, path UNINDEXED, volume_id UNINDEXED, frn UNINDEXED,
  tokenize = "trigram case_sensitive 0"
);

CREATE TABLE tachyon_events (
  id        INTEGER PRIMARY KEY,
  at        INTEGER NOT NULL,
  volume_id INTEGER REFERENCES tachyon_volumes(id) ON DELETE SET NULL,
  kind      TEXT NOT NULL,                      -- journal_reset|rebuild|error|install|upgrade
  detail    TEXT NOT NULL DEFAULT ''
);

CREATE TABLE tachyon_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE INDEX tachyon_events_at ON tachyon_events(at DESC);
```

**Why trigram FTS.** Substring search is the whole point of a launcher (`kon` should find
`kotonoha_keynote.png`), and the default tokenizer cannot do substrings. Trigram costs ~3–4× the
index size of a word index; on 1M names that is ~120–180 MB of DB, which is acceptable for a
30 MB *process* budget because SQLite streams pages through a 2 MiB page cache (Kern default) rather
than mapping the file. If the DB exceeds 400 MB on the reference machine, M0 falls back to
`unicode61 prefix='2 3'` plus a `LIKE` probe on the top 50 candidates, and the fallback is recorded
in `tachyon_meta`.

**Ranking.** SQLite returns candidates; `rank` scores them in Rust: exact > prefix > word-start >
substring, then shorter path, then more-recent `mtime`, then `kind='dir'` first for equal scores.
Deterministic total order (last tie-break: `(volume_id, frn)`), so a test can assert the exact order.

**Retention.** Nothing is deleted by time — an index that forgets last year's files is a broken
index. Deletions follow the filesystem (§3.1 step 7). `tachyon_events` is trimmed to 2,000 rows.
If the DB's freelist exceeds 32 MiB after a delete burst, `tachyon-idx` runs `PRAGMA
incremental_vacuum` (auto_vacuum=INCREMENTAL) once, never a full `VACUUM` on a timer.

### 3.4 Privacy posture (stated, not implied)

The index is a list of every filename on the machine. M0: DB in `%LOCALAPPDATA%\uika\sugu.sqlite`,
inheriting the user's ACL, unencrypted (documented), never sent anywhere, no content, no hashes of
contents, no cloud. `--exclude` takes glob patterns and *drops* matches at ingest, so an excluded
folder is not merely hidden from results. `tachyon status` prints the count and size so the user can
see the exposure; `tachyon wipe` deletes the DB and explains what that costs (a rebuild).

## 4. Command surface and exit codes

| Invocation | Behaviour |
|---|---|
| `tachyon query TEXT [--limit N] [--kind file\|dir] [--root PATH] [--json]` | ranked results to stdout; `--json` is one array; no matches is exit 7 (empty TEXT is exit 0) |
| `tachyon open ID` / `tachyon reveal ID` | hand the path to the shell (`ShellExecuteW` / `explorer /select,`); a missing target is exit 3 |
| `tachyon status [--json]` | modes, volumes, row counts, DB bytes, last USN, staleness, hotkey state |
| `tachyon index [--volume C] [--walk DIR] [--rebuild] [--once] [--limit N]` | run the indexer in the foreground; `--once` exits after one pass; `--volume` takes `C`, `C:` or `C:\`, and a volume with no change journal is exit 4 |
| `tachyon service install\|remove\|start\|stop` | Windows only; install/remove the per-machine indexer service |
| `tachyon wipe [--yes]` | delete the DB; refuses without `--yes` (exit 2) |
| `tachyon probe [--json]` | probe document (§5.2) |
| `tachyon` (no args) | open the palette window (app binary); `--probe` and `--status` work without a window |

| Code | Name | Means |
|---|---|---|
| 0 | `Ok` | success |
| 1 | `Io` | DB, path or shell failure |
| 2 | `Cli` | bad arguments, missing `--yes`, unknown volume |
| 3 | `NotFound` | the selected result no longer exists (index raced the filesystem) |
| 4 | `Refused` | operation blocked: non-NTFS volume asked for `usn`, exclusion would empty the index |
| 5 | `Unsupported` | not Windows, service control unavailable, hotkey taken by another app |
| 6 | `Busy` | another indexer holds the write lock (only one writer, ever) |
| 7 | `NoMatch` | **not an error.** `tachyon query` ran and found nothing. Only `query` returns it. grep uses 1 for this; 1 is `Io` here, so it takes the next free code (owner decision, 2026-11-18) |

The palette and the indexer are separate processes on purpose: a modal palette that blocks on a
1M-record scan is the failure mode of every launcher that ships a single binary.

## 5. Budgets, measurement, failure thresholds

Class **resident**: ≤ 30 MB working set, 0% idle CPU, no network, no elevation for the palette.

| Metric | Target | Fails when | Method |
|---|---|---|---|
| Palette working set, idle 30 min | ≤ 30 MB | > 30 MB p95 | `Get-Process tachyon` ×20 samples |
| Indexer working set, 1M initial | ≤ 120 MB | > 160 MB | sampler during `index --rebuild` |
| Initial index, 1M filenames, warm cache | < 8 s | > 12 s | `Measure-Command` on the synthetic corpus |
| Initial index, 1M, cold cache | report only | — | recorded in probe, no gate (disk-bound) |
| Incremental batch, 1,000 USN records | < 50 ms | > 150 ms | fixture journal replay |
| Query p95, 1M index | < 20 ms | > 40 ms | 200 queries, `--json`, `Measure-Command` |
| Palette show (hotkey → first paint) | < 50 ms | > 120 ms | 20 timed hotkeys, screen-side stopwatch |
| Idle CPU over 10 min | 0.0% | > 0.5% | `Get-Counter` mean |
| DB size per 1M names (trigram) | ≤ 200 MB | > 400 MB | file size after rebuild |
| Binary `tachyon.exe` | ≤ 6 MB | > 7 MB | release artefact |
| Binary `tachyon-idx.exe` | ≤ 4 MB | > 5 MB | release artefact |

**The 8 s / 1M target depends on `FSCTL_ENUM_USN_DATA`.** A directory walk over 1M names with
antivirus on the hook takes 45–90 s and cannot be optimised to 8 s by any amount of Rust. So the gate
is measured on the `usn` path with a warm cache, and the walk number is published beside it — a
single number that hides which path it came from is the dishonest version of this budget.

### 5.1 Synthetic corpus

`tests/corpus.rs` generates 1M names deterministically (xxh3-seeded, no RNG at runtime, fixed seed
in the test), spread over a 200k-directory tree, sizes 0–5 GB, mtimes walked backwards from a fixed
epoch — **fixed epoch**, so `mtime` ordering tests are stable. The corpus is generated into a temp
dir on NTFS, indexed, queried with the 200-query set, then dropped. CI runs it nightly; PRs run a
10k-name version.

### 5.2 Probe document

```json
{"v":1,"app":"tachyon","version":"0.1.0","class":["resident","ui"],
 "features":["usn","walk","fts-trigram","hotkey","tray","open","reveal","service"],
 "modes":{"usn":{"needs":"elevated install","available":null},"walk":{"needs":"none","available":true}},
 "budgets":{"palette_mb":30,"index_1m_s":8,"query_ms":20,"idle_cpu_pct":0.0},
 "measured":{"index_1m_s":null,"query_ms":null,"palette_mb":null,"at":null,"method":"scripts/measure.ps1"}}
```

## 6. Merge points (L-level)

| Point | Level | Requirement | Status |
|---|---|---|---|
| Resident member | L2 | one process, one hotkey, reads/writes only `sugu.sqlite` | M0 |
| Shared hotkey owner | L2 | `kern-hotkeys` registers `Ctrl+Alt+Space`; conflict is `Unsupported` (5) with the owner named | M0 |
| Palette as suite window | L3 candidate | every member registers palette verbs; Tachyon is the host | H3, and the registry's stated L3 |
| Tewaza verbs | L3 | `b64 this` runs in-process, not via a shell-out | H3 |
| Nozoku preview | L2 | space-bar preview calls Nozoku's library, not its window | H2 |

Tachyon is the app the suite ladder was written for: it reaches L2 in M0 and is the only plausible L3
host, which is why its M0 must not hard-code "open a file" as the only action — `actions.rs` is a
verb table from day one, even though M0 registers exactly three verbs.

## 7. Horizons and kill criteria

**H1 — 2027-02-28 (M0, this spec).** USN + walk indexers, 1M/8 s on the reference machine, fuzzy
ranking, palette with hotkey and tray, open/reveal, status, service install/remove, probe.
*Done when:* the 1M corpus indexes under 8 s on `usn`; the 200-query set is under 20 ms p95; palette
idle is under 30 MB; a deleted file disappears from results within one incremental pass; and a
journal reset triggers an automatic rebuild with an event row.
*Kill:* if `FSCTL_ENUM_USN_DATA` cannot be read without elevation **and** the service install is
refused by policy in the reference environment, M0 ships walk-only, the 8 s claim is withdrawn with a
dated correction in the registry, and the app stays T1 (a 60 s first index is still better than
Everything's install).

**H2 — 2027-07-31.** Opt-in content index (`tachyon_content`, per-folder opt-in, extension allowlist,
16 KB per file, 2 GB cap, no PDFs, no OCR); space-bar preview through Nozoku's library; search-as-you-
type across content and names with a visible "content" badge.
*Cloud placeholders (F28):* the content index and the preview skip every file for which
`attrs::is_cloud_placeholder(attrs)` is true (`FILE_ATTRIBUTE_OFFLINE`, `RECALL_ON_OPEN` or
`RECALL_ON_DATA_ACCESS`), so indexing never triggers a OneDrive or Dropbox download. Their names stay
searchable; the palette marks them with a cloud label.
*Kill:* if content indexing puts idle CPU above 1% or DB growth above 2 GB on the reference corpus,
content stays an explicit `tachyon index --content` run with no background mode — the resident
promise outranks the feature.

**H3 — 2028-01-31.** Palette verbs from Tewaza (hash, base64, slug, JSON format, unit convert) and
from other suite members; "open in Iro/Moji/Kata" actions; a plugin-free verb registry that is a
`verbs.json` in the suite config, not a scripting host.
*Kill:* if verbs need a scripting language to be useful, they are cut to a fixed list of twelve —
Tachyon never embeds an interpreter.

## 8. Test plan

| Area | Test | Catches |
|---|---|---|
| usn | `enum_usn_data_parses_reference_records` | a struct-layout mistake only visible on real volumes |
| usn | `incremental_replay_is_idempotent` | double-applying a rename |
| usn | `journal_id_mismatch_triggers_rebuild_once` | an infinite rebuild loop |
| usn | `delete_removes_descendants` | orphan rows for a deleted directory's children |
| usn | `directory_rename_moves_children` | paths resolving to the old parent forever |
| usn | `next_usn_persisted_after_commit` | a crash skipping records (data loss) |
| walk | `walk_skips_reparse_points_by_default` | following a junction into an infinite tree |
| walk | `walk_follow_links_detects_cycle` | `--follow-links` hanging |
| walk | `excluded_glob_is_never_inserted` | exclusion filtering results instead of ingest |
| db | `migration_0001_is_idempotent` | re-applying a migration |
| db | `palette_open_is_readonly` | the UI writing the ledger |
| db | `second_indexer_exits_6` | two writers corrupting next_usn |
| db | `freelist_over_32mb_triggers_incremental_vacuum` | a DB that never shrinks after a delete storm |
| rank | `exact_beats_prefix_beats_substring` | ranking regressions |
| rank | `ties_resolve_by_recent_then_frn` | unstable result order across runs |
| rank | `substring_query_finds_mid_name_match` | trigram tokenizer silently disabled |
| query | `query_p95_under_20ms_on_1m` (`--ignored`, nightly) | the headline latency claim |
| query | `empty_query_is_0_with_no_rows` | a panic on empty input |
| query | `unicode_names_match_case_insensitively` | ASCII-only folding |
| cli | `missing_yes_on_wipe_is_2` | an accidental index wipe |
| cli | `usn_on_exfat_volume_is_4` | a confusing crash on removable media |
| cli | `open_missing_target_is_3` | a stale row opening an arbitrary path |
| cli | `hotkey_conflict_is_5_and_names_owner` | silent failure to register the global hotkey |
| service | `install_then_remove_leaves_no_service` | a service that cannot be uninstalled |
| service | `service_survives_reboot_and_resumes_cursor` | a re-index every boot |
| probe | `probe_reports_mode_availability_truthfully` | claiming usn on a walk-only install |
| budget | `palette_idle_under_30mb` (`--ignored`) | the resident budget rotting |
| privacy | `wipe_deletes_db_and_reports_rebuild_cost` | a wipe that leaves the index readable |

```sh
cargo test --all-targets                       # Linux: usn/service tests are cfg(windows)-gated
cargo test --target x86_64-pc-windows-gnu --all-targets
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo test --release -- --ignored              # 1M corpus, nightly
node atlas/check-docs.mjs
```

Non-Windows builds compile `crates/core` and the CLI's query/status paths and return `Unsupported`
(5) for indexing — the tests for that path run on Linux CI so the crate stays portable.

## 9. Risks

- **Elevation is the whole risk.** If the service install is blocked, the app degrades to walk mode and
  the 8 s number must be corrected publicly, not quietly.
- **Antivirus interference.** `FSCTL_ENUM_USN_DATA` is fast but not immune; the probe records the
  environment so a slow number has a cause attached.
- **Index as a privacy artefact.** Unencrypted by design in M0; documented, visible in `status`, and
  removable with `wipe`. If the estate ever ships this to other people, encryption moves to H2.
- **Trigram index size.** The 400 MB fallback is specified; the fallback is a worse search, and it is
  recorded in `tachyon_meta`, not hidden.
- **The palette is a UI, and UIs drift.** M0's palette is one input, one list, three verbs. Every
  feature request that adds a panel is an L3 decision, not a patch.

## 10. Open questions (Tachyon only)

Answered by the owner on 2026-11-18.

1. **Default hotkey.** `Ctrl+Alt+Space`. `Alt+Space` opens the window menu on some layouts.
2. **Service account.** One `LocalSystem` service per machine, with the database ACL'd to the
   installing user, stays for now. If shared machines need it later, the per-user form is: a
   scheduled task per user at logon runs `tachyon-idx` with that user's token, writes a
   `sugu.sqlite` under that user's profile, and walks or reads the journal only where the user
   can list. The journal read needs `SeManageVolumePrivilege`, so that form keeps a small
   elevated helper that hands out the raw records, or falls back to walk mode.
3. **Stale reads.** `tachyon query` answers at once from the index and prints `"stale": true`.
   It then asks the indexer to catch up (`crates/core/src/refresh.rs`). The palette shows the
   stale answer, and when the indexer moves, runs the same query again in place, keeping the
   selection.
4. **Walk ids across a serial change.** A rebuild on serial mismatch is accepted
   (`docs/architecture-baseline.md` §2).
