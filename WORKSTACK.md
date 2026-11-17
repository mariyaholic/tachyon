# WORKSTACK

## Threads

### backlog-f01-f29 (open)
- From→To: claude.impl → claude.tower
- Done: F01-F29 implemented per `docs/architecture-baseline.md`; R01-R09 untouched; no migration, no light colours; deviations are listed in the baseline's "## Deviations"; settings and search syntax in `docs/settings.md`
- Next: review; then a state-machine record and debug pass; a Windows run of the compile-checked parts; owner decisions on D1 and D4
- Files: crates/core (fold, attrs, excludes, config, query_lang, query, rank, access, programs, ui_db, why), crates/idx (volumes, usn_live, initial, stat_pass, supervisor, migrate, service host, walk_subtree), crates/app (actions, shell, scope, text, palette, placement, focus, hotkey, autostart, window/), docs/settings.md, docs/spec-m0.md §7 H2
- Verify: fmt --check; clippy -D warnings on host and x86_64-pc-windows-gnu; cargo test --workspace (all pass on Linux). Compile-checked only (need a Windows run): live USN reader and `DeviceIoControl` calls, volume discovery, `CancelSynchronousIo` shutdown, service host (`service-run`), SCM state query, `FindFirstFileExW` size pass, root FRN lookup, clipboard copy path/file, `ShellExecuteW` runas, Open with handlers (`SHAssocEnumHandlers`), Explorer scope (`IShellWindows`), drag-out (`SHDoDragDrop`), HKCU Run autostart, `WindowsProbe` access filter, eframe window (hidden start, hotkey thread, second-launch event, placement, focus, AccessKit labels), system theme read
- Blockers: D1 (palette-owned tachyon-ui.sqlite) and D4 (dark-only until canon light tokens) still await owner confirmation; the two `mklink` tests run only on Windows

### state-machines-and-debug (open)
- From→To: claude.review-impl → claude.tower
- Done: `docs/state-machines.md` (7 machines, gaps with dispositions); R1-R7 confirmed and fixed; extra fixes: Continue resume left state `indexing`, supervisor start reconcile of offline/serial, sizes `partial` and leftover rows at initial load, cursor ahead of the journal, service exit code and lost STOP, hotkey conflict notice, service state refresh, history cursor reset
- Next: Windows run of the compile-checked parts (R7 show-from-hotkey-thread, service exit code, size-pass stop, Busy retry under real load); decide on the two deferred walk items (G-V8 long walk transaction, G-V9 walk has no stop check)
- Files: docs/state-machines.md, crates/core (db/mod.rs, query.rs), crates/idx (busy.rs, supervisor.rs, usn_live.rs, initial.rs, stat_pass.rs, service.rs), crates/app (palette.rs, window/)
- Verify: fmt --check; clippy -D warnings on host and x86_64-pc-windows-gnu; cargo test --workspace (all pass on Linux, 5 consecutive runs)
- Blockers: none new; D1 and D4 still await the owner

## Verification
- (runbook pending)
