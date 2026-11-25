# Tachyon baseline architecture for backlog F01–F29

Owner: Maria. Author: claude.tower. Date: 2026-11-17. Status: build baseline for the backlog in
`docs/feature-backlog.md`. `docs/spec-m0.md` still governs anything this file does not change.

## 0. Decisions this baseline takes

These are defaults chosen to unblock work. Each one is reversible, and the owner can overrule it.

- **D1. The palette gets its own ledger** (confirmed by the owner, 2026-11-18). `sugu.sqlite` keeps exactly one writer (`tachyon-idx`).
  Launch counts, query history and pins (F02, F15) live in `tachyon-ui.sqlite` next to it, and the
  palette process is that file's only writer. Losing it costs ranking memory only; the index is
  untouched. `tachyon wipe` removes both files and says so.
- **D2. No new migration in `sugu.sqlite`.** Clipbase holds 0002. Every feature below works on the
  0001 schema. Derived data that 0001 has no column for goes into `tachyon_meta` keys or is
  computed at query time. Any feature that later needs a column waits for a Tachyon migration after
  0002 exists.
- **D3. The window uses egui/eframe**, as the spec names, as a **Windows-only** dependency. Linux
  builds keep the CLI and every pure model; `tachyon` with no arguments returns `Unsupported` (5)
  there.
- **D4. Themes (revised by the owner, 2026-11-18).** `theme.rs` holds five colour families, each
  with a dark and a light face: `uika` (canon Doloris and Sumimi, the default), `tachyon` (colours
  taken from Agnes Tachyon, colours only), `astra` and `pine` (from Yozora), `midnight` (from
  mh-ticker). `theme = system|dark|light` picks the face, `theme_family` the family. Every face
  holds 4.5:1 for text roles on every background, checked by a test.
- **D5. Settings reload when the palette opens**, by comparing the config file's mtime. No file
  watcher runs while the palette is hidden, which keeps idle CPU at zero.

## 1. Process and module map

```text
tachyon-idx  (sole writer of sugu.sqlite; service or foreground)
  idx/src/volumes.rs     F06  enumerate drives, pick mode, detect arrival/removal/serial change
  idx/src/usn_live.rs    F01  Windows: FSCTL_QUERY / ENUM_USN_DATA / READ_USN_JOURNAL loop
  idx/src/usn.rs              existing parser + batch applier (extended: depth, excludes, NFC)
  idx/src/initial.rs     F01  two-phase bulk load for the first enumeration
  idx/src/stat_pass.rs   F07  background size fill (FindFirstFileEx per directory)
  idx/src/walk.rs             existing walker (extended: real attrs, NFC, default excludes)
  idx/src/service.rs          existing install/remove + new service host (service-run)
  idx/src/supervisor.rs  F01  per-volume task state, shutdown, catch-up ordering

tachyon  (CLI + palette; reads sugu.sqlite, writes tachyon-ui.sqlite)
  core/src/fold.rs        F11  NFC + case fold; SQL function tachyon_fold
  core/src/query_lang.rs  F05 F21  operator parser -> QueryPlan
  core/src/query.rs            planner/executor: FTS, short-prefix, filter-only, paging
  core/src/rank.rs        F02 F03 F14  tiers incl. Acronym/Subsequence, boosts, comparator
  core/src/excludes.rs    F10  default exclude list + matcher
  core/src/attrs.rs       F10 F28  FILE_ATTRIBUTE_* helpers, hidden/system/cloud predicates
  core/src/access.rs      F09  AccessFilter trait + TTL cache
  core/src/programs.rs    F03  program roots, program classification
  core/src/why.rs         F20  diagnostic checks
  core/src/ui_db.rs       F02 F15  tachyon-ui.sqlite schema + access
  core/src/config.rs      F17 F24  TOML settings
  app/src/palette.rs      F13 F15 F18 F27  pure palette model + key handling
  app/src/text.rs         F27  match spans, middle ellipsis
  app/src/hotkey.rs       F17  "Ctrl+Alt+Space" parser -> HotkeyBinding
  app/src/actions.rs      F04 F08 F29  verb table: open, reveal, copy path, copy file, run as admin, open with
  app/src/autostart.rs    F12  HKCU Run key
  app/src/window/         D3  Windows only: eframe app, focus, placement, drag-out, explorer scope
```

Pure logic lives in `core` or in non-`cfg` modules of `app`, so it is unit-tested on Linux. Win32
code sits behind `#[cfg(windows)]` and must pass `cargo clippy --target x86_64-pc-windows-gnu`.

## 2. Indexer

### 2.1 Volume discovery (F06)

`volumes::discover()` returns `VolumeInfo { mount, fs_name, serial, drive_type }` from
`GetLogicalDriveStringsW`, `GetDriveTypeW` and `GetVolumeInformationW`. The portable version reads
the configured `roots` only.

Mode choice: NTFS on a fixed drive picks `usn`; anything else picks `walk` when it is a configured
root or `walk_removable = true`, and is skipped otherwise. Configured `roots` always index in `walk`.

The supervisor polls `GetLogicalDrives()` every 10 s (a bitmask compare, no I/O). On removal it
sets the volume's `state = 'stale'` and writes `tachyon_meta` key `volume.<id>.offline = 1`; rows
stay. Queries drop rows of offline volumes unless `--include-offline`. On arrival it clears the key.
If the serial differs from the stored one, it rebuilds that volume and records a `rebuild` event
(answers spec open question 4: a rebuild on serial change).

### 2.2 Live USN reader (F01)

Per `usn` volume, one thread:

1. Open `\\.\X:`; `ERROR_ACCESS_DENIED` marks the volume `walk`-only in the probe. No retry loop.
2. `FSCTL_QUERY_USN_JOURNAL` gives `journal_id`, `first_usn`, `next_usn`, `lowest_valid_usn`.
3. `reconcile_journal_id` (existing). A stored `next_usn` below `lowest_valid_usn` means the
   journal wrapped: rebuild and record `journal_wrap`.
4. `next_usn == 0` (new or rebuilt): capture the journal's `next_usn` **before** enumerating, run
   the initial load (2.3), then store the captured value. Changes made during enumeration replay
   on top, which is safe because upserts are idempotent.
5. Live loop: `FSCTL_READ_USN_JOURNAL` from the stored cursor with `BytesToWaitFor = 1`,
   `Timeout = 0`, 1 MB buffer. The call blocks in the kernel, so an idle volume costs no CPU.
   Batches of up to 512 records go through `apply_usn_batch`; the cursor is stored in the same
   transaction (existing rule).
6. Shutdown: the supervisor calls `CancelSynchronousIo` on each reader thread, then joins it.

`apply_usn_batch` changes:
- `depth` = parent depth + 1 (today it is always 1).
- The name written to `tachyon_fts.name` is `fold::nfc(name)` (F11); `tachyon_files.name` keeps
  the original for display.
- Exclusions (2.5) are applied after the path resolves.
- A directory whose parent is unknown (moved in from an excluded or unindexed area) queues a
  subtree walk of that directory through `walk.rs`, which writes FRN-keyed rows on `usn` volumes.
- Records with `DATA_EXTEND`, `DATA_TRUNCATION` or `DATA_OVERWRITE` queue a size refresh (2.4).

### 2.3 Initial load

Phase A streams `FSCTL_ENUM_USN_DATA` into `tachyon_files` with 512-row transactions, no FTS rows.
Phase B resolves paths top-down by BFS from `root_frn` over the `(volume_id, parent_frn)` index,
skipping excluded subtrees, and inserts FTS rows in 512-row transactions. Phase B never calls
`resolve_frn_path` per row; it carries the parent path down the queue. The volume stays
`indexing` until phase B commits, then becomes `idle`.

### 2.4 Size fill (F07)

USN records carry no size. After the initial load, `stat_pass` walks directories with
`FindFirstFileExW(FindExInfoBasic, FIND_FIRST_EX_LARGE_FETCH)` at below-normal thread priority and
fills `size` for files, one transaction per directory. This call reads directory metadata only, so
it does not hydrate cloud placeholders (F28). Progress is stored in `tachyon_meta` key
`volume.<id>.sizes = partial|complete`. Size filters skip `NULL` sizes, and the query response
reports `sizes_partial: true` while any volume is partial.

### 2.5 Exclusions (F10)

`excludes::DEFAULT` holds `$Recycle.Bin`, `System Volume Information`, `\Windows\WinSxS`,
`\Windows\Installer`, `node_modules`, `.git`, `\AppData\Local\Temp`. `default_excludes = true` turns
it on (default); user `excludes` are added. A match at ingest drops the entry and its whole subtree
from both tables. This keeps the spec rule that an excluded folder is absent, not hidden.

Hidden and system files are indexed, with real attributes. Walk mode reads
`MetadataExt::file_attributes()` on Windows; on other systems `attrs` stays 0. The query layer hides
`FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM` rows unless `show_hidden = true` or the query has
`hidden:yes`.

### 2.6 Normalization migration of existing rows (F11)

`tachyon_meta` key `fts_name_form`. When it is not `nfc1`, the indexer rewrites `tachyon_fts.name`
for every row in 512-row transactions at start, then sets the key. No schema change.

### 2.7 Service host

`tachyon-idx service-run` is the service entry point (`StartServiceCtrlDispatcherW`). Stop and
shutdown controls trigger the supervisor's shutdown. `service install` registers this binary with
`service-run` and `start= auto`.

## 3. Query engine

### 3.1 Operators (F05, F21)

`query_lang::parse(&str) -> QueryPlan`:

| Syntax | Meaning |
|---|---|
| `word` | name contains word (all words must match) |
| `"two words"` | name contains the exact phrase |
| `-word` | name must not contain word |
| `ext:pdf;docx` | extension in list |
| `kind:file` / `kind:dir` | kind |
| token containing `\` or `/` | path contains fragment (folded) |
| `size:>100mb`, `size:<1kb`, `size:10mb..1gb` | size range, units b/kb/mb/gb, base 1024 |
| `dm:today`, `dm:yesterday`, `dm:week`, `dm:month`, `dm:2026`, `dm:2026-10`, `dm:2026-10-03`, `dm:>2026-10-01` | mtime range in local time |
| `hidden:yes` | include hidden/system |

Unknown `key:value` tokens are plain words. Parsing never fails; a malformed value becomes a word.

### 3.2 Plans

The executor picks one driver, then applies every other predicate in Rust on folded strings:

- **FTS driver**: the longest name word or phrase with 3 or more characters → `tachyon_fts MATCH`
  with a candidate cap.
- **Short driver (F25)**: the longest name word has 1–2 characters →
  `SELECT … FROM tachyon_files WHERE substr(tachyon_fold(name), 1, n) = ?q LIMIT cap` (a prefix
  match; no index serves it), plus a SQLite progress handler that stops the statement after a fixed
  VM-step budget. Short queries match prefixes only, because a 1–2 character substring matches too
  much of the index to be useful. A stopped scan returns what it found with `more = true`. Programs
  (3.4) and ui-ledger entries (F02/F15) are merged in, so short queries surface launchers first.
- **Filter driver**: no name words (for example `ext:pdf dm:today`) → `tachyon_files` ordered by
  `mtime DESC` through the existing partial index, with the cap and the same step budget.

`tachyon_fold(text)` is an application-defined SQL function registered on every connection (no
schema change). It returns `fold::key(text)`: NFC, then Unicode lowercase.

### 3.3 Response and paging (F18)

```rust
pub struct QueryResponse {
    pub stale: bool,
    pub results: Vec<QueryResultRow>,
    pub offset: usize,
    pub more: bool,          // candidates beyond this page, or scan stopped early
    pub total_hint: Option<usize>, // exact when known, else None and the UI shows "N+"
    pub sizes_partial: bool,
}
```

`QueryFilter` gains `offset`. Paging re-runs the plan with `cap = (offset + limit) * 8`, clamped.
CLI: `--offset N`, `-0` (F19: NUL-terminated paths, no other output).

### 3.4 Ranking (F02, F03, F14)

`MatchTier` gains `Acronym` (query letters match word starts in order: split on non-alphanumerics
and lower→upper case changes) and `Subsequence` (letters in order anywhere).

Comparator, first difference wins:
1. pinned for this query key (F15)
2. tier bucket: {Exact, Prefix} < {WordStart, Acronym} < Substring < Subsequence
3. program boost when the query is 4 characters or fewer (F03)
4. frecency, descending (F02): `count * 0.5^(age_days / 14)` from the ui ledger, keyed by folded path
5. existing tie-breaks: shorter path, newer mtime, dir first, `(volume_id, frn)`

Acronym and Subsequence are only computed against the program list, ui-ledger entries and
candidates already fetched. Trigrams cannot find them across the full index, and the docs say so.

### 3.5 Programs (F03)

`programs::roots(env)`: `%ProgramData%\Microsoft\Windows\Start Menu\Programs`,
`%APPDATA%\Microsoft\Windows\Start Menu\Programs`, and each `PATH` directory. A hit is a program
when its extension is `lnk`, `exe`, `appref-ms`, `bat` or `cmd` and its path is under a program
root. The palette loads the program list once per show from the index (a root-filtered query), so
nothing resident grows.

### 3.6 Permission filter (F09)

```rust
pub trait AccessFilter { fn can_list(&mut self, dir: &Path) -> bool; }
```

Applied to every candidate's parent directory before paging, with a 4,096-entry cache and a 60 s
TTL. The Windows version opens the directory with `FILE_LIST_DIRECTORY` and
`FILE_FLAG_BACKUP_SEMANTICS` as the palette user (never elevated). The portable version uses
`std::fs::read_dir(dir).is_ok()`. The CLI and the palette both apply it; `--json` reports
`filtered_by_access: n`.

## 4. Palette

### 4.1 Model (pure, `palette.rs`)

`PaletteState` holds: input text, root scope chip (F22), results, selection, page state, history
cursor (F15), status (F13), last notice (F17). `handle_key(Key, Mods) -> Command` is pure:

| Key | Command |
|---|---|
| Enter | Open |
| Ctrl+Enter | Reveal (F04) |
| Shift+Enter | RunAsAdmin (F08) |
| Ctrl+O | OpenWith (F08) |
| Ctrl+C | CopyPath (F04) |
| Ctrl+Shift+C | CopyFile (F29) |
| Ctrl+P | TogglePin (F15) |
| Up on the first row, or with an empty input | HistoryPrev (F15) |
| Down / Up | move selection; near the end of the page → LoadMore (F18) |
| Backspace on an empty input with a scope chip | ClearScope (F22) |
| Esc | Hide |

### 4.2 Status line (F13)

`IndexerStatus` is derived on each show from `tachyon_volumes`, the `offline` meta keys and the
service state (SCM query on Windows):
`Live`, `CatchingUp { volumes }`, `WalkOnly`, `Stale { reason }`, `Stopped`, plus an offline volume
count. The palette shows one short line; empty results with a non-`Live` state say the index may
be behind.

### 4.3 Text (F27)

`text::match_spans(name, plan) -> Vec<Range<usize>>` returns byte ranges in the display name for
every matched word, phrase, acronym letter or subsequence letter, computed on folded text and
mapped back to original char boundaries. `text::ellipsize_middle(path, max_chars)` keeps the drive
or share root and the last two components, replacing the middle with `…`.

### 4.4 Window (Windows only, D3)

- Created hidden at startup; shown on the hotkey (F17) or a second `tachyon` launch.
- **Placement (F12)**: monitor under the cursor (`MonitorFromPoint`), centred horizontally at a
  quarter of the work-area height; size in logical pixels so per-monitor DPI scales it.
- **Focus (F26)**: on `WM_HOTKEY` the process may take the foreground. Show, then
  `SetForegroundWindow`; if `GetForegroundWindow` is still another window, attach input to that
  window's thread (`AttachThreadInput`), retry, detach. Focus goes to the input box on every show.
- **Explorer scope (F22)**: before showing, if the foreground window's class is `CabinetWClass`,
  read its folder through `IShellWindows` and set the scope chip.
- **Drag out (F16)**: dragging a row past the system drag threshold calls `SHDoDragDrop` with the
  item's data object (`SHCreateItemFromParsingName` → `BindToHandler(BHID_DataObject)`).
- **Accessibility (F23)**: eframe's AccessKit feature; the input is labelled "Search", each row's
  label is "name, folder", and the result count is announced after each query.
- **Theme (F12, D4)**: `theme = system|dark|light` and `theme_family`; `system` is read from
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`.

### 4.5 Hotkey and settings (F17, F24)

`hotkey::parse("Ctrl+Alt+Space") -> HotkeyBinding` handles modifiers Ctrl, Alt, Shift, Win and keys
A–Z, 0–9, F1–F24, Space. A conflict produces a tray notice naming the owner and the command
`tachyon hotkey set <combo>`, which writes the config. Settings move to a real TOML parser
(`toml` + serde). Keys: `hotkey`, `excludes`, `default_excludes`, `show_hidden`, `roots`,
`walk_removable`, `follow_links`, `busy_timeout_ms`, `max_results`, `theme`, `autostart`.
`docs/settings.md` documents each key. Unknown keys are reported once on stderr, not fatal.

### 4.6 Startup (F12)

`tachyon autostart enable|disable|status` writes or removes `HKCU\…\Run\Tachyon` =
`"<exe>" --background`. `--background` starts the palette hidden.

## 5. Actions (F04, F08, F29)

The verb table grows to: `Open`, `Reveal`, `CopyPath`, `CopyFile`, `RunAsAdmin`, `OpenWith`.

- `CopyPath`: `CF_UNICODETEXT`.
- `CopyFile`: `CF_HDROP` from a `DROPFILES` buffer built by a pure function (testable bytes).
- `RunAsAdmin`: `ShellExecuteW` verb `runas`.
- `OpenWith`: `SHAssocEnumHandlers` lists handlers for the extension; invoking one calls
  `IAssocHandler::Invoke`. `SHOpenWithDialog` is the fallback.

Every launch through the palette records `(folded path, now)` in the ui ledger (F02).

## 6. UI ledger: `tachyon-ui.sqlite` (D1)

```sql
-- user_version = 1, written only by the palette process
CREATE TABLE launches (path_key TEXT PRIMARY KEY, path TEXT NOT NULL,
                       count INTEGER NOT NULL, last_at INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE history  (id INTEGER PRIMARY KEY, query TEXT NOT NULL, at INTEGER NOT NULL);
CREATE TABLE pins     (query_key TEXT NOT NULL, path_key TEXT NOT NULL, path TEXT NOT NULL,
                       at INTEGER NOT NULL, PRIMARY KEY (query_key, path_key)) WITHOUT ROWID;
```

History keeps the last 200 distinct queries. `query_key` is the folded, trimmed query. Rows whose
path no longer exists are pruned when they would be shown.

## 7. Diagnostics: `tachyon why <path>` (F20)

Runs every check and prints each with pass/fail, then the first failing reason:
inside an indexed root or volume; matched by an exclude (names the pattern and whether it is a
default); hidden or system with `show_hidden` off; cloud placeholder; present in the index; volume
state (`indexing`, `stale`, offline); readable by this user. `--json` gives the same as an object.
Exit 0 when the path is findable, 3 when it is not.

## 8. Cloud placeholders (F28)

`attrs::is_cloud_placeholder(attrs)` is true for `FILE_ATTRIBUTE_OFFLINE`,
`FILE_ATTRIBUTE_RECALL_ON_OPEN` or `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`. M0 uses it in `why` and
shows a small cloud marker on rows. The H2 content index and preview must skip these files; that
rule is written into `docs/spec-m0.md` §7 H2.

## 9. Verification

Every item lands with tests for its pure parts on Linux. The gate for each commit:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings
cargo test --workspace
```

Windows-only behaviour (live journal, focus, drag, clipboard, COM) cannot run here. Those parts are
compile-checked only and listed in `WORKSTACK.md` as needing a Windows run.

## Deviations

Recorded by claude.impl on 2026-11-17. Each item is the closest sound option where the baseline was
silent, ambiguous or could not be followed as written.

- **Default excludes on walk roots.** Entries starting with `\` match a run of whole path components
  anywhere below the walk root or volume root, not the absolute path. Absolute matching would exclude
  every test tree under `%TEMP%` (`\AppData\Local\Temp`).
- **Initial load, phase B.** It walks the tree with a stack instead of a queue, so peak memory stays
  proportional to tree depth. Phase A writes `depth = 0` as an "unvisited" marker, and a final delete
  removes rows phase B never reached (excluded subtrees and orphans), which keeps excluded entries
  absent from both tables.
- **`apply_usn_batch`.** The 7-argument signature stays and now returns a `BatchOutcome`;
  `apply_usn_batch_with` adds exclusions. A record whose parent is not indexed is dropped (its
  parent is excluded or was never indexed). A directory arriving by rename with no existing row
  queues the subtree walk; a freshly created directory does not.
- **Filter driver.** Queries with no name word list `kind = 'file'` rows through the partial `mtime`
  index; directories appear only with `kind:dir`.
- **Short and filter drivers resolve paths** with `resolve_frn_path` because `tachyon_fts.path` is
  unindexed and cannot be joined from `tachyon_files` without a scan. The scan budget is 15 ms of
  wall-clock time per query, checked every 1,000 VM steps (`QueryContext::scan_budget`).
- **Extras (programs, ledger entries)** take part only in name-only queries (no `ext:`, `size:`,
  `dm:`, `kind:` or path operators), because they carry no size or date.
- **Pins and `tachyon-ui.sqlite`.** Pinned and recently launched paths are offered to the query as
  extra candidates. Rows are pruned when shown and the file is gone.
- **Walk volumes** are rescanned (full rebuild of that volume) every 6 hours by the supervisor. The
  baseline gave walk mode no refresh rule.
- **Hotkey conflict notice.** No tray icon exists in this codebase. The notice appears in the palette
  and on stderr. Windows does not report which application holds a hotkey, so the notice says
  "another application". `tachyon hotkey set <combo>` rewrites `tachyon.toml`, and the palette
  rebinds the next time it opens.
- **Service registration.** `service install` now registers `tachyon-idx.exe service-run`
  (the old code registered the CLI executable) and passes `binPath=` as a separate `sc` argument.
- **`tachyon reveal`.** A non-zero exit from `explorer.exe /select` is no longer an error, because
  Explorer returns 1 on success.
- **Trigram tokenizer.** SQLite's `trigram` tokenizer already folds combining marks, so NFD names were
  searchable before F11. The NFC rewrite and `fts_name_form` still apply, and make the stored form
  consistent with `tachyon_fold`.
- **Sorting (F07)** is a CLI and query-layer feature (`--sort rank|size|date|name`). The palette shows
  size and date columns but has no sort key binding.
- **`tachyon-idx run`** in a console has no Ctrl+C handler; the process ends and each batch is an
  atomic transaction. The service path shuts down through the supervisor.
- **egui/eframe** 0.31 compiled for `x86_64-pc-windows-gnu`, so no newer version was needed.
- **FTS rowids (2026-11-18).** Every `tachyon_fts` row carries a computed rowid
  (`tachyon_core::db::fts_rowid`): `(volume_id << 48) | (frn & 0xFFFF_FFFF_FFFF)` on USN volumes,
  `-frn` on walk volumes. Per-row deletes and path lookups use the rowid, because `volume_id` and
  `frn` are `UNINDEXED` FTS columns and filtering on them reads the whole table. `tachyon-idx`
  converts older databases once at start (`migrate::ensure_fts_keyed`, meta
  `fts_rowid_form = key1`). No schema change (D2).
- **Search form vs identity form (2026-11-18).** `fold::key` (NFC, lowercase) stays the identity
  key for paths, pins, launch counts and the size pass. `fold::search_key` also drops accents and
  is used only for matching: query terms, `tachyon_fts.name` (`fold::fts_name`), the
  `tachyon_match` SQL function, ranking and highlighting. `migrate::ensure_fts_names` rewrites
  older FTS names once (`fts_name_form = search2`). Display names still come from
  `tachyon_files.name`, exactly as on disk.
- **Service data folder (2026-11-18).** A service inherits neither `UIKA_HOME` nor the installing
  user's `LOCALAPPDATA`, so `tachyon service install` registers
  `tachyon-idx.exe service-run --home "<installing user's data folder>"`. Before this the service
  wrote a separate `sugu.sqlite` that the palette never read (seen under Wine).
- **`--volume` spelling (2026-11-18).** `C`, `c`, `C:` and `C:\` all normalize to `C:\`
  (`volumes::normalize_mount`). A bare letter used to open the device `\\.\C`, which does not
  exist. A volume without a change journal (FAT, exFAT, network) is exit 4 with a hint to use
  `--walk`, not exit 1.
- **egui theme pin (2026-11-18).** egui follows the OS theme between its own dark and light
  styles. `install_style` pins egui to the resolved face and styles that face, so a light OS no
  longer swaps in egui's unstyled light style.
- **Palette motion (2026-11-18).** The palette had no motion. It now has two short ones
  (`crates/app/src/motion.rs`): on show, a 2px accent edge draws across the top in 70 ms and stays,
  and the selection bar grows with it; the selection slides between rows in 50 ms, while new result
  lists and jumps of more than three rows snap. Hiding stays instant. Input is never delayed. Both
  are skipped when Windows' "Animate controls and elements inside windows" is off. The window also
  sets `DWMWA_TRANSITIONS_FORCEDISABLED`, so Windows adds no open or close effect of its own.
- **Embedded palette face (2026-11-19).** The palette drew with installed Segoe UI. It now embeds
  Archivo Regular (`crates/app/assets/fonts/Archivo-Regular.ttf`, 110 KB, SIL OFL 1.1 with
  `OFL.txt` beside it) at the head of the proportional family. Segoe UI and Meiryo stay behind it
  for glyphs Archivo lacks, Japanese included.

- **Indexer resilience (2026-11-24).** The status line read the service state alone, so a console
  indexer showed as stopped and a dead one left drives at `indexing`. The supervisor now writes
  `indexer.heartbeat` in `tachyon_meta` every 30 s (0 on a clean stop), and a heartbeat under 90 s
  old counts as a running indexer whatever the service says. One indexer runs per machine (named
  mutex `Global\TachyonIndexer`). `service install` also sets restart-on-failure. A drive without
  a change journal gets one (32 MB, the Windows default) instead of failing on every restart. The
  initial load runs one drive at a time with a 32 MiB page cache that drops back to 2 MiB when it
  ends, and every write in it waits out a busy lock. A volume wipe drops and recreates
  `tachyon_fts` when no other volume has rows, and otherwise deletes the volume's keyed rowid range.
  The size pass runs in Windows background mode (low I/O priority). The enumeration is no longer
  bounded by the captured USN.
- **Parent lookups pin their index (2026-11-24).** Without table statistics SQLite chose the
  `tachyon_files` primary key for `volume_id = ? AND parent_frn = ?`, which matches on
  `volume_id` alone, so every child lookup scanned the whole volume. Every query that filters on
  `parent_frn` now names `INDEXED BY tachyon_files_parent`. The phase B load also writes FTS rows
  in 8192-row batches sorted by rowid with no delete before each insert, so FTS5 keeps terms in
  memory instead of writing a segment per row.
- **Hard-link names (2026-11-25, part of N03).** Most of `\Windows` outside WinSxS is hard links
  into `\Windows\WinSxS`. A USN record names one link, and the row is keyed by FRN, so a file
  whose recorded name sat in the excluded WinSxS was dropped and `System32\notepad.exe` could not
  be found. `crates/idx/src/links.rs` adds link rows: a synthetic FRN (bit 47 set, an FNV-1a hash
  of the parent FRN and folded name below it) in `tachyon_files` and a keyed FTS row, with no schema
  change. They come from a second enumeration record for the same FRN, a listing pass over
  `\Windows` after each load (`volume.<id>.links` in `tachyon_meta`), and a listing of each folder
  where the journal reports `USN_REASON_HARD_LINK_CHANGE` (now in the read mask). A listing makes
  the folder's file rows match the disk. A record under a name other than the row's no longer moves
  or deletes the row. Hard links elsewhere on the volume are found only when the enumeration or
  the journal reports them; full N03 stays M1.
- **Palette renderer (2026-11-25).** The palette drew through OpenGL (`egui_glow`) and exited on
  machines without an OpenGL 2.0 driver (the Windows runner, remote sessions, virtual machines).
  It now draws through Direct3D 12 (`wgpu`, DX12 backend only, low-power adapter); without a GPU
  driver Windows supplies a software adapter. When Direct3D 12 cannot start, the window falls back
  to OpenGL and prints the reason on stderr.
