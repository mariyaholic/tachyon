# State machines in Tachyon

This file records the state machines the code implements without naming them. Each section lists
the states, where each state is stored, the transitions with the code that performs them, and the
gaps found while reading. File and line references are against commit `c6282dd`; later commits
move the lines. The last column of each gap table says what happened to the gap.

Disposition codes: **fixed** names the commit subject that fixes it, **harmless** says why it is
left, **deferred** names a larger change that this pass does not make.

## 1. Volume lifecycle

### Stored state

| Place | Values | Writer |
|---|---|---|
| `tachyon_volumes.state` | `idle`, `indexing`, `stale`, `error` (CHECK constraint) | idx |
| `tachyon_volumes.mode` | `usn`, `walk` | idx |
| `tachyon_volumes.next_usn`, `journal_id`, `serial`, `indexed_at` | cursor and identity | idx |
| `tachyon_meta` `volume.<id>.phase` | `initial`, `catchup`, `live`, `walk` (absent before first set) | `set_phase`, `usn_live.rs:177` |
| `tachyon_meta` `volume.<id>.offline` | `1` or absent | `mark_offline` / `mark_online`, `volumes.rs:150,162` |
| `tachyon_meta` `volume.<id>.sizes` | `partial`, `complete` or absent | `stat_pass.rs:131,151,210` |

`mark_online` with a changed serial deletes every `volume.<id>.*` key (`volumes.rs:204`), so a
rebuilt volume starts with no phase, offline or sizes key.

### Transitions

| # | From | Event | To | Code |
|---|---|---|---|---|
| V1 | no row | worker starts, volume handle opens | `indexing`, mode `usn` | `usn_live.rs:572` (`upsert_volume`) |
| V2 | any | worker starts, access denied | `indexing`, mode `walk`, event `walk_only`, then walk worker | `usn_live.rs:552-566` |
| V3 | `indexing`, cursor 0 | `Fresh` | phase `initial`, `initial_load` | `usn_live.rs:606`, `initial.rs:79` |
| V4 | `indexing` | initial load commits | `idle`, cursor = captured `next_usn` | `initial.rs:155` |
| V5 | `idle` | `set_phase catchup`, pump starts | phase `catchup` (state unchanged) | `usn_live.rs:634` |
| V6 | any | pump applies a batch | `idle`, cursor advanced | `usn.rs:457` |
| V7 | phase `catchup` | cursor reaches tail captured before catch-up | phase `live` | `usn_live.rs:662-665` |
| V8 | any | stored `journal_id` differs | rows wiped, `idle`, cursor 0, event `journal_reset`, then V3 | `usn.rs:131-176` |
| V9 | any | cursor below `lowest_valid_usn` | rows wiped, `indexing`, cursor 0, event `journal_wrap`, then V3 | `usn_live.rs:133-162` |
| V10 | any | drive removed (mask diff) | `stale`, `offline = 1`, event `offline`; worker stopped first | `supervisor.rs:262-268`, `volumes.rs:150` |
| V11 | `stale` | drive returns, same serial | `idle`, `offline` cleared, event `online`; worker restarts via V1 | `supervisor.rs:269-283`, `volumes.rs:162-189` |
| V12 | `stale` | drive returns, other serial | rows wiped, all `volume.<id>.*` keys deleted, `indexing`, event `rebuild`; worker restarts via V1 | `volumes.rs:190-222` |
| V13 | walk volume | first walk commits | `idle`, phase `walk`, sizes `complete` | `walk.rs:205`, `supervisor.rs:316-333` |
| V14 | walk volume | rescan every 6 h | `indexing` (upsert) then `idle` on commit | `walk.rs:47`, `supervisor.rs:296-338` |
| V15 | sizes absent or `complete` | `fill_sizes` starts | sizes `partial` | `stat_pass.rs:151` |
| V16 | sizes `partial` | pass visits every directory | sizes `complete` | `stat_pass.rs:210` |
| V17 | sizes `partial` | stop signalled | stays `partial`; next start spawns the pass again (`usn_live.rs:620-621`) | `stat_pass.rs:154-157` |

State `error` is in the CHECK constraint, in `derive_status` (`palette.rs:151`) and in one palette
test. No code writes it.

### Gaps

| # | Gap | Disposition |
|---|---|---|
| G-V1 | Resume with `Continue` runs `upsert_volume(.., "indexing")` (V1) and V7 sets only the phase. When no record is pending, no batch runs, so state stays `indexing` and the palette shows "Catching up" on an idle volume until the next file change. | fixed: `fix(idx): leave indexing state when the journal reaches the tail` |
| G-V2 | No transition to `error`. A worker that ends with an error keeps its old phase and state; the palette says Live. | fixed: `fix(idx): restart failed volume workers with backoff` (R2) |
| G-V3 | At start the supervisor does not compare the stored volumes with the present drives. A drive removed while the service was down is never marked offline. A drive removed while running and back before the next start keeps `offline = 1` forever (the mask baseline is taken at start, so no arrival event comes). A drive swapped while the service was down keeps its rows because `upsert_volume` overwrites the serial without a rebuild (walk mode has no journal id to catch it). | fixed: `fix(idx): reconcile offline and serial state at supervisor start` |
| G-V4 | A new or rebuilt USN volume has no `sizes` key (or a leftover `complete`) during the initial load, so `sizes_partial` is false while every size is NULL. | fixed: `fix(idx): reset sizes and leftovers when an initial load starts` |
| G-V5 | A crash during the initial load leaves `next_usn = 0` and partial rows. The restart re-enumerates, but rows of files deleted in between keep their old depth and FTS rows because the final cleanup deletes only `depth = 0` rows. | fixed: same commit as G-V4 (`initial_load` clears leftover rows first) |
| G-V6 | `reconcile_journal_id` sets `idle` and `indexed_at = now` right after wiping the rows. `initial_load` sets `indexing` a few statements later. | harmless: same thread, no query-visible window beyond a crash, and a crash restarts at `Fresh` |
| G-V7 | Phase stays `live` after the worker stops or the drive goes offline. | harmless: `derive_status` skips offline volumes and reports `Stopped` when the service is stopped; worker errors now set `error` |
| G-V8 | `walk_directory` holds one write transaction for the whole traversal (`walk.rs:50-209`), so a walk of a large root blocks every other writer. | fixed: `fix(idx): chunk and stop walks` and follow-up walk hardening (disk reads happen outside the write lock, chunks of 2,000 rows commit in key order, unchanged rebuild chunks skip the write transaction, a 100 ms yield fires once write-lock hold reaches 250 ms or two consecutive chunks commit without a natural 100 ms unlocked gap, rowid-keyed walk FTS rows, sweep at the end). The commit points are the only walk states a crash can leave: the rows before the last commit stay readable, the volume stays `indexing`, and the restarted rebuild walks the root again. The sweep runs in the final transaction, so a crash before it keeps rows of deleted files until the next complete walk. |
| G-V9 | `walk_directory` has no stop check, so `stop_drive` and `shutdown` wait for a running walk to finish. | fixed: same commit. `walk_directory_until` takes a stop check; a stopped walk commits its chunk, marks the volume `stale` and returns `cancelled` |
| G-V10 | The size thread is joined by `thread::scope`; when the pump returns an error, or with `index --volume --once`, the scope waits for the whole size pass. | fixed: `fix(idx): stop the size pass when the pump returns` (R5) |
| G-V11 | Two writer connections (pump, size pass) contend with a 2 s busy timeout; a snapshot upgrade in a deferred transaction fails at once with Busy. | fixed: `fix(idx): let the size pass and the pump share the write lock` (R1) |
| G-V12 | `pump_journal` always read with `BytesToWaitFor = 1`, blocking indefinitely during `catchup` when the tail had no matching records. | fixed: `read_request` uses `BytesToWaitFor = 0` while `!live` and marks live on an empty catch-up read |
| G-V13 | `supervise` started configured `roots` on absent drives, failing them into `error` instead of keeping them `stale`. | fixed: `supervise` filters startup `plan` entries by the drive mask |
| G-V14 | `walk_directory_until` left `tachyon_volumes.state = 'indexing'` when returning `Error::Refused` after exclusions eliminated every entry in the root. | fixed: marks the volume `stale` before returning `Error::Refused` |
| G-V15 | `fill_sizes` tried to acquire the write lock to flush buffered rows during cancellation, returning `Error::Busy` under write contention instead of `Ok(StatReport { cancelled: true, .. })`. | fixed: clears unsaved buffered rows on cancel and returns `Ok` with `cancelled = true`, leaving `sizes = partial` for the next run |
| G-V16 | `pump_journal` polled `stop()` only between 1 MB journal reads and applied every remaining 512-record chunk after shutdown was signalled. | fixed: polls `stop()` before each `LIVE_BATCH` chunk and advances the in-memory cursor and record count per committed chunk |

## 2. USN resume decision and cursor

### Stored state

`tachyon_volumes.journal_id`, `tachyon_volumes.next_usn`. In memory: `JournalInfo` from
`FSCTL_QUERY_USN_JOURNAL` (`journal_id`, `first_usn`, `next_usn`, `lowest_valid_usn`).

`adopt_journal_id` (`usn_live.rs:166`) runs before the decision and fills a NULL `journal_id`
without an event, so a NULL id never produces `IdChanged`.

### Decision (`decide_resume`, `usn_live.rs:119-131`)

Evaluated in this order:

| Condition | Result | Action |
|---|---|---|
| stored id is set and differs from live id | `IdChanged` | `reconcile_journal_id` wipes the volume, event `journal_reset`, continue as `Fresh` (`usn_live.rs:586-589`) |
| stored cursor is 0 | `Fresh` | capture live `next_usn`, initial load, store the capture (`usn_live.rs:604-619`) |
| stored cursor below `lowest_valid_usn` | `Wrapped` | `rebuild_after_wrap`, event `journal_wrap`, continue as `Fresh` (`usn_live.rs:590-593`) |
| otherwise | `Continue` | read from the stored cursor |

### Cursor transitions

| # | Event | Cursor | Code |
|---|---|---|---|
| U1 | initial load commits | captured `next_usn` | `initial.rs:155` |
| U2 | batch applied inside the transaction | the read's `next`, or the last record's USN for a non-final 512-record chunk | `usn_live.rs:243-262`, `usn.rs:454-461` |
| U3 | empty read | in memory only, stored with the next batch | `usn_live.rs:236-239` |
| U4 | journal id changes, wrap, serial rebuild | 0 | `usn.rs:161`, `usn_live.rs:148`, `volumes.rs:198` |

A mid-read crash replays at most one chunk. Replays are safe because every upsert is idempotent.

### Gaps

| # | Gap | Disposition |
|---|---|---|
| G-U1 | A stored cursor above the live `next_usn` is not detected. `FSCTL_READ_USN_JOURNAL` then fails, the worker ends, and the restart loop (G-V2) repeats the same failure. | fixed: `fix(idx): rebuild when the stored cursor is ahead of the journal` |
| G-U2 | `ERROR_JOURNAL_ENTRY_DELETED` during a live read (cursor overtaken while running) ends the worker with an error. | fixed by the restart in G-V2: the restart sees `Wrapped` and rebuilds |
| G-U3 | The mid-chunk cursor is the last record's own USN, so the next read repeats that record. | harmless: idempotent upsert |

## 3. Supervisor worker tasks

### Stored state

In memory only: `Supervisor.tasks: BTreeMap<task_key, Task { entry, stop, handle }>`, the drive
`mask`, and each worker's `StopSignal`. The task key is the folded mount without a trailing slash
(`supervisor.rs:118-120`).

### Transitions

| # | From | Event | To | Code |
|---|---|---|---|---|
| S1 | no task | `start(entry)` and no live task for the mount | running (new thread) | `supervisor.rs:145-166` |
| S2 | running | `start` again for the same mount | unchanged | `supervisor.rs:146-148` |
| S3 | running | worker returns | finished, not yet reaped | thread end |
| S4 | finished | `reap()` each poll | removed, error logged | `supervisor.rs:183-202`, `supervisor.rs:251-255` |
| S5 | running | drive removed: `stop_drive` | stop signal set, `cancel_io` until finished, joined, removed | `supervisor.rs:167-181`, `214-221` |
| S6 | running | `shutdown` | all stop signals set, joined | `supervisor.rs:204-212` |
| S7 | any | drive arrival | `mark_online`, then `start` for each plan entry on that letter | `supervisor.rs:270-288` |
| S8 | walk worker | rescan timer | one more `walk_directory` (every 6 h) | `supervisor.rs:296-338` |
| S9 | any | serial change on arrival | `mark_online` rebuilds, worker restarts with a fresh `Fresh` load | `volumes.rs:190-222` |

### Gaps

| # | Gap | Disposition |
|---|---|---|
| G-S1 | S4 only logs. A worker that ends is not restarted until its drive is removed and returns. | fixed: `fix(idx): restart failed volume workers with backoff` |
| G-S2 | `run` returns early through `?` on a database error (`supervisor.rs:267,276`) without calling `shutdown`; workers keep running while the service reports stopped. | fixed: same commit; `run` shuts down on every path |
| G-S3 | A worker that returns `Ok` without a stop request (a cancelled read with no shutdown) is dropped silently. | fixed: same commit; it restarts like an error |
| G-S4 | A plan entry with no volume row yet (walk root missing) has nowhere to record an error. | handled: the event is recorded with no volume id, and the restart still backs off |
| G-S5 | Drive polling and reaping share one loop, so a long `stop_drive` join delays reaping. | harmless: joins return within the cancel loop's 10 ms steps for USN workers; walk workers are G-V9 |

## 4. Windows service host status

### Stored state

Statics in `service.rs` host module: `STATE: AtomicU32`, `STATUS_HANDLE`, `STOP: OnceLock<Arc<StopSignal>>`,
`CONTEXT`. The persistent flag `tachyon_meta service_installed` is written by `service install/remove`
only (`service.rs:143,150`).

### Transitions (reported through `SetServiceStatus`)

| # | From | Event | To | Code |
|---|---|---|---|---|
| H1 | process start | `StartServiceCtrlDispatcherW` | `START_PENDING` (initial value of `STATE`) | `service.rs:366-390` |
| H2 | `START_PENDING` | `service_main` registered the handler | `START_PENDING` reported, wait hint 10 s | `service.rs:341` |
| H3 | `START_PENDING` | supervisor thread spawned | `RUNNING`, accepts STOP and SHUTDOWN | `service.rs:350-360` |
| H4 | `RUNNING` | STOP or SHUTDOWN control | `STOP_PENDING`, wait hint 15 s, stop signal set | `service.rs:311-317` |
| H5 | any | INTERROGATE | current state repeated | `service.rs:318-327` |
| H6 | `STOP_PENDING` or `RUNNING` | supervisor thread joined | `STOPPED`, exit code 0 | `service.rs:361-362` |
| H7 | `START_PENDING` | `CONTEXT` missing or handler registration fails | `STOPPED` (or return with no report) | `service.rs:337,345-347` |

### Gaps

| # | Gap | Disposition |
|---|---|---|
| G-H1 | `run` returning an error (database open, FTS rewrite) ends the thread, and H6 reports `STOPPED` with exit code 0. The SCM sees a clean stop, so recovery actions never fire and `sc query` shows nothing wrong. | fixed: `fix(idx): report a failed supervisor as a service error` (Windows-only, compile-checked) |
| G-H2 | `STOP` is stored after the handler is registered (`service.rs:344`), so a STOP control arriving in that gap finds `STOP` empty and is lost; the service then never stops. | fixed: same commit; the signal is created before the handler is registered |
| G-H3 | `STOP_PENDING` reports checkpoint 0. | harmless: the SCM accepts a pending state with checkpoint 0 and uses the wait hint |
| G-H4 | `load_resumed_cursor` reads a legacy key `volume_<id>_next_usn` that nothing writes. | harmless: unused outside its own test |

## 5. Palette controller

### Stored state

| Place | Field |
|---|---|
| `palette.rs` `PaletteState` | `input`, `scope`, `results`, `selected`, `stale`, `more`, `total_hint`, `sizes_partial`, `pinned`, `history`, `history_cursor` (private), `status`, `active_tab`, `notice`, `notice_set_at`, `notice_is_error` |
| `PaletteController` | `page`, `conn`, `programs`, `roots`, `service` |
| `window/mod.rs` `PaletteApp` | `visible`, `maximized`, `shown_at`, `has_focused`, `pending_focus`, `pending_place`, `requery`, `hotkey_label`, `hide_requested` |
| `tachyon-ui.sqlite` | history, pins, launch frecency (`ui_db.rs`) |

### Window states

| # | From | Event | To | Code |
|---|---|---|---|---|
| P1 | process start | `--background` | hidden, `visible = false` | `window/mod.rs:67-95` |
| P2 | process start | Launch in the foreground. | Tachyon starts in **Search**, runs `on_show`, and schedules focus and placement. | `window/mod.rs` `run` |
| P3 | hidden | `UiMsg::Show` (hotkey or second launch) | `show` runs `on_show`, selects **Search**, sets the scope, checks the hotkey binding, and sends `Visible(true)`. | `window/mod.rs` `show` |
| P4 | hidden | `UiMsg::HotkeyConflict` | Tachyon shows the palette and sets an error notice. | `window/mod.rs` `handle_message` |
| P5 | shown | User clicks **Hide**, presses `Esc`, opens a result, or completes an action such as copying its path. | Tachyon sets `visible = false` and sends `Visible(false)`. | `window/mod.rs` `hide`, `window/ui.rs` |
| P6 | shown | The window loses focus with `hide_on_blur = true`, `has_focused` set, and the focus request settled. | The palette hides. | `window/mod.rs` `PaletteApp::update` |
| P7 | shown | `UiMsg::Show` | Tachyon returns to **Search** and clears the previous input and results. | `window/mod.rs` `show` |
| P19 | hidden or shown | `UiMsg::Toggle` | The palette opens if hidden and hides if shown. | `window/mod.rs` |
| P20 | hidden or shown | `UiMsg::OpenSettings` | Tachyon opens the palette if needed and displays Settings. | `window/mod.rs` |
| P21 | hidden or shown | `UiMsg::ReindexNow` | Tachyon opens the palette if needed and requests a manual indexing run. | `window/mod.rs`, `indexer.rs` |
| P22 | hidden or shown | `UiMsg::CheckUpdates` | Tachyon opens the palette if needed, displays Settings, and requests an immediate update check. | `window/mod.rs` |
| P23 | hidden or shown | `UiMsg::Quit` from the tray, the navbar's **Quit** button, or `Ctrl+Q` | Tachyon exits. | `window/mod.rs`, `window/ui.rs` |
| P24 | shown | User clicks **Search**, **Disks**, or **Settings**. | Tachyon sets `ActiveTab` to the selected tab. | `window/ui.rs` `set_active_tab` |
| P25 | shown | User presses `Ctrl+,`. | Tachyon opens **Settings** from **Search** or **Disks**, or returns to **Search** from **Settings**. | `window/ui.rs` `draw` |
| P26 | restored or maximized | User clicks **Maximize / Restore**, presses `F11`, or double-clicks the empty part of the navbar. | Tachyon toggles `maximized` and sends `ViewportCommand::Maximized`. | `window/mod.rs` `toggle_maximized`, `window/ui.rs` `draw_navbar` |
| P27 | shown | User selects a window size preset in **Settings**. | Tachyon saves the preset and applies its size or maximized state. | `window/mod.rs` `handle_message`, `palette.rs` `set_window_size` |

The palette clears `has_focused` each time it opens and sets it when the window
first receives focus. The focus request settles once `pending_focus` is clear
and more than 400 ms have passed since the request. With `hide_on_blur = false`
(the default), the palette stays open when the user switches windows and remains
available from the taskbar and with `Alt+Tab`.

### Notices

When Tachyon sets a notice, it records the time and whether the notice reports
an error. Tachyon shows the notice on the active tab. The user can click **×**
to dismiss it or switch tabs and still see it. Tachyon clears non-error notices
after 6 seconds and keeps error notices until the user dismisses them or a new
notice replaces them. See `palette.rs` and `window/ui.rs`.

### Input, selection, paging, history, scope

| # | State | Event | Result | Code |
|---|---|---|---|---|
| P8 | any | typing | `on_input_edited` clears `history_cursor`, `search` runs | `ui.rs` (draw), `palette.rs:354` |
| P9 | `selected = 0` or empty input | Up | `history_prev`: cursor 0, then older entries, input replaced, `Requery` | `palette.rs:326-338` |
| P10 | `history_cursor` set, results empty | Down | `history_next`: newer entry, or cursor cleared and input emptied | `palette.rs:339-352` |
| P11 | results present | Down, PageDown | selection moves; within 5 rows of the end and `more` set: `LoadMore` | `palette.rs:309-320` |
| P12 | results present | Up, PageUp | selection moves up | `palette.rs:301-308` |
| P13 | `more` | `LoadMore` | `page += 1`, query with `offset = results.len()`, rows appended | `palette.rs:443-449,451-493` |
| P14 | input empty, scope chip set | Backspace | `ClearScope`, requery | `palette.rs:297`, `ui.rs` |
| P15 | any | `show` with a scope | chip set from the Explorer folder, or cleared when none | `window/mod.rs:179`, `palette.rs:552` |
| P16 | any | query or verb error | Tachyon sets an error notice. | `window/ui.rs` `draw_search` |
| P17 | shown | settings hotkey differs from `hotkey_label` | rebind slot filled, hotkey thread woken (on next `show`) | `window/mod.rs:180-186` |
| P18 | hidden | `show` | `pending_focus`: `acquire_focus` plus `ViewportCommand::Focus` on the next frame | `window/mod.rs:136-141` |

### Gaps

| # | Gap | Disposition |
|---|---|---|
| G-P1 | The palette starts with `Visible(false)`. The `Show` message is handled inside `update`, and `Visible(true)` is a viewport command sent from `update`. When the backend does not run `update` for a hidden viewport, neither runs and the palette never appears (R7). | fixed: `fix(app): show the palette from the hotkey thread` (Windows-unverified) |
| G-P2 | `HotkeyConflict` sets `notice` and then calls `show`, whose `on_show` first line clears the notice. The conflict notice never displays. | fixed: `fix(app): keep the hotkey conflict notice visible` |
| G-P3 | `on_show` leaves `history_cursor`, `page`, `more` and `total_hint` from the previous session. The first Up after a show continues from the old history position. | fixed: `fix(app): reset paging and history cursor on show` |
| G-P4 | `controller.service` is read once at window start. A palette started before the service reaches `RUNNING` shows "Indexer service is stopped" for its lifetime. | fixed: `fix(app): refresh the service state on each show` (Windows-only, compile-checked) |
| G-P5 | `prune_missing` removes ledger rows after a page is appended, so the next `LoadMore` offset (`results.len()`) is smaller than the rows consumed and can repeat rows. | harmless: only ledger rows (volume 0) whose file vanished; at worst one repeated row |
| G-P6 | A hotkey press while the palette is visible runs `show` and clears the input (P7). | harmless: matches "open fresh each time"; the baseline gives no toggle rule |
| G-P7 | An unparsable `hotkey` in the settings file is ignored at P17 with no notice. | harmless: the old binding stays and `tachyon hotkey set` validates |
| G-P8 | Status (`derive_status`) is computed once per show, and `on_show` with no DB leaves the default `Live` state; `poll_refresh` did not update `status` after catching up. | fixed: `on_show` sets `Stale("nothing is indexed yet")` when no DB exists, and `poll_refresh` refreshes `status` when results update |
| G-P9 | Down with a history entry loaded and results present moves the selection and cannot go back through history. | harmless: baseline table gives Up as the only history key when results exist |
| G-P10 | Non-`--background` start left `shown_at = None`, skipping focus-loss hide and racing `ViewportCommand::Focus`; `WM_REBIND` overwrote `current` on failed register; `HotkeyConflict` cleared visible input/results; `DRAG_STARTED` could stick after a cancelled drag or hide. | fixed: initialize `shown_at` and `motion`, gate focus-loss hide on `!pending_focus`, roll back `current` on failed rebind, skip `show` when already visible on conflict, reset `DRAG_STARTED` after `drag_out` and on `hide` |
| G-P11 | `on_show` ran the Start Menu and `PATH` walk (`programs::load_programs`) on the UI thread, once per show. The parent index bounds each folder lookup, but the walk of every folder still delayed the first frame, and a slow volume made it longer. | fixed: `fix(app): walk the program roots off the UI thread` (one background load at a time, a generation counter drops a list a later show replaced, and the open query runs again when the list arrives) |
| G-P12 | `apply_theme` set the fields the palette paints explicitly but left `warn_fg_color`, `code_bg_color`, `window_shadow` and the text cursor at the egui defaults, so those colours came from outside `theme.rs`. | fixed: same commit as G-P11; every colour field now takes a canon token |
| G-P13 | `poll_programs` ignored `TryRecvError::Disconnected`, leaving `program_job` occupied and spinning repaints; `reload_programs` dropped overlapping reloads and kept cached `programs` when `conn` became `None`; `window/mod.rs` polled `index_poll_pending` and `manual_update_pending` at 50 ms instead of 500 ms. | fixed: clears `program_job` on disconnect, advances `program_generation` and queues one follow-up reload on overlap, clears `programs` when `conn` is `None`, and keeps 50 ms polling exclusively for `programs_pending()` while restoring 500 ms for index and update checks |

## 6. Indexer status shown to the user

`derive_status` (`palette.rs:137-180`) runs on each show. Inputs: `list_volumes`, each volume's
`offline` and `phase` meta, and the `ServiceState`. Per volume:

1. `offline = 1`: counted in `offline`, skipped.
2. `state = error`: first reason kept. `state = stale`: first reason kept.
3. `state = indexing`, or phase `initial` or `catchup`: counted as catching up.

Result precedence, first match wins:

| Order | Condition | State |
|---|---|---|
| 1 | no volumes | `Stale("nothing is indexed yet")` |
| 2 | any usn volume and service `Stopped` | `Stopped` |
| 3 | an error or stale volume | `Stale(reason)` |
| 4 | any usn volume and service `NotInstalled` | `Stale("the indexer service is not installed")` |
| 5 | catching count above 0 | `CatchingUp { volumes }` |
| 6 | no usn volume | `WalkOnly` |
| 7 | otherwise | `Live` |

The first match is the whole answer. `service = Unknown` falls through to the volume states.

| # | Gap | Disposition |
|---|---|---|
| G-I1 | `error` is unreachable until R2 writes it (G-V2). | fixed with G-V2 |
| G-I2 | `Continue` resume keeps `state = indexing` after the live hook (G-V1), so rule 5 reports CatchingUp indefinitely. | fixed with G-V1 |
| G-I3 | With only walk volumes and a stopped service, rule 6 says `WalkOnly`; the rescans have stopped too. | harmless: the line says "no live updates", which is true |
| G-I4 | `QueryResponse.stale` is true only for `state = stale`, not for `error`. | fixed with G-V2 (`state IN ('stale','error')`) |
| G-I5 | A 0-byte `sugu.sqlite` (a crash between create and the first migration) opened as an empty SQLite database, so every read failed with "no such table" deep inside a query, and a damaged file read as "nothing is indexed yet". | fixed: `fix(core): name an empty or unreadable index`. `open_readonly` refuses a 0-byte file and says the indexer rebuilds it; a file that opens but cannot be read is reported as "the index cannot be read" with the SQLite error, not as an empty index |
| G-I6 | `PaletteController::reopen_index` discarded `open_readonly` errors with `.ok()`, so a 0-byte or foreign `sugu.sqlite` fell into the `None` branch and displayed "nothing is indexed yet" instead of the named error from G-I5. | fixed: `reopen_index` stores non-`NotFound` open errors in `open_error`, and `refresh_index_status` reports "the index cannot be read" with that error |

## 7. Query driver selection and result flags

`query_with` (`query.rs:125-268`) parses the plan, then `fetch_candidates` (`query.rs:515-590`)
chooses one driver. Everything else runs in Rust on folded strings.

| Driver | Chosen when | Source | Bounded by |
|---|---|---|---|
| FTS | the longest name term has 3 or more characters | `tachyon_fts MATCH "<term>"` joined to `tachyon_files`, SQL filters applied before the cap | `LIMIT cap`, progress budget |
| Fallback scan | the FTS statement returned no rows | `instr(tachyon_fold(name), term)` over `tachyon_files` | `LIMIT cap`, progress budget |
| Short | the longest term has 1 or 2 characters | `substr(tachyon_fold(name), 1, n) = term` over `tachyon_files`, paths resolved with `resolve_frn_path` | `LIMIT cap`, progress budget |
| Filter | no name term | `kind = 'file'` (or `kind:dir`) ordered by `mtime DESC` through the partial index | `LIMIT cap`, progress budget |

`cap = clamp((offset + limit) * 8, 200, 4000)`. A page request re-runs the plan with a larger
`offset`, so the cap grows with the page.

Flags (`query.rs:174-176,250-256`):

| Flag | Value |
|---|---|
| `capped` | fetched row count reached `cap` |
| `stopped` | the progress handler interrupted a statement (`OperationInterrupted`) |
| `exhausted` | false when the access filter stopped accepting early |
| `more` | more than `offset + limit` accepted, or `capped`, or `stopped`, or not `exhausted` |
| `total_hint` | `None` when `capped`, `stopped` or not `exhausted`; otherwise the accepted count |
| `stale` | any volume with `state = stale` |
| `sizes_partial` | any `volume.<id>.sizes = partial` key |

| # | Gap | Disposition |
|---|---|---|
| G-Q1 | The fallback scan runs whenever the FTS result is empty, so every typo costs a table scan. The trigram tokenizer does not drop characters, so for ASCII terms the scan can only find rows missing from the FTS table. | fixed: `fix(core): scan after an empty FTS match only for non-ASCII terms` (R3) |
| G-Q2 | The budget counts VM steps (150 calls of 10,000 steps), which varies with the machine and the statement. | fixed: `fix(core): bound candidate scans by wall-clock time` (R4) |
| G-Q3 | The FTS driver returns the first `cap` matches in storage order. For a common word the exact or prefix match can lie beyond the cap and never reaches the ranker. | fixed: `fix(core): fetch exact and prefix matches before the FTS cap` (R6) |
| G-Q4 | The progress budget also covers path resolution inside `collect_rows`, so a slow path lookup can end a scan early. | harmless: the stop is reported through `stopped` and `more` |
| G-Q5 | The wall-clock budget makes the cut-off depend on machine load: a query preempted for more than 15 ms during a scan reports `more` with fewer rows. | harmless: the flags say so and the next keystroke or page re-runs the query |
| G-Q6 | Offline volumes (`volume.<id>.offline = 1`) marked `query.stale`, `index_mark`, and `probe` health stale. | fixed: excluded offline volumes from `query_with`, `index_mark`, and `read_ledger_health` |

## 8. Update check

### Stored state

| Place | Fields |
|---|---|
| `tachyon-ui.sqlite` `ui_update_state` | `last_checked_at`, `latest_version`, `release_url`, `dismissed_version`, `backoff_until` |
| `tachyon.toml` | `update_check` (`Off`, `Daily`, or `Weekly`) |

### Check scheduling

| Policy | Interval after a successful check | Wait before retrying a network error |
|---|---|---|
| `Off` | Automatic checks are disabled. | — |
| `Daily` | 24 hours | 1 hour |
| `Weekly` | 7 days | 24 hours |

Tachyon evaluates `should_auto_check` each time the palette opens, including when
it starts visible. For `Daily` and `Weekly`, a check is due when the interval since
the last successful check has elapsed or when that timestamp is missing. Tachyon
also treats a timestamp more than five minutes in the future as due. If the stored
`backoff_until` is in the future and falls within the current policy's retry window,
Tachyon waits until that deadline. On success it saves the check time, release
version, and URL, and clears the retry deadline. On a network error it stores a
retry deadline and keeps the last successful result.

The palette uses `CHECK_IN_FLIGHT` to keep at most one automatic check running in
its process. Each check sends one HTTPS `HEAD` request to GitHub Releases with
3-second WinHTTP timeouts and transfers zero body bytes. Tachyon reads the release
tag from the `Location` header and leaves redirects disabled for the check.

The palette offers the cached version when it is newer than the running version
and any dismissed version. Tachyon uses the cached release URL if it starts with
`https://github.com/mariyaholic/tachyon/releases/tag/`. Otherwise, Tachyon builds
the release URL from the cached version.

### One-click installation

The palette starts in `Idle`. When you click **Update to vX.Y.Z**, the palette
starts an installer worker and enters `Downloading`. The worker reports
`Verifying` after both files arrive and `Installing` when it launches the verified
installer. If the attempt fails, the palette shows `Error` and you can retry.

While `Downloading`, Tachyon fetches `tachyon-<ver>-windows-x64-setup.exe` and
`SHA256SUMS.txt`. It accepts only HTTPS download URLs and redirects on
`github.com`, `objects.githubusercontent.com`, and
`release-assets.githubusercontent.com`. Tachyon caps the installer at 50 MiB and
the checksum file at 64 KiB.

While `Verifying`, Tachyon compares the installer's SHA-256 digest with the entry
for its filename in `SHA256SUMS.txt`. It enters `Error` if the entry is missing or
the checksum differs.

While `Installing`, Tachyon launches setup as a detached process. Setup upgrades
the existing installation silently and relaunches Tachyon. The palette allows
one attempt at a time. If the palette is still running after a three-minute grace
window in `Installing`, it shows an error and offers **Retry**.

## 9. Optional Windows integrations

### `WinSearchFilter` (`crates/app/src/integration/win_hook.rs`)

When `intercept_win_search` is `false` (default), no `WH_KEYBOARD_LL` hook is installed. When `true`, `hotkey_thread` installs `WinSearchHook` on its message loop and attaches or detaches it on `WM_REBIND` when config reloads.

| Event | Condition | Action |
|---|---|---|
| Injected key (`LLKHF_INJECTED`) | any | `PassThrough` |
| `VK_LWIN` / `VK_RWIN` / Ctrl / Alt / Shift | any | update held-key flag, `PassThrough` |
| `VK_S` or `VK_F` key-down | Win held and Ctrl, Alt, Shift all up | mark key swallowed, `SwallowAndTrigger` (posts `WM_WIN_SEARCH` and injects `VK_NONAME` key-up) |
| `VK_S` or `VK_F` key-down | Win up or any other modifier held (`Win+Shift+S`, `Ctrl+Win+F`) | `PassThrough` |
| `VK_S` or `VK_F` key-up | matching key was marked swallowed | clear swallowed flag, `Swallow` |
| `reset()` | called when state must clear | zero all held and swallowed flags |

### Launch handoff (`--in` and `--uri`)

If a second `tachyon.exe` launch carries `--in <DIR>` or `--uri <URI>` (parsed by `tachyon_core::search_uri::parse`), `single_instance` writes `tachyon-launch.json` inside `paths.home` before signaling `Local\TachyonPaletteShow`. The `tachyon-show-event` thread reads and deletes `tachyon-launch.json` on wake and forwards `scope` and `query` in `UiMsg::Show`.

## 10. Windows tray icon

At startup, `TrayIcon` creates a hidden window and calls `Shell_NotifyIconW`
with `NIM_ADD` to register the icon. When Explorer broadcasts `TaskbarCreated`,
Tachyon calls `NIM_ADD` again. On exit, Tachyon calls `NIM_DELETE` to remove the
icon as it destroys the hidden window. See `crates/app/src/tray.rs`.

## 11. IndexManager retries

`IndexManager` starts in `Idle`. When Tachyon has no index, it starts the first
attempt automatically and enters `Indexing`. When the worker finishes, the
manager enters `Succeeded` or records the error and enters `Failed`.

The backoff schedule contains 5 s, 15 s, and 45 s. On the first two failures,
the manager sets a retry deadline and returns to `Indexing` when it expires.
The manager stops after three attempts, before it reaches the 45 s delay. When
no attempt is running, a manual request clears the retry deadline and starts
immediately at attempt 1. See `crates/app/src/indexer.rs`.

## 12. Per-disk indexing policy

The palette discovers fixed drives when it opens. When it manages indexing on
a fresh Windows setup, it starts with the system drive. In **Search**, it
prompts for one undecided drive at a time in drive-letter order. After each
**Yes**, **No**, or **Later**, it moves to the next undecided drive. See
`crates/core/src/disks.rs` for ordering and decisions and
`crates/app/src/palette.rs` for the indexing queue.

| Choice in the prompt | Result |
|---|---|
| **Yes** | Tachyon saves `"yes"` under `[disks]` in `tachyon.toml` and queues the drive for indexing. |
| **No** | Tachyon saves `"no"` under `[disks]` and skips the drive. |
| **Later** | Tachyon skips the drive for this session and can ask again the next time it starts. |
| **Always** | Tachyon saves `auto_index_new_disks = true` and queues the remaining undecided drives, including the current one. It keeps existing choices. |

Use **Disks** to save a new `"yes"`, `"no"`, or `"later"` choice for a drive
or change **Always index new disks**. The system drive defaults to **Yes**.
The palette applies saved choices and session deferrals before automatic
indexing. The optional Windows service discovers volumes through its own
supervisor.
