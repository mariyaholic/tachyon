# Tachyon design system

The brand and palette rules for Tachyon. Values come from `crates/app/src/theme.rs` (`TACHYON_DARK`, `TACHYON_LIGHT`) and `crates/app/src/window/ui.rs`; when those change, update this file and `docs/design-system/tokens.json` together. `docs/design-system/components.css` is a reference stylesheet for brand pages and mock-ups; the palette window itself paints from `theme.rs`.

A browsable copy with live previews lives in a claude.ai design-system artifact named "Tachyon".

Tachyon is a keyboard-first file finder for Windows: press Ctrl+Alt+Space, type part of a name, open the file. Everything here serves that one motion, so the interface stays dark, small and quiet, and colour goes only where the eye needs to land next.

## Character

A tachyon is a particle that can only travel faster than light. It never slows down, and nothing catches it. The name also nods to an unbeaten racing career that ended almost as soon as it began. The brand takes three things from both:

- **Speed with no ceiling.** The brand face leans forward and stretches wide, as if pulled by its own speed: `hero`, `title` and `kicker` are italic and set with `tx-stretch`.
- **Brevity.** The palette appears, does one job at full effort and is gone. Nothing fades out. Marks end in a hard cut, never a taper into nothing.
- **Determination.** Every surface pushes toward one result. Titles are verbs or outcomes ("Find it before you finish typing"), never slogans about the product.

Use the stretched italic only on brand surfaces: covers, the installer, the site, docs titles. Inside the palette window the type stays upright and quiet so the results carry the speed.

## Voice

- Write sentence case, plain and short. Say what happened and what to do: "No matches. The index may be behind: refreshing now".
- Name things the way the user sees them: files, folders, drives. Never "FRN", "USN" or "FTS" in product text.
- No exclamation marks, no emoji, no apologies.
- Numbers keep their units: `1.2 MB`, `2026-11-18`. Dates are ISO.

## Colour

The palette has two faces, `dark` (the default) and `light`, with the same roles in each. Build every surface from these roles and never from raw values.

- `ground` is the window. `panel` raises, `input` sinks, `panel-2` marks the selected row and idle controls.
- `accent` (sprint green) is the one place to look: the selection bar, the focus stroke, the match underline, the pinned marker. Use it once per row at most.
- `accent-bright` colours only the matched characters inside a result name.
- `secondary` (lab pink) marks context that is not the result itself: the scope chip and the cloud marker.
- `lining` is for notices and errors. It always comes with words.
- `text` for names and input, `muted` for paths, sizes, dates and placeholders, `bright` for the rare heading.
- Text on an `accent` fill uses `on-accent`.
- `line` is decorative. `line-strong` frames the window but sits at about 2.1:1 on `ground`; a control that needs a visible edge also changes fill (`panel-2`) or gains the `accent` stroke on focus.

Focus: the focused control takes a 1px `accent` stroke. It holds 10.8:1 on `panel-2` in dark and 5.2:1 in light.

## Type

Brand surfaces use three families from Google Fonts, all under the SIL Open Font License, so they can also ship inside the app:

- `display`, Anybody: a variable face with a width axis. Set `hero`, `title` and `kicker` in it at weight 800 to 900, italic, with `tx-stretch` (`font-stretch: 150%`). Only on `ground`, in `bright` or `accent`.
- `body`, Archivo: running text in `lead` and `body`, upright, in `text` on `ground` and `panel`.
- `mono`, IBM Plex Mono: paths, sizes, timings and commands in `data`, in `muted` or `text`.

Do not set more than one `hero` per surface, and never set body text in `display`.

The palette window uses `ui`: Archivo Regular, embedded in the app (`crates/app/assets/fonts/`, with its OFL licence). Installed Segoe UI and then Meiryo fill in glyphs Archivo lacks, Japanese names included.

- `query` 18px for the search field.
- `row-name` 15px for the name line of a result.
- `label` 12.5px for notices, the empty state and the scope chip.
- `meta` 11.5px for the folder path, size, date and markers.

No bold in the palette. Emphasis comes from colour (`accent-bright`) and the match underline.

## Layout

- The window is `window-width` × `window-height` (680 × 440 logical px), square corners (`radius-none`), a 1px `line-strong` frame topped by a 2px `accent` edge, `space-frame` inner margin.
- A result row is `row-height` (40px) tall: name on top at `space-bar` inset, folder path on the bottom, metadata right-aligned at `space-edge` with `space-meta` between items.
- The selected row fills with `panel-2` at `radius-row` and carries a `space-bar`-wide `accent` bar on its left edge.
- Long folder paths shorten in the middle (`C:\Users\…\Finance`) so the drive and the last folder stay readable.
- No shadows, no gradients. Motion is limited to two short moves: on show, a 2px `accent` edge draws across the top in 70 ms and stays; the selection slides between rows in 50 ms. Hiding is instant. Both are skipped when Windows' animation setting is off.

## Iconography

Text markers instead of icons inside the palette: `pinned` in `accent`, `cloud` in `secondary`, both `meta` size, right side of the row.

`crates/app/assets/icons/` holds `tachyon.svg`, `tachyon.ico`, and `tachyon.png`, and
`crates/app/assets/banners/tachyon-promo.png` serves as the README banner. They are not yet
wired into the Windows executable, palette viewport, or tray icon.

## Tokens

### Colour

| Token | Dark | Light | Use |
|---|---|---|---|
| `ground` | `#110c0a` | `#f6f3ec` | Window background: the palette frame and the result list sit on it. |
| `panel` | `#1a1310` | `#fffdf9` | Raised surfaces: menus, dialogs, faint row striping. |
| `panel-2` | `#231a15` | `#f0ebe1` | Selected result row fill, hovered and idle controls, the scope chip ground. |
| `input` | `#0d0908` | `#ece6da` | Search field well, sunk below ground. |
| `line` | `#3b2b22` | `#ddd3c2` | Hairline separators on non-interactive elements. Decorative only, never the sole border of a control. |
| `line-strong` | `#5a4232` | `#b9a88f` | Window frame stroke and hovered control border. Source value is 2.1:1 on ground in both themes, under the 3:1 control-border floor; kept exact. Pair it with a fill change so a control never relies on this border alone. |
| `accent` | `#b5dc3c` | `#4c6a0e` | Selection bar, focus and active stroke, match underline, the pinned marker. As text on ground, panel and panel-2 (dark 10.8:1, light 5.2:1 on panel-2). |
| `accent-bright` | `#d3f07a` | `#3e5709` | Matched characters inside a result name, on ground and panel-2. |
| `on-accent` | `#110c0a` | `#fffdf9` | Text and glyphs on an accent fill (dark 12.3:1, light 6.1:1). |
| `secondary` | `#ec7d88` | `#a3303f` | Scope chip text and the cloud marker, on panel-2 and ground. |
| `bright` | `#f4f0e8` | `#2a1a12` | Highest-emphasis text such as a heading in a dialog; 7:1 or better on every ground. |
| `lining` | `#f08a6c` | `#a8321f` | Notices and errors, as text on ground. Always a sentence, never colour alone. |
| `text` | `#e6dfd4` | `#3a2a20` | Result names, search input text, body copy on ground, panel and panel-2. |
| `muted` | `#a8998a` | `#6b5a4c` | Folder path, size, date, placeholder and the empty-state line, on ground and panel-2. |

### Type

| Family | Stack |
|---|---|
| `display` | Anybody, "Arial Black", sans-serif |
| `body` | Archivo, "Segoe UI", system-ui, sans-serif |
| `mono` | "IBM Plex Mono", Consolas, monospace |
| `ui` | Archivo, "Segoe UI", Meiryo, system-ui, sans-serif |

| Style | Family | Size / line | Weight | Use |
|---|---|---|---|---|
| `hero` | `display` | 96px / 0.9 | 900 italic | The name on covers, the installer and the site. Always with class tx-stretch (font-stretch 150%). One per surface. |
| `title` | `display` | 40px / 1 | 800 italic | Page and section titles on brand surfaces, with tx-stretch. |
| `kicker` | `display` | 13px / 16px | 700 italic | Uppercase run-in above a title, in accent. With tx-stretch. |
| `lead` | `body` | 18px / 28px | 500 | First paragraph under a title. |
| `body` | `body` | 15px / 24px | 400 | Running text on brand surfaces and docs. |
| `data` | `mono` | 12px / 16px | 400 | Paths, sizes, timings and commands in docs and on brand surfaces. |
| `query` | `ui` | 18px / 24px | 400 | The search field. One line, never wraps. |
| `row-name` | `ui` | 15px / 20px | 400 | File or folder name on the first line of a result row. |
| `label` | `ui` | 12.5px / 18px | 400 | Notices, the empty state, the scope chip. |
| `meta` | `ui` | 11.5px / 14px | 400 | Folder path, size, date and row markers. |

### Spacing

| Token | Value | Use |
|---|---|---|
| `space-bar` | 3px | Width of the selection bar; top inset of a row name. |
| `space-gap` | 6px | Gap between the search field and the result list. |
| `space-edge` | 8px | Right inset of row metadata. |
| `space-meta` | 10px | Gap between metadata items on the right of a row. |
| `space-frame` | 12px | Window inner margin; left inset of row text. |

### Radius

| Token | Value | Use |
|---|---|---|
| `radius-none` | 0 | The palette window frame is square. |
| `radius-bar` | 1px | Selection bar ends. |
| `radius-row` | 4px | Selected row fill, chips. |

### Sizes

| Token | Value | Use |
|---|---|---|
| `row-height` | 40px | Every result row: name line plus folder line. |
| `window-width` | 680px | Palette window, logical pixels. |
| `window-height` | 440px | Palette window, logical pixels. |
| `footer-height` | 22px | Status line under the list. |

## Components

### Palette

The whole window as it opens on Ctrl+Alt+Space: SearchField, ResultRows, footer, inside a square `line-strong` frame with a 2px `accent` top edge, on `ground`.

- 680 × 440 logical px, `space-frame` margin, `space-gap` under the field.
- Esc hides it; a second launch shows it again with the last query selected.

### SearchField

The single-line query box at the top of the palette, always focused while the palette is open.

- Set the text in `query` (18px) with `text` on `input`; the placeholder reads "Search" in `muted`.
- The focused field takes a 1px `accent` border. The field never loses focus while the palette is visible.
- When a folder scope is active, a ScopeChip sits to its left.
- The consumer provides the value and an on-change handler; every edit re-runs the search.

### ScopeChip

Shows that results are limited to one folder, with `secondary` text on `panel-2`.

- Text is "in " plus the folder label, `label` size, `radius-row` corners.
- Only one chip at a time. It sits left of the SearchField and leaves when the scope is cleared.

### ResultRow

One file or folder in the result list, 40px tall, two lines.

- First line: the name in `row-name`, `text`, with each matched run in `accent-bright` and a 1px `accent` underline.
- Second line: the parent folder in `meta`, `muted`, shortened in the middle so the drive and last folder stay visible.
- Right side, right to left: date (ISO), size (files only), then RowMarkers, `space-meta` apart.
- The selected row fills `panel-2` with a `space-bar` `accent` bar on its left. Only one row is selected.
- The consumer provides name, path, size, modified time, attributes and the match ranges.

### RowMarker

A one-word state on the right of a ResultRow, in `meta` size.

- `pinned` in `accent`: the user pinned this result to the top.
- `cloud` in `secondary`: an online-only file that will download on open.
- Words, never icons, so each state reads without colour.

### Notice

A one-line message above or in place of the results.

- Errors and failed actions: `lining`, `label` size, a full sentence that says what failed.
- Empty state: `muted`, `label` size. When the index is stale, say so and say it is refreshing.
- One notice at a time; the next search clears it.

### Headline

The brand title block for covers, the installer, the site and docs: kicker, title, lead, optional data line.

- `kicker` in `accent`, uppercase, then `title` in `bright`, both italic display with `tx-stretch`.
- `lead` upright in `body` family, `text`. A `data` line in mono, `muted`, when a real path, size or timing helps.
- One Headline per surface. The consumer provides the four strings; the kicker states a fact, the title states an outcome.
- Brand surfaces only. Never inside the palette window.

## Motion

- Show: a 2px `accent` edge draws across the top of the window in 70 ms and stays; the selection bar grows with it.
- Selection: the highlight slides to the new row in 50 ms, cubic ease-out. A new result list or a jump of more than three rows snaps.
- Hide: instant. Input is never delayed by motion.
- Both motions are skipped when Windows' "Animate controls and elements inside windows" is off. Windows' own open and close transition is turned off. Code: `crates/app/src/motion.rs`.
