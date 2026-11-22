![Tachyon](crates/app/assets/banners/tachyon-promo.png)

# Tachyon

_made by [maria](https://github.com/mariyaholic)_

I made Tachyon to index file names on your drives and find them as you type.
It is a small thing and I'm fond of it. Tachyon reads the NTFS change journal to
keep the index current and uses SQLite FTS5 trigrams for substring search.

## Install and upgrade

Download `tachyon-<version>-windows-x64-setup.exe` from
[GitHub Releases](https://github.com/mariyaholic/tachyon/releases) (a portable
`tachyon-<version>-windows-x64.zip` and `SHA256SUMS.txt` are published alongside
it).

The installer defaults to `%LOCALAPPDATA%\Programs\Tachyon` for a per-user
install, or `C:\Program Files\Tachyon` when installing for all users with the
optional NTFS change-journal service.

To upgrade an existing installation such as v1.0.0, run the new setup EXE. Setup
closes Tachyon, stops the indexer service if installed, and replaces the binaries
in place. It keeps your configuration and index, then relaunches Tachyon if
you leave **Launch Tachyon** selected.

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

Tachyon checks for updates when you open the palette and a check is due. With
`daily`, it checks every 24 hours and waits 1 hour to retry after a network error.
With `weekly`, it checks every 7 days and waits 24 hours to retry. Set the policy
to `off` to disable automatic checks. Setup enables daily checks by default.
Clear **Check for updates daily** during setup to opt out.

Each check sends one HTTPS `HEAD` request to GitHub Releases and transfers zero
body bytes. Tachyon runs no idle polling loop.

When Tachyon finds a newer version, the palette footer offers a one-click
**Update to vX.Y.Z** button alongside **Notes** and a dismiss button. Run
`tachyon update --install` to check for and install a newer version from the CLI.
Tachyon downloads `tachyon-<ver>-windows-x64-setup.exe` and `SHA256SUMS.txt` over
HTTPS from allowed GitHub hosts. It verifies the installer's SHA-256 checksum
before running setup silently. Setup upgrades Tachyon in place and relaunches it
automatically.

Run `tachyon update --set-policy daily` to enable daily checks, `tachyon update`
to check immediately, or `tachyon update --dismiss` to hide a version notice.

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
