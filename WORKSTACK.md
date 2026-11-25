# WORKSTACK

## Threads

### backlog-f01-f29 (open)
- From→To: claude.impl → claude.tower
- Done: F01-F29 implemented per `docs/architecture-baseline.md`; R01-R09 untouched; no migration, no light colours; deviations are listed in the baseline's "## Deviations"; settings and search syntax in `docs/settings.md`
- Next: review; then a state-machine record and debug pass; a Windows run of the compile-checked parts; owner decisions on D1 and D4
- Files: crates/core (fold, attrs, excludes, config, query_lang, query, rank, access, programs, ui_db, why), crates/idx (volumes, usn_live, initial, stat_pass, supervisor, migrate, service host, walk_subtree), crates/app (actions, shell, scope, text, palette, placement, focus, hotkey, autostart, window/), docs/settings.md, docs/spec-m0.md §7 H2
- Verify: fmt --check; clippy -D warnings on host and x86_64-pc-windows-gnu; cargo test --workspace (all pass on Linux). Compile-checked only (need a Windows run): live USN reader and `DeviceIoControl` calls, volume discovery, `CancelSynchronousIo` shutdown, service host (`service-run`), SCM state query, `FindFirstFileExW` size pass, root FRN lookup, clipboard copy path/file, `ShellExecuteW` runas, Open with handlers (`SHAssocEnumHandlers`), Explorer scope (`IShellWindows`), drag-out (`SHDoDragDrop`), HKCU Run autostart, `WindowsProbe` access filter, eframe window (hidden start, hotkey thread, second-launch event, placement, focus, AccessKit labels), system theme read
- Blockers: none; D1 confirmed and D4 revised by the owner on 2026-11-18 (see the owner-decisions thread); the two `mklink` tests run only on Windows

### state-machines-and-debug (open)
- From→To: claude.review-impl → claude.tower
- Done: `docs/state-machines.md` (7 machines, gaps with dispositions); R1-R7 confirmed and fixed; extra fixes: Continue resume left state `indexing`, supervisor start reconcile of offline/serial, sizes `partial` and leftover rows at initial load, cursor ahead of the journal, service exit code and lost STOP, hotkey conflict notice, service state refresh, history cursor reset
- Next: Windows run of the compile-checked parts (R7 show-from-hotkey-thread, service exit code, size-pass stop, Busy retry under real load); G-V8 and G-V9 are fixed (owner-decisions thread)
- Files: docs/state-machines.md, crates/core (db/mod.rs, query.rs), crates/idx (busy.rs, supervisor.rs, usn_live.rs, initial.rs, stat_pass.rs, service.rs), crates/app (palette.rs, window/)
- Verify: fmt --check; clippy -D warnings on host and x86_64-pc-windows-gnu; cargo test --workspace (all pass on Linux, 5 consecutive runs)
- Blockers: none

### owner-decisions-2026-11-18 (open)
- From→To: claude.tower → claude.tower
- Done: D1 confirmed; D4 revised to five theme families with dark and light faces (uika canon, tachyon from Agnes Tachyon colours, astra and pine from Yozora, midnight from mh-ticker); hotkey default Ctrl+Alt+Space; service stays per machine, per-user form described in spec §10; stale answers return at once, then request a catch-up (`refresh.rs`) and the palette re-queries in place; G-V8 and G-V9 fixed (chunked, stoppable walks with rowid-keyed walk FTS rows); advisory round 5 recorded (N01-N06); N05 done as exit 7 `NoMatch` (not an error); every FTS row keyed by rowid, so journal deletes and renames no longer scan the table, and older databases convert once at indexer start
- Next: a real Windows run (see Verification: journal, LocalSystem service, hotkey, memory budget); Wine run done 2026-11-18 and fixed: service data folder (`--home`), `--volume C` device path, journal-less volume exit 4, accent-insensitive search, egui theme pin, empty-state wording
- Files: crates/app/src/theme.rs, crates/app/src/window/{ui,mod}.rs, crates/app/src/palette.rs, crates/app/src/hotkey.rs, crates/core/src/{config,refresh}.rs, crates/idx/src/{walk,supervisor,migrate}.rs, docs/{settings,spec-m0,architecture-baseline,state-machines,feature-backlog}.md
- Verify: fmt --check; clippy -D warnings on host and x86_64-pc-windows-gnu; cargo test --workspace
- Blockers: none

### palette-motion (open)
- From→To: claude.tower → claude.tower
- Done: entrance edge (70 ms, stays drawn) and selection slide (50 ms) in `motion.rs`, skipped when the OS animation setting is off; DWM open and close transitions turned off; brand design system written to `docs/design-system.md` with `docs/design-system/{tokens.json,components.css}`, mirrored in the claude.ai artifact "Tachyon"; palette text face is embedded Archivo Regular (OFL, `crates/app/assets/fonts/`), checked under Wine
- Next: watch both on real Windows at 60 Hz and above; confirm the DWM attribute removes the OS fade
- Files: crates/app/src/motion.rs, crates/app/src/window/{ui,mod}.rs, Cargo.toml, docs/architecture-baseline.md, docs/design-system.md, docs/design-system/
- Verify: motion unit tests; Wine run shows intermediate selection positions over about three 60 fps frames per key press
- Blockers: none

### indexer-stall (open)
- From→To: claude.tower → claude.tower
- Done: owner report 2026-11-24 (status says the service is stopped while drives say indexing, heavy disk reads, no live updates). Causes found by reading: the bulk load and the supervisor gave up on a write lock held past the 2 s busy timeout, and one such error ended the service; each restart wiped the volume's FTS rows one by one (re-tokenizing every name) and re-read the whole drive; palette refresh requests cut the 300 s restart backoff to 30 s; the size pass read every directory at normal I/O priority. Fixed: busy retry around every load and setup write, supervisor bookkeeping errors logged instead of fatal, fast volume wipe (`db::wipe_volume_rows`), one load at a time, 32 MiB cache during the load, stop checks inside the load, a missing change journal is created, full MFT enumeration, background I/O for the size pass, one early retry per worker per 10 min, one indexer per machine (`Global\TachyonIndexer`), service restart on failure, indexer heartbeat read by the palette and `--status`, status refresh every 2 s while the palette is open
- Root cause found 2026-11-24 by a synthetic load benchmark (`initial::tests::load_speed`, ignored): SQLite planned every child lookup on the primary key (`volume_id` only), so each folder scanned the whole volume. 100k names took 16.8 s, 1M about 30 min. Every `parent_frn` lookup now says `INDEXED BY tachyon_files_parent`: 100k in 1.2 s, 1M in 13.6 s. Phase B FTS batches are 8192 rows sorted by rowid with no delete
- Hard links 2026-11-25: System32 names were missing because they are hard links into the excluded WinSxS and a row holds one name per FRN. Link rows (`crates/idx/src/links.rs`): a listing pass over `\Windows` after each load, a listing of folders where the journal reports a hard-link change, second enumeration records kept; a record under another name no longer moves or deletes the row
- Next: owner reinstalls the service on Windows and reports `tachyon --status` and `tachyon query notepad.exe`; the palette now draws through Direct3D 12 with OpenGL as fallback (`window/mod.rs`); owner reports whether it opens. Runner 2026-11-25 (`93c4e99`): the palette stays up on Direct3D 12 with no fallback, working set 52.8 MB (over the 30 MB budget, software adapter there); run `8f04591`: the window exists and is visible, drawn by Dx12 on the Microsoft Basic Render Driver (software); the CI title lookup failed only because PowerShell passed "" as the class name
- Files: crates/core/src/db/mod.rs, crates/idx/src/{initial,links,usn_live,usn,volumes,supervisor,service,stat_pass,main}.rs, crates/app/src/{palette,lib}.rs, crates/app/src/window/mod.rs, Cargo.toml (eframe wgpu, wgpu dx12)
- Verify: `cargo test --workspace`; new tests for the busy-tolerant load, cancelled load, volume wipe and heartbeat status
- Blockers: no Windows machine here; USN paths are type-checked for the Windows target only

## Verification
- Linux gate: `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; the same with `--target x86_64-pc-windows-gnu`; `cargo test --workspace`
- Windows binaries under Wine: `scripts/wine-check.sh` (needs wine64, mingw, the gnu target). Expected: everything passes except the two junction tests (Wine's `mklink /J` creates nothing)
- Wine smoke run 2026-11-18, release `.exe` files: walk index, query, Unicode and accent-insensitive search, exit 7/0, `why`, `--volume C` reaching the journal call (Wine has none: exit 4), service install/start/stop/remove with `--home` in the registered command line and the service writing the user's `sugu.sqlite`, the palette window (search, highlight, Esc hides, a second launch shows it, uika and tachyon faces in dark and light, settings reload on show)
- Windows runner 2026-11-24 (run 19, `edd3890`): `index --volume C` 1,202,086 names in 63.6 s, volume `idle`, DB 461 MB (over the spec's 400 MB fallback line); queries 80-155 ms cold CLI; live create, rename and delete seen within about 2 s; indexer working set 19.5 MB. `notepad.exe` not found: likely the hard-link limit (System32 binaries are links into the excluded WinSxS, and the MFT enumeration reports one name per file). Palette exits on the runner: no OpenGL 2.0 there (egui_glow)
- Service stop on the runner: 19 s, then 10.5 s with C: in catch-up (`shutdown` event). Cause found by reading: `refresh_sizes` listed the whole parent folder once per changed file, inside the write transaction, with no stop check. Now one listing per folder per batch, before the write, stop checked between folders. Still unstoppable: `walk_subtree` (a folder moved in from an unindexed area), one transaction for the whole subtree; making it stoppable needs the cursor saved after the walks
- Runner stop diagnostics (`44d629f`): both drives were in `apply` during catch-up, D: still on its first batch after 6 s. The recursive subtree queries put `tachyon_files` in the outer loop and searched on volume_id alone, scanning the whole volume's index per level for every deleted file. `CROSS JOIN` now fixes the order: one 512-record batch on a 300k volume went from 5.4 s to 79 ms (`load_speed` prints it)
- Runner `b2aa26a`: both drives reach live within 20 s of service start; service stop 21 ms (both workers in the journal wait, cancelled at once); create/rename/delete within 1 s; indexer working set 11.2 MB. Full C: load varies 39-81 s across runs (1.2M names)
- Still needs real Windows: palette motion timing and the DWM transition switch, the USN journal (initial load, live create/rename/delete, rowid conversion timing on a real index), LocalSystem service paths, junction tests, `Ctrl+Alt+Space` delivery (Wine under Xvfb did not deliver `WM_HOTKEY` from xdotool; a second launch shows the window through the same path), the 30 MB palette budget (Wine's RSS includes Wine itself)
- GitHub Actions `windows` workflow (`.github/workflows/windows.yml`) runs all of the above on windows-latest once Actions billing allows a runner
