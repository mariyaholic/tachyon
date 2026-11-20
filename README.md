![Tachyon](crates/app/assets/banners/tachyon-promo.png)

# Tachyon

_made by [maria](https://github.com/mariyaholic)_

I made Tachyon to index file names on your drives and find them as you type.
It is a small thing and I'm fond of it. The index keeps itself current from
the NTFS change journal, and substring search runs on SQLite FTS5 trigrams.
M0 indexes names only, not file contents. It has no network code.

Atlas card `mh-sugu-001`, suite Sugu.

## Layout

| Crate | Binary | Job |
|---|---|---|
| `crates/core` | none | types, ranking, database, paths; no Windows-only code |
| `crates/idx` | `tachyon-idx` | the indexer; the only part that opens a volume handle |
| `crates/app` | `tachyon` | queries, open/reveal verbs, hotkey, tray, palette model |

## Quickstart

```powershell
cargo build --release
.\target\release\tachyon.exe --help
.\target\release\tachyon.exe --status
.\target\release\tachyon.exe --probe
```

## Status

M0. Indexing and queries work from the command line. The palette window is
not drawn yet: `crates/app/src/palette.rs` holds its model, and
`crates/app/src/theme.rs` holds the canon colours and fonts it must paint
with. Every budget in the spec is a target with a measuring method, not a
measurement.

## Build and test

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

## Spec

[`docs/spec-m0.md`](docs/spec-m0.md) is the M0 build contract. Its links to
the app atlas point into the `mariyaholic` repo, where the atlas lives.

## License

MIT

Thank you for reading. ♡
