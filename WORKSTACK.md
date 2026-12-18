# WORKSTACK

## Threads

### gui-index-hardening (open)
- From→To: freebuff.impl → reviewer
- Done: palette program walk moved off the UI thread (one background load, generation guard, requery on arrival); every egui `Visuals` colour field now takes a `theme.rs` token; a 0-byte index is refused with a named error and an index that opens but cannot be read shows "the index cannot be read" instead of "nothing is indexed yet"; new `crates/core/tests/db_damage.rs` covers 0-byte, foreign and partially written ledgers; `docs/state-machines.md` gains G-P11, G-P12, G-I5 and the walk commit-crash note
- Next: review; run the Windows binary on real Windows (Wine could not run here, see below); measure the async program list on a 1.6M-name drive
- Files: crates/app/src/palette.rs, crates/app/src/window/{mod,ui}.rs, crates/core/src/db/mod.rs, crates/core/tests/db_damage.rs, docs/state-machines.md
- Verify: fmt --check; clippy host and x86_64-pc-windows-gnu (both 0 warnings); cargo test --workspace; host release stress run (numbers in the PR)
- Blockers: no root in this container, so real mingw-w64 and Wine could not be installed. Wine 9.0 was extracted from the Ubuntu pool and its loader runs, but the loader resolves `wineserver` at its compiled path `/usr/lib/wine`, which cannot be created without root. Windows code is compile-checked (clippy, windows target) and not run.

- From→To: gemini.impl → reviewer
- Done: debloated dependencies and release profile (thin LTO, single codegen unit, symbol stripping, dropped eframe default_fonts, unused clap/rusqlite/windows/windows-sys features, and unused crate deps in idx and app); hillclimbed disk read and query performance (parallel pipelined walk with FindFirstFileExW/dev-ino traversal, key-ordered fresh chunk writes, read-only diff before write lock on rebuilds, paced YieldPacer, prepared statement caching, zero-allocation fold/excludes/rank/program checks, FTS5 prefix anchor, batched stat_pass, and POSIX join_child_path fix); fixed implicit state machine gaps G-V14, G-V15, G-V16, G-P13, and G-I6 with unit tests and updated `docs/state-machines.md` and `LEARNINGS.md`
- Next: wait for Windows CI on PR #17 and merge into main
- Files: Cargo.toml, Cargo.lock, crates/core/src/{db/mod,excludes,fold,paths,programs,query,rank}.rs, crates/idx/{Cargo.toml,src/{initial,lib,main,migrate,stat_pass,supervisor,usn,usn_live,walk}.rs}, crates/app/{Cargo.toml,src/{palette,text,window/{mod,ui}}.rs}, docs/state-machines.md, WORKSTACK.md, LEARNINGS.md
- Verify: cargo fmt --all --check; cargo clippy --workspace --all-targets -- -D warnings; cargo clippy --target x86_64-pc-windows-gnu --workspace --all-targets -- -D warnings; cargo test --workspace; release benchmark on 40,600-entry corpus (fresh walk 9,383 ms -> 2,745 ms, rebuild 11,026 ms -> 282 ms, stripped binaries -18%/-17%)
- Blockers: none

### installer-and-updates (open)
- From→To: gemini.scout → orchestrator
- Done: updated README.md intro, palette window icon notes, install instructions, and updates section; updated docs/settings.md with update_check key and tachyon-ui.sqlite update state caching; added section 8 Update check in docs/state-machines.md with states, transition rules, and concurrency guarantees; added installer-and-updates thread in WORKSTACK.md
- Next: verify builds and tag release
- Files: README.md, docs/settings.md, docs/state-machines.md, WORKSTACK.md
- Verify: documentation edits follow plain-prose rules and reflect codebase implementation accurately
- Blockers: none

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

## Verification
- Linux gate: `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; the same with `--target x86_64-pc-windows-gnu`; `cargo test --workspace`
- Windows binaries under Wine: `scripts/wine-check.sh` (needs wine64, mingw, the gnu target). Expected: everything passes except the two junction tests (Wine's `mklink /J` creates nothing)
- Wine smoke run 2026-11-18, release `.exe` files: walk index, query, Unicode and accent-insensitive search, exit 7/0, `why`, `--volume C` reaching the journal call (Wine has none: exit 4), service install/start/stop/remove with `--home` in the registered command line and the service writing the user's `sugu.sqlite`, the palette window (search, highlight, Esc hides, a second launch shows it, uika and tachyon faces in dark and light, settings reload on show)
- Still needs real Windows: palette motion timing and the DWM transition switch, the USN journal (initial load, live create/rename/delete, rowid conversion timing on a real index), LocalSystem service paths, junction tests, `Ctrl+Alt+Space` delivery (Wine under Xvfb did not deliver `WM_HOTKEY` from xdotool; a second launch shows the window through the same path), the 30 MB palette budget (Wine's RSS includes Wine itself)
- GitHub Actions `windows` workflow (`.github/workflows/windows.yml`) runs all of the above on windows-latest once Actions billing allows a runner

### public-prep (open)
- From→To: gemini.tower → orchestrator
- Done: ran public-readiness audit, added package metadata to `Cargo.toml` and `crates/*/Cargo.toml`, updated `README.md`, `docs/design-system.md`, and `docs/state-machines.md`, fixed `actions.rs` clippy lint and moved `serde_json` to `dev-dependencies` in `tachyon-core`, and applied state-machine fixes (`usn_live.rs` non-blocking catchup read, `window/mod.rs` initial `shown_at`/`!pending_focus` and visible `HotkeyConflict` handling, `tray.rs`/`hotkey_thread.rs` rebind rollback, `query.rs`/`refresh.rs`/`probe.rs` offline volume stale exclusion, `supervisor.rs` startup drive-mask root filter, `ui.rs` `DRAG_STARTED` reset, `palette.rs` `on_show` no-DB status and `poll_refresh` status update) with unit tests
- Next: wire `crates/app/assets/icons/tachyon.ico` / `tachyon.png` if desired before tagging, decide on `docs/spec-m0.md` external atlas links and `crates/idx/src/service.rs:446` test path, run `x86_64-pc-windows-gnu` clippy and Windows hardware verification, and commit
- Files: Cargo.toml, README.md, WORKSTACK.md, docs/design-system.md, docs/state-machines.md, crates/core/Cargo.toml, crates/idx/Cargo.toml, crates/app/Cargo.toml, crates/core/src/{query,refresh,probe}.rs, crates/idx/src/{usn_live,supervisor}.rs, crates/app/src/{actions,palette,tray}.rs, crates/app/src/window/{mod,ui,hotkey_thread}.rs
- Verify: `cargo fmt --all --check` (pass), `cargo clippy --workspace --all-targets -- -D warnings` (pass, 0 warnings), `cargo test --workspace` (pass: 54+24+8+74+54 = 214 passed, 2 ignored nightly benchmarks); `x86_64-pc-windows-gnu` target not installed on this host
- Blockers: none

### installer-and-updates (open)
- From→To: gemini.tower → orchestrator
- Done: added Windows Inno Setup script (`installer/tachyon.iss`), GitHub release workflow (`.github/workflows/release.yml`), zero-dependency Windows icon resource build script (`crates/app/build.rs`), pure update state machine (`crates/core/src/update.rs`), `update_check` setting (`crates/core/src/config.rs`), `ui_update_state` table (`crates/core/src/ui_db.rs`), WinHTTP HEAD update checker (`crates/app/src/update_check.rs`), `tachyon update` CLI command (`crates/app/src/lib.rs`), palette footer and non-blocking show hook (`crates/app/src/{palette.rs,window/mod.rs,window/ui.rs}`), and updated `README.md`, `docs/settings.md`, and `docs/state-machines.md`; applied State-Machine Auditor fixes for installer/updates (`write_bool_key`, safe `NotFound`/BOM TOML validation, `AppMutex`, `runasoriginaluser`, `ilammy/msvc-dev-cmd@v1`, update backoff/dismissal); added opt-in Windows integrations (`context_menu.rs`, `search_uri.rs`, `default_app.rs`, `win_hook.rs`, `--in`/`--uri` handoff, `tachyon integration`, config keys, unchecked installer tasks) and applied State-Machine Auditor fixes: `GetAsyncKeyState` modifier resync + hook install/drop reset + key-repeat suppression in `win_hook.rs` (C1/M3), `%V\\` quoting in `context_menu.rs` and trailing-quote stripping in `build_launch_handoff` (C2), empty-handoff cleanup + atomic temp-rename in `write_launch_handoff` + startup cleanup in `window/mod.rs` + `Local\TachyonPaletteShow` creation inside `single_instance` (M4), `integration disable` running without recreating/requiring `tachyon.toml` (L5), and path-separator boundary enforcement in `query.rs` `outer_filters` (L6) with unit tests
- Next: verify `installer/tachyon.iss`, `.github/workflows/release.yml`, `crates/app/build.rs` icon embedding, WinHTTP `HEAD` update check, Explorer context menu, `search-ms:` Default Apps registration, and `WH_KEYBOARD_LL` `Win+S`/`Win+F` hook on a Windows runner or real Windows machine, then commit and tag when ready
- Files: Cargo.toml, installer/tachyon.iss, .github/workflows/release.yml, crates/app/build.rs, crates/core/src/{lib,config,query,search_uri,ui_db,update}.rs, crates/app/src/{lib,palette,update_check}.rs, crates/app/src/integration/{mod,context_menu,default_app,win_hook}.rs, crates/app/src/window/{mod,ui,hotkey_thread}.rs, README.md, docs/{settings,state-machines}.md, WORKSTACK.md
- Verify: `cargo fmt --all --check` (pass), `cargo clippy --workspace --all-targets --offline -- -D warnings` (pass, 0 warnings), `cargo test --workspace --offline` (pass: 78+24+8+88+54 = 252 passed, 2 ignored nightly benchmarks); `x86_64-pc-windows-gnu` and `iscc` not installed on this host
- Blockers: none

### launch-upgrade-updater (open)
- From→To: gemini.tower → orchestrator
- Done: diagnosed `v1.0.0` terminal-only launch (missing `windows_subsystem = "windows"` plus startup focus-loss auto-hide race); switched `tachyon.exe` to Windows GUI subsystem with CLI-only `AttachConsole(ATTACH_PARENT_PROCESS)`, added `has_focused` focus guard, PID-validated `find_window`, minimized-window restore, and single native `MessageBoxW` for palette startup errors; updated `installer/tachyon.iss` for seamless `v1.0.0 -> v1.0.1` in-place upgrades (`PrepareToInstall` shutdown, removed `AppMutex` blocker, silent relaunch via `skipifnotsilent`, `Check: not WizardSilent` on user preference tasks, `dailyupdate` default); added `daily` update check mode (24 h interval, 1 h error retry), zero-dependency FIPS 180-4 SHA-256 + `SHA256SUMS.txt` verification, WinHTTP one-click verified installer (`Update to vX.Y.Z` palette footer button + `tachyon update --install`), bumped workspace and installer to `1.0.1`, updated `README.md`, `docs/settings.md`, and `docs/state-machines.md`, and ran Flash State-Machine Auditor + `gpt-6.2-astra` Re-Verifier
- Next: review and merge `fix/launch-upgrade-updater` into `main`, tag `v1.0.1` to trigger `.github/workflows/release.yml`, and verify the `v1.0.0 -> v1.0.1` upgrade and one-click updater on Windows 10/11
- Files: Cargo.toml, Cargo.lock, installer/tachyon.iss, crates/core/src/{config,ui_db,update}.rs, crates/app/src/{lib,main,palette,update_check}.rs, crates/app/src/integration/mod.rs, crates/app/src/window/{mod,ui}.rs, README.md, docs/{settings,state-machines}.md, WORKSTACK.md
- Verify: `cargo fmt --all --check` (pass), `cargo clippy --workspace --all-targets --offline -- -D warnings` (pass, 0 warnings), `cargo test --workspace --offline` (pass: 83+2+24+8+98+54 = 269 passed, 2 ignored nightly benchmarks); Windows runtime and `iscc` build run in GitHub Actions release workflow
- Blockers: none

### ux-tray-settings-search (open)
- From→To: gemini.tower → orchestrator
- Done: resolved all six v1.0.1 Windows UX friction points on branch `feat/ux-tray-settings-search` and bumped workspace/installer to `1.1.0`: enabled taskbar icon (`with_taskbar(true)` + `apply_window_icon`), added `hide_on_blur` (default `false`), header `Settings` / `Hide` / `×` (Quit) controls (`Ctrl+,`, `Esc`, `Ctrl+Q`), native Windows system tray icon (`Shell_NotifyIconW`, `TaskbarCreated` recovery, popup menu, clean `WM_CLOSE`/`NIM_DELETE` exit), built-in scrollable Settings panel with live theme/hotkey/autostart/integration/update persistence and failed-rebind rollback, `IndexManager` auto-start and 5 s / 15 s / 45 s backoff retry with manual `--rebuild` and service `CREATE_NO_WINDOW`, and separator/camelCase/acronym/typo/path-aware vague search fallback in `crates/core/src/{rank,query}.rs`; updated `installer/tachyon.iss` (per-user `tachyon-idx.exe` stop, `1.1.0`), `README.md`, `docs/settings.md`, and `docs/state-machines.md`; audited with Flash State-Machine Auditor and re-verified with `gpt-6.2-astra`
- Next: review and merge PR into `main`, then tag `v1.1.0` to trigger `.github/workflows/release.yml`
- Files: Cargo.toml, Cargo.lock, installer/tachyon.iss, crates/core/src/{config,query,rank}.rs, crates/idx/src/service.rs, crates/app/src/{indexer,lib,palette,tray}.rs, crates/app/src/window/{hotkey_thread,mod,ui}.rs, README.md, docs/{settings,state-machines}.md, WORKSTACK.md
- Verify: `cargo fmt --all --check` (pass), `cargo clippy --workspace --all-targets --offline -- -D warnings` (pass, 0 warnings), `cargo test --workspace --offline` (pass: 91+2+24+8+102+54 = 281 passed, 2 ignored nightly benchmarks); Windows MSVC build runs in GitHub Actions CI
- Blockers: none

### navbar-smart-search-disks (open)

- From→To: codex.impl → codex.tower
- Done: Passes 1 and 2 added the navbar, window size presets, Smart Search, per-disk indexing, and dismissible notices for v1.2.0. Pass 3 documented the controls, settings, and state transitions.
- Next: Capture Windows screenshots of the navbar in each window preset, Search with five literal hits and with a **Close matches** divider, sequential drive prompts and the **Disks** tab, and notices before and after dismissal or expiry. Check the window shortcuts, free resizing, and drive choice persistence in the running app.
- Files: `README.md`, `docs/settings.md`, `docs/state-machines.md`, `WORKSTACK.md`.
- Verify: `git diff --check`, `cargo fmt --all --check`, and workspace Clippy passed on Linux. The workspace tests passed 299 tests and reported 2 ignored.
- Blockers: Screenshot review needs a Windows session with multiple fixed drives.
