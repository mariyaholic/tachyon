# Tachyon settings

Click the **Settings** tab or press `Ctrl+,` to edit window and app settings. Use **Disks** to
change drive preferences. You can also edit `tachyon.toml` next to `sugu.sqlite`
(`%LOCALAPPDATA%\uika\tachyon.toml` or `$UIKA_HOME/tachyon.toml`). The file and every key are
optional. Each time you open the palette, Tachyon checks the file's modification time and reloads
it if it changed. `tachyon-idx` reads the file when it starts.

An unknown key is reported once on stderr and ignored. A value of the wrong type or a file that is
not valid TOML stops the command with exit code 2 and names the key.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `hotkey` | string | `"Ctrl+Alt+Space"` | Global hotkey. Modifiers `Ctrl`, `Alt`, `Shift`, `Win`; keys `A`-`Z`, `0`-`9`, `F1`-`F24`, `Space`. At least one modifier. `tachyon hotkey set Ctrl+Shift+K` rewrites this line. |
| `hide_on_blur` | bool | `false` | Set to `true` to hide the palette when it loses focus. With `false`, the palette stays open and you can return to it from the taskbar or with `Alt+Tab`. |
| `window_width` | integer | `860` | Width of the restored palette in logical pixels. |
| `window_height` | integer | `580` | Height of the restored palette in logical pixels. |
| `window_maximized` | bool | `false` | Start the palette maximized when `true`. |
| `auto_index_new_disks` | bool | `false` | Index undecided fixed drives automatically when `true`. |
| `[disks]` | table | empty | Use a drive letter as the key and `"yes"`, `"no"`, or `"later"` as its value. |
| `excludes` | list of strings | `[]` | Glob patterns (`*`, `?`) matched against the entry name and the full path. A match drops the entry and everything below it at index time. |
| `default_excludes` | bool | `true` | Also drop the shipped list: `$Recycle.Bin`, `System Volume Information`, `\Windows\WinSxS`, `\Windows\Installer`, `node_modules`, `.git`, `\AppData\Local\Temp`. A name matches any path component. An entry starting with `\` matches that run of components anywhere below the volume or walk root. |
| `show_hidden` | bool | `false` | Show entries with the hidden or system attribute. A query can also say `hidden:yes`. |
| `roots` | list of strings | `[]` | Folders indexed in walk mode. Fixed NTFS drives use the USN journal without being listed. |
| `walk_removable` | bool | `false` | Index removable and non-NTFS drives in walk mode when they appear. |
| `follow_links` | bool | `false` | Follow junctions and symbolic links during a walk. A cycle guard stops loops. |
| `busy_timeout_ms` | integer | `2000` | How long a database call waits for a lock before exit code 6. |
| `max_results` | integer | `50` | Results per page, 1 to 1000. |
| `theme` | `"system"`, `"dark"` or `"light"` | `"system"` | Light or dark face. `system` follows the Windows app theme and uses dark when it cannot be read. |
| `theme_family` | `"uika"`, `"tachyon"`, `"astra"`, `"pine"` or `"midnight"` | `"uika"` | Colour family. `uika` is the canon (Doloris dark, Sumimi light). `tachyon` takes its colours from Agnes Tachyon. `astra` and `pine` come from Yozora (`pine` pairs with Yozora's `ledger` for light), `midnight` from mh-ticker (paired with `paper`). |
| `autostart` | bool | `false` | Start the palette hidden at login. The palette applies this value to the `HKCU` Run entry when it starts. `tachyon autostart enable` does the same by hand. |
| `update_check` | `"off"`, `"daily"`, or `"weekly"` | `"off"` | Tachyon checks for updates when the palette opens and a check is due. `"daily"` checks every 24 hours with a 1-hour retry window after a network error. `"weekly"` checks every 7 days with a 24-hour retry window. `"off"` disables automatic checks. |
| `context_menu` | bool | `false` | Tracks whether the per-user Explorer "Search with Tachyon" context menu is enabled. `tachyon integration context-menu enable` writes the `HKCU` keys and sets this flag. |
| `default_app` | bool | `false` | Tracks whether Tachyon is registered in per-user Windows Default Apps for `search-ms:` and `tachyon:` URIs. `tachyon integration default-app enable` writes the `HKCU` keys and sets this flag. |
| `intercept_win_search` | bool | `false` | Opt-in `WH_KEYBOARD_LL` hook on the hotkey thread that intercepts `Win+S` and `Win+F` (without Ctrl, Alt, or Shift) to open the palette. Managed cleanly on start and config reload. |

Windows setup enables `"daily"` by default. Run `tachyon update --set-policy daily`
to save that policy, or pass `weekly` or `off` to choose another policy.
When the palette offers a new release, click **Update to vX.Y.Z** or run
`tachyon update --install`. Tachyon verifies the installer's SHA-256 checksum
before running the in-place upgrade.

The **Window size** presets in **Settings** save the width, height, and maximized
state. Press `F11` or click **Maximize / Restore** in the navbar to toggle the
current window's maximized state.

Use `[disks]` to set the palette's indexing policy. For example, the palette
queues drive `D` with `D = "yes"` and skips drive `E` with `E = "no"`. **Later**
in **Disks** saves `"later"` until you choose another setting for the drive.
**Later** in the prompt defers the drive for the current session. **Always** in
the prompt turns on `auto_index_new_disks` and keeps existing drive choices.

## Search syntax

| Input | Meaning |
|---|---|
| `word` | Tachyon matches unquoted words against the name and can also use the path for multi-word queries. Every word must match. Tachyon ignores differences in case, accents, and Unicode normalization. |
| `"two words"` | The name contains the exact phrase. |
| `-word`, `-"two words"` | The name must not contain it. |
| `ext:pdf;docx` | Extension is one of the list (files only). |
| `kind:file`, `kind:dir` | Only files, or only folders. |
| `src\main`, `src/main` | The full path contains the fragment. |
| `size:>100mb`, `size:<1kb`, `size:10mb..1gb`, `size:512` | Size range. Units `b`, `kb`, `mb`, `gb`, base 1024. Files whose size is not known yet never match. |
| `dm:today`, `dm:yesterday` | Modified on that local day. |
| `dm:week`, `dm:month` | Modified in the last 7 or 30 days, counting today. |
| `dm:2026`, `dm:2026-10`, `dm:2026-10-03` | Modified in that year, month or day. |
| `dm:>2026-10-01`, `dm:<2026-10-01` | Modified after the end of that day, or before its start. |
| `hidden:yes` | Include hidden and system entries for this query. |

A value that does not parse (`size:big`) is treated as an ordinary word. A query with no name word
(`ext:pdf dm:today`) lists the newest files first.

### Smart Search

Tachyon uses the trigram index for substring matches of three or more characters and shows
literal matches first. When at least 5 literal matches pass the query filters, Tachyon skips
fuzzy search. With fewer than 5, Tachyon can add up to 8 high-confidence suggestions under
**Close matches**. Suggestions can match initials such as `vsc` for `Visual Studio Code`, letters
in order, small typos, or combinations of folder and file names such as `downloads resume` for
`Downloads\resume.pdf`. For typos, Tachyon allows one edit for terms of four to seven characters
and up to two for longer terms.

When a common extension follows another search word, Tachyon treats a matching file extension as
a strong match. For example, `report pdf` favours `report.pdf` over `report_pdf.txt`. Use
`report ext:pdf` to require the `.pdf` extension.

## Files next to `sugu.sqlite`

`tachyon-ui.sqlite` holds launch counts, the last 200 queries, and pinned results.
The palette and `tachyon update` store the last successful check timestamp, latest
version tag, release URL, retry deadline, and dismissed version in the same file.
`tachyon wipe --yes` removes it together with `sugu.sqlite`.
