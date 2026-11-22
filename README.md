![Tachyon](crates/app/assets/banners/tachyon-promo.png)

# Tachyon

_made by [maria](https://github.com/mariyaholic)_

I made Tachyon to index file names on your drives and find them as you type.
It is a small thing and I'm fond of it. The index keeps itself current from
the NTFS change journal, and substring search runs on SQLite FTS5 trigrams.
It indexes names only and sends no network traffic unless you run `tachyon update` or turn on weekly update checks.

## Layout

| Crate | Binary | Job |
|---|---|---|
| `crates/core` | none | query parser, ranking, config, `why`, SQLite store, no Windows-only code |
| `crates/idx` | `tachyon-idx` | live USN journal reader, directory-walk indexer, Windows service host |
| `crates/app` | `tachyon` | CLI verbs, global hotkey, eframe/egui palette window, theme palettes |

## Palette window

Running `tachyon.exe` with no arguments opens the palette window right away and
re-opens it on `Ctrl+Alt+Space` (or on a second launch of `tachyon.exe`). Pass
`--background` to start hidden (used by `tachyon autostart enable`), `--in <DIR>`
to open scoped to a folder, or `--uri <URI>` to open from a `search-ms:` or
`tachyon:` URI.

Three optional Windows integrations are off by default and can be enabled via
`tachyon integration <target> enable` (`disable` / `status`):

- `context-menu`: adds "Search with Tachyon" to the Explorer folder, background,
  and drive right-click menus (`HKCU\Software\Classes\...`), also offered as an
  unchecked task in the installer.
- `default-app`: registers Tachyon under per-user Windows Default Apps for
  `search-ms:` and `tachyon:` URIs, also offered as an unchecked task in the
  installer.
- `win-search`: installs a low-level keyboard hook on the hotkey thread to
  intercept `Win+S` and `Win+F` (leaving `Win+Shift+S` and other modified combos
  untouched).

The palette uses `eframe`/`egui` on Windows and paints from
[`crates/app/src/theme.rs`](crates/app/src/theme.rs) in five families (`uika`,
`tachyon`, `astra`, `pine`, `midnight`), each with a dark and light face
controlled by `theme` (`system`, `dark`, or `light`) in `tachyon.toml`.
The palette text face embeds Archivo Regular (`crates/app/assets/fonts/`,
SIL Open Font License 1.1) with Segoe UI and Meiryo fallbacks.

`crates/app/build.rs` embeds `tachyon.ico` into the Windows executable when
`rc.exe` or `windres` is present. Notice what is not wired yet: `tachyon.exe` does
not show a system tray icon. Off Windows, `tachyon` without a subcommand exits
with code `5` (unsupported), while the CLI subcommands work on Linux too.

## Install

Non-programmers can download either the Windows installer
(`tachyon-<version>-windows-x64-setup.exe`, supports per-user install without
admin or per-machine install with admin for the NTFS change-journal service) or
the portable archive (`tachyon-<version>-windows-x64.zip`) from GitHub Releases,
plus `SHA256SUMS.txt` verification, with no Cargo toolchain required.

## Quickstart

```powershell
cargo build --release
.\target\release\tachyon.exe index --volume C
.\target\release\tachyon.exe query notepad
.\target\release\tachyon.exe status
.\target\release\tachyon.exe probe --json
```

For continuous updates on NTFS volumes, install and start the per-machine
indexer service once from an elevated prompt, or run `tachyon-idx.exe run` in
a console:

```powershell
.\target\release\tachyon.exe service install
.\target\release\tachyon.exe service start
```

Non-NTFS drives, network shares, and explicit folders use walk mode (`index --walk <DIR>` or `roots` in `tachyon.toml`).

## Search and ranking

Queries fold case, accents, and Unicode normalization (`NFC`):

- `word` and `"exact phrase"` match file names; `-word` and `-"phrase"` exclude them.
- `ext:pdf;docx` filters by extension; `kind:file` and `kind:dir` filter by type.
- Tokens with `\` or `/` (such as `src\main` or `src/main`) match against the full path.
- `size:>100mb`, `size:<1kb`, `size:10mb..1gb`, `size:512` filter by size (base 1024).
- `dm:today`, `dm:yesterday`, `dm:week`, `dm:month`, `dm:2026`, `dm:2026-10`, `dm:>2026-10-01`, `dm:<2026-10-01` filter by modified date (local time).
- `hidden:yes` includes hidden and system entries.

Results rank deterministically by per-query pins (stored with launch counts and
the last 200 queries in `tachyon-ui.sqlite`), match tier (`Exact`, `Prefix`,
`WordStart`, `Acronym`, `Substring`, `Subsequence`), program boost on short
queries, frecency, shorter path, and newer modified time. Run `tachyon why <path>`
to see why a path is or is not findable.

## Updates

Update checks are off by default (`update_check = "off"`). When set to
`"weekly"` (or checked manually with `tachyon update`), Tachyon sends a single
HTTPS `HEAD` request to `https://github.com/mariyaholic/tachyon/releases/latest`
with redirects disabled and reads the `Location` header. The response body is
zero bytes, no background polling loop or timer thread runs while idle, failed
checks back off for 24 hours, and `tachyon update --dismiss` hides a version
notice.

## Exit codes

| Code | Name | Meaning |
|---|---|---|
| `0` | `Ok` | Command succeeded (`tachyon query ""` and `tachyon why` on a findable path) |
| `1` | `Io` | Filesystem or SQLite error |
| `2` | `Cli` | Invalid arguments or bad config value |
| `3` | `NotFound` | Missing target (`open`/`reveal`/etc.) or `why` path not findable |
| `4` | `Refused` | Permission or volume mode refused (for example USN on exFAT) |
| `5` | `Unsupported` | Feature unavailable on this OS or hotkey conflict |
| `6` | `Busy` | Database lock timeout or second indexer running |
| `7` | `NoMatch` | `tachyon query` ran cleanly and found no matching files |

## Build and test

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

On Linux, `scripts/wine-check.sh` cross-compiles and runs the Windows test
suite under Wine (excluding two NTFS junction tests that Wine's `mklink /J`
does not create).

## Verification status

Core indexing, query parsing, ranking, config, `why`, and the palette state
model pass unit and contract tests on Linux and under Wine smoke runs. Real
Windows hardware is still needed to verify live USN journal reads and wrap
recovery, `LocalSystem` service execution, `Ctrl+Alt+Space` global hotkey
delivery, palette animation timing and DWM transition flags, NTFS junction
tests, and the 30 MB palette / 8 s 1M-name / 20 ms query targets.

## Docs

- [`docs/spec-m0.md`](docs/spec-m0.md) — M0 architecture and build contract
- [`docs/settings.md`](docs/settings.md) — `tachyon.toml` keys and query syntax
- [`docs/architecture-baseline.md`](docs/architecture-baseline.md) — module map and design decisions
- [`docs/design-system.md`](docs/design-system.md) — brand, voice, and palette tokens
- [`docs/state-machines.md`](docs/state-machines.md) — volume, indexer, and UI state machines

## License

MIT — see [`LICENSE`](LICENSE). Embedded palette font Archivo Regular is
licensed under the SIL Open Font License 1.1 (`crates/app/assets/fonts/OFL.txt`).

Thank you for reading. ♡
