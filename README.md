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

To upgrade to v1.2.1, run the new setup EXE. Setup closes Tachyon, stops the
indexer service if installed, and replaces the binaries in place. It keeps your
configuration and index, then relaunches Tachyon if you leave **Launch Tachyon**
selected.

## Usage

Open `Tachyon` from the Start menu or press `Ctrl+Alt+Space` to summon the
palette. Pass `--background` to start hidden (used by `tachyon autostart enable`),
`--in <DIR>` to scope to a folder, or `--uri <URI>` for `search-ms:` and
`tachyon:` links.

The open palette has a taskbar icon. With `hide_on_blur = false`
(the default), you can click another window and return to Tachyon from the
taskbar or with `Alt+Tab`.

Left-click the native Windows system tray icon to toggle the palette. Right-click
it for **Open Tachyon**, **Settings**, **Re-index now**, **Check for updates**,
and **Quit Tachyon**.

### Window controls

The 44 px navbar at the top shows the Tachyon logo, the window title **Tachyon**,
and the **Search**, **Disks**, and **Settings** tabs. Drag the empty part of the
title bar to move the window. The window controls are at least 32 px high.
Click **Maximize / Restore** or press `F11` to maximize or restore the window.
Click **Hide** or press `Esc` to hide the palette. Click **Quit** (`×`) or press
`Ctrl+Q` to exit.

Click the **Settings** tab or press `Ctrl+,` to choose a window size. The presets
are **Compact (680×480)**, **Standard (860×580)**, **Wide (1080×700)**, and
**Maximized**. You can also resize the restored window by dragging an edge or
corner.

Every notice banner has a **×** button to dismiss it. Tachyon clears non-error
notices, such as an up-to-date message, after 6 seconds.

### Search

Smart Search puts literal matches first. With 5 or more literal matches,
Tachyon skips fuzzy search. With fewer than 5, it can append up to 8
high-confidence suggestions under **Close matches**, including acronyms such as
`vsc` for `Visual Studio Code`, small typos, and queries that combine folder and
file names, such as `downloads resume`. In a query like `report pdf`, Tachyon
gives extra weight to files with the `.pdf` extension. Search ignores case and
accents.

- `word`, `"exact phrase"`, `-word`, `-"phrase"`
- `ext:pdf;docx`, `kind:file`, `kind:dir`, `hidden:yes`
- Path fragments containing `\` or `/` (for example `src\main`)
- `size:>100mb`, `size:<1kb`, `size:10mb..1gb` (base 1024)
- `dm:today`, `dm:week`, `dm:month`, `dm:2026-10`, `dm:>2026-10-01`

Run `tachyon why <path>` to check a file's indexing and visibility. Within each
group, Tachyon ranks results by per-query pins, match tier, program boost,
launch frequency, shorter path, and modified time.

### Disk indexing

When the palette manages indexing on Windows, Tachyon indexes the system drive
first. In **Search**, it asks about additional fixed drives one at a time in
drive-letter order. Choose **Yes** to index the drive, **No** to skip it,
**Later** to defer it for this session, or **Always** to index undecided drives
automatically.

Use **Disks** to change a drive's **Yes**, **No**, or **Later** choice, re-index
a drive, or toggle **Always index new disks**. Tachyon saves drive choices under
`[disks]` and the **Always** setting as `auto_index_new_disks` in `tachyon.toml`.

Tachyon retries a failed indexing run after 5 seconds and then after 15 seconds.
After the third failure, use **Retry indexing** or **Re-index now** to try again.
Use **Index now** to start indexing on demand.

### Settings and integrations

In the **Settings** tab, choose a theme family and light, dark, or system
mode. Set the hotkey and update policy, choose whether to hide on blur or start
at sign-in, manage Windows integrations, and start a re-index.

The palette uses embedded Archivo Regular (`crates/app/assets/fonts/`, SIL OFL
1.1) and defines five theme families (`uika`, `tachyon`, `astra`, `pine`, and
`midnight`) in [`crates/app/src/theme.rs`](crates/app/src/theme.rs).

The three Windows integrations are off by default. You can also configure them
in `tachyon.toml` or use `tachyon integration <target> enable|disable|status`.

- Enable `context-menu` to add "Search with Tachyon" to Explorer folder, background, and drive menus.
- Enable `default-app` to register Tachyon in per-user Windows Default Apps for `search-ms:` and `tachyon:` URIs.
- Enable `win-search` to open Tachyon with `Win+S` and `Win+F` via a low-level keyboard hook. The hook handles these shortcuts when Ctrl, Alt, and Shift are released.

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
