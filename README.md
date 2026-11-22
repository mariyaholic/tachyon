![Tachyon](crates/app/assets/banners/tachyon-promo.png)

# Tachyon

_made by [maria](https://github.com/mariyaholic)_

I made Tachyon to index file names on your drives and find them as you type.
It is a small thing and I'm fond of it. The index keeps itself current from
the NTFS change journal, and substring search runs on SQLite FTS5 trigrams.
It indexes names only and sends no network traffic unless you run `tachyon update`
or turn on weekly update checks.

## Install

Download `tachyon-<version>-windows-x64-setup.exe` from
[GitHub Releases](https://github.com/mariyaholic/tachyon/releases) (a portable
`tachyon-<version>-windows-x64.zip` and `SHA256SUMS.txt` are published alongside
it).

The installer defaults to `%LOCALAPPDATA%\Programs\Tachyon` for a per-user
install, or `C:\Program Files\Tachyon` when installing for all users with the
optional NTFS change-journal service.

## Usage

Open `Tachyon` from the Start menu or press `Ctrl+Alt+Space` to summon the
palette. Pass `--background` to start hidden (used by `tachyon autostart enable`),
`--in <DIR>` to scope to a folder, or `--uri <URI>` for `search-ms:` and
`tachyon:` links.

Queries fold case and accents:

- `word`, `"exact phrase"`, `-word`, `-"phrase"`
- `ext:pdf;docx`, `kind:file`, `kind:dir`, `hidden:yes`
- Path fragments containing `\` or `/` (for example `src\main`)
- `size:>100mb`, `size:<1kb`, `size:10mb..1gb` (base 1024)
- `dm:today`, `dm:week`, `dm:month`, `dm:2026-10`, `dm:>2026-10-01`

Run `tachyon why <path>` to check why a file is or is not findable. Results rank
by per-query pins, match tier, program boost, launch frequency, shorter path,
and modified time.

### Themes & optional integrations

The palette paints from [`crates/app/src/theme.rs`](crates/app/src/theme.rs) in
five families (`uika`, `tachyon`, `astra`, `pine`, `midnight`) with `system`,
`dark`, or `light` faces in `tachyon.toml`, using embedded Archivo Regular
(`crates/app/assets/fonts/`, SIL OFL 1.1).

Three Windows integrations are off by default and can be toggled via
`tachyon integration <target> enable|disable|status` (or in `tachyon.toml`):

- `context-menu`: adds "Search with Tachyon" to Explorer folder, background, and drive menus.
- `default-app`: registers Tachyon in per-user Windows Default Apps for `search-ms:` and `tachyon:` URIs.
- `win-search`: intercepts `Win+S` and `Win+F` via a low-level keyboard hook (leaving `Win+Shift+S` untouched).

### Updates

Update checks are off by default (`update_check = "off"`). Running `tachyon update`
or setting `update_check = "weekly"` sends a single HTTPS `HEAD` request to
GitHub Releases with redirects disabled (0-byte response body, no background
polling loop). Run `tachyon update --dismiss` to hide a version notice.

## Build from source

```powershell
cargo build --release
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

On Linux, CLI subcommands work natively and `scripts/wine-check.sh` runs the
Windows test suite under Wine.

## Docs

- [`docs/spec-m0.md`](docs/spec-m0.md) — M0 architecture and build contract
- [`docs/settings.md`](docs/settings.md) — `tachyon.toml` keys and query syntax
- [`docs/architecture-baseline.md`](docs/architecture-baseline.md) — crate map and design decisions
- [`docs/design-system.md`](docs/design-system.md) — brand, voice, and palette tokens
- [`docs/state-machines.md`](docs/state-machines.md) — volume, indexer, and UI state machines

## License

MIT — see [`LICENSE`](LICENSE). Embedded font Archivo Regular is licensed under
the SIL Open Font License 1.1 (`crates/app/assets/fonts/OFL.txt`).

Thank you for reading. ♡
