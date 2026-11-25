# Tachyon feature backlog (advisory rounds 1–5)

Source: four advisory passes on 2026-11-17. Each pass ran without reading the repo, from a brief
that listed every earlier recommendation and rejection. Pass 4 reported the list as close to
saturated. Notes marked **code** were checked against the repository on the same day.

IDs are stable. `docs/architecture-baseline.md` refers to them.

## Round 1

| ID | Feature | Horizon | Note |
|---|---|---|---|
| F01 | Live USN journal reader with restart catch-up | M0 | **code:** `usn.rs` has the parser and batch applier; nothing reads a live volume yet |
| F02 | Launch-frequency ranking | M0 | Needs a write path the read-only palette lacks; see decision D1 |
| F03 | Programs and shortcuts (Start Menu `.lnk`, PATH executables) boosted for short queries | M0 | |
| F04 | Copy path (Ctrl+C) and reveal (Ctrl+Enter) keys | M0 | Copy path is already named in the spec's `actions.rs` comment |
| F05 | Query operators: `ext:`, quoted phrase, `-term`, path fragments with `\` | M0/M1 | |
| F06 | Multi-volume and removable-drive handling | M1 | Overlaps spec open question 4 |
| F07 | Size and date columns with sorting | M1 | **code:** `size` and `mtime` are already in `tachyon_files` |
| F08 | Run as administrator (Shift+Enter) and an Open with submenu | M1 | |

## Round 2

| ID | Feature | Horizon | Note |
|---|---|---|---|
| F09 | Results respect the viewing user's permissions | M0 | The elevated service indexes every profile's names |
| F10 | Shipped default excludes; hidden and system files hidden unless asked | M0 | **code:** walk mode writes `attrs = 0`, so it cannot hide anything yet |
| F11 | Unicode NFC normalization and consistent case folding | M0 | **code:** the LIKE fallback uses SQLite `lower()`, which is ASCII-only |
| F12 | Startup at login, HiDPI and multi-monitor placement, system light/dark | M0 | **code:** `theme.rs` has dark canon tokens only |
| F13 | Indexer state shown in the palette | M0 | |
| F14 | Acronym and subsequence matching | later | Trigrams cannot serve these |
| F15 | Query history recall and pinned results | later | Same write-path question as F02 |
| F16 | Drag-and-drop out of the result list | later | |

## Round 3

| ID | Feature | Horizon | Note |
|---|---|---|---|
| F17 | Configurable hotkey with a visible conflict notice and rebind | M0 | **code:** config has `hotkey`; a conflict already exits 5 and names the owner |
| F18 | Capped, lazily paged result list with an "N+ matches" count | M0 | |
| F19 | NUL-separated CLI output (`-0`) | M0 | **code:** `--json` and `--limit` already exist |
| F20 | `tachyon why <path>` diagnostic | M0/M1 | |
| F21 | Size and date filters (`size:>100mb`, `dm:today`) | M1 | |
| F22 | Scope the search to the folder open in Explorer | later | Reads the folder through Shell COM; no injection |
| F23 | Screen-reader support (UI Automation names and roles) | later | Cheap if planned with the list |
| F24 | Settings as a documented TOML file, reloaded on change | M0 | |

## Round 4

| ID | Feature | Horizon | Note |
|---|---|---|---|
| F25 | Fast 1–2 character queries | M0 | **code:** these fall back to `LIKE '%x%'`, a full scan |
| F26 | Reliable keyboard focus when the hotkey fires | M0 | |
| F27 | Match highlighting and middle-ellipsis paths | M0 | |
| F28 | Cloud placeholder safety (OneDrive/Dropbox attributes) | decide now, build in H2 | `attrs` already carries the bits |
| F29 | Ctrl+Shift+C copies the file itself (`CF_HDROP`) | later | |

## Round 5

Run on 2026-11-18 with a lighter brief. The adviser judged the list saturated.

| ID | Feature | Horizon | Note |
|---|---|---|---|
| N01 | Detect a journal wrap, deletion or id change and rescan | M0 | **code:** already done: `decide_resume` returns `IdChanged` or `Wrapped` and the volume is reloaded |
| N02 | DB file readable only by the service account, with per-user filtering behind a broker | M1 | Ties to spec question 2: the owner kept the per-machine service with the DB ACL'd to the installing user |
| N03 | Hard links: index every name and parent of one file reference | M1 | A USN record names one link only. Partly done 2026-11-25: link rows for `\Windows` and for links the journal reports (`links.rs`) |
| N04 | Accent-insensitive matching | M1 | **done 2026-11-18.** The earlier "covered" note was wrong: `cafe` did not find `Café`. Now `fold::search_key` drops accents for matching only, and FTS names hold that form (`fts_name_form = search2`) |
| N05 | CLI exit code for "no matches" | M0 | **done:** exit 7 `NoMatch` (owner decision 2026-11-18). 1 is `Io`, so the next free code; marked "not an error" in `exit.rs` and spec §4 |
| N06 | `tachyon check` / `reindex <volume>`: integrity check and a one-volume rebuild | M1 | Today recovery means `tachyon wipe` |

## Rejected

| ID | Item | Reason |
|---|---|---|
| R01 | Web search and online suggestions | Breaks the no-network rule |
| R02 | Calculator, clipboard history, window switcher modes | Resident state that threatens 30 MB and 0% idle CPU |
| R03 | Full Explorer context menu in the palette | Loads third-party shell extensions into the resident process |
| R04 | Rename, delete or move from the palette | Turns the read-only palette into a writer |
| R05 | Injection into Open/Save dialogs | Needs hooks into other processes |
| R06 | Regex search | The trigram index cannot serve it; full scans break 20 ms |
| R07 | Settings GUI | A TOML file covers it with less resident UI |
| R08 | Per-file icons and thumbnails | Shell handlers in-process; a per-extension icon cache is the allowed alternative |
| R09 | Folder size totals | Constant work on every USN event |
