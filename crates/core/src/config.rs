//! Settings file (`tachyon.toml`) loader, change detection and key writer (F17, F24).
//!
//! `docs/settings.md` documents every key. Unknown keys are collected in
//! [`Config::unknown_keys`] and reported once on stderr. They never fail the load.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use toml::{Spanned, Table, Value};

use crate::exit::{Error, Result};
use crate::update::UpdateCheckMode;

/// Light or dark face. `System` follows the Windows app theme (`AppsUseLightTheme`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeSetting {
    System,
    Dark,
    Light,
}

/// Colour family; each has a dark and a light face (`crates/app/src/theme.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeFamily {
    #[default]
    Uika,
    Tachyon,
    Astra,
    Pine,
    Midnight,
}

impl ThemeFamily {
    pub const ALL: [ThemeFamily; 5] = [
        ThemeFamily::Uika,
        ThemeFamily::Tachyon,
        ThemeFamily::Astra,
        ThemeFamily::Pine,
        ThemeFamily::Midnight,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ThemeFamily::Uika => "uika",
            ThemeFamily::Tachyon => "tachyon",
            ThemeFamily::Astra => "astra",
            ThemeFamily::Pine => "pine",
            ThemeFamily::Midnight => "midnight",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub hotkey: String,
    pub excludes: Vec<String>,
    pub default_excludes: bool,
    pub show_hidden: bool,
    pub hide_on_blur: bool,
    pub roots: Vec<String>,
    pub walk_removable: bool,
    pub follow_links: bool,
    pub busy_timeout_ms: u64,
    pub max_results: usize,
    pub theme: ThemeSetting,
    pub theme_family: ThemeFamily,
    pub autostart: bool,
    /// The automatic update check policy accepts `off`, `daily`, or `weekly`.
    pub update_check: UpdateCheckMode,
    pub context_menu: bool,
    pub default_app: bool,
    pub intercept_win_search: bool,
    /// Keys present in the file that Tachyon does not know.
    pub unknown_keys: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: "Ctrl+Alt+Space".to_string(),
            excludes: Vec::new(),
            default_excludes: true,
            show_hidden: false,
            hide_on_blur: false,
            roots: Vec::new(),
            walk_removable: false,
            follow_links: false,
            busy_timeout_ms: 2_000,
            max_results: 50,
            theme: ThemeSetting::System,
            theme_family: ThemeFamily::Uika,
            autostart: false,
            update_check: UpdateCheckMode::Off,
            context_menu: false,
            default_app: false,
            intercept_win_search: false,
            unknown_keys: Vec::new(),
        }
    }
}

/// Every supported config key.
pub const KNOWN_KEYS: [&str; 17] = [
    "hotkey",
    "excludes",
    "default_excludes",
    "show_hidden",
    "hide_on_blur",
    "roots",
    "walk_removable",
    "follow_links",
    "busy_timeout_ms",
    "max_results",
    "theme",
    "theme_family",
    "autostart",
    "update_check",
    "context_menu",
    "default_app",
    "intercept_win_search",
];

impl Config {
    /// Loads `path`. A missing file gives the defaults. Malformed TOML or a value of the wrong
    /// type is a CLI error (exit 2) that names the key.
    pub fn load(path: &Path) -> Result<Self> {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Ok(Self::default());
        };
        Self::parse(&raw)
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let table: Table = raw
            .parse()
            .map_err(|e| Error::Cli(format!("invalid config: {e}")))?;
        let mut cfg = Self::default();
        for (key, value) in &table {
            match key.as_str() {
                "hotkey" => cfg.hotkey = want_string(key, value)?,
                "excludes" => cfg.excludes = want_strings(key, value)?,
                "default_excludes" => cfg.default_excludes = want_bool(key, value)?,
                "show_hidden" => cfg.show_hidden = want_bool(key, value)?,
                "hide_on_blur" => cfg.hide_on_blur = want_bool(key, value)?,
                "roots" => cfg.roots = want_strings(key, value)?,
                "walk_removable" => cfg.walk_removable = want_bool(key, value)?,
                "follow_links" => cfg.follow_links = want_bool(key, value)?,
                "busy_timeout_ms" => cfg.busy_timeout_ms = want_uint(key, value)?,
                "max_results" => cfg.max_results = want_uint(key, value)?.clamp(1, 1_000) as usize,
                "theme" => {
                    cfg.theme = parse_theme(&want_string(key, value)?)?;
                }
                "theme_family" => {
                    cfg.theme_family = parse_family(&want_string(key, value)?)?;
                }
                "autostart" => cfg.autostart = want_bool(key, value)?,
                "update_check" => {
                    cfg.update_check = parse_update_check(&want_string(key, value)?)?;
                }
                "context_menu" => cfg.context_menu = want_bool(key, value)?,
                "default_app" => cfg.default_app = want_bool(key, value)?,
                "intercept_win_search" => cfg.intercept_win_search = want_bool(key, value)?,
                other => cfg.unknown_keys.push(other.to_string()),
            }
        }
        Ok(cfg)
    }

    /// Prints each unknown key once on stderr.
    pub fn report_unknown(&self, seen: &mut BTreeSet<String>) {
        for key in &self.unknown_keys {
            if seen.insert(key.clone()) {
                eprintln!("tachyon: ignoring unknown config key '{key}'");
            }
        }
    }
}

fn parse_theme(raw: &str) -> Result<ThemeSetting> {
    match raw.to_ascii_lowercase().as_str() {
        "system" => Ok(ThemeSetting::System),
        "dark" => Ok(ThemeSetting::Dark),
        "light" => Ok(ThemeSetting::Light),
        other => Err(Error::Cli(format!(
            "invalid config: theme must be system, dark or light, got {other}"
        ))),
    }
}

fn parse_family(raw: &str) -> Result<ThemeFamily> {
    let lower = raw.to_ascii_lowercase();
    ThemeFamily::ALL
        .into_iter()
        .find(|f| f.name() == lower)
        .ok_or_else(|| {
            Error::Cli(format!(
                "invalid config: theme_family must be uika, tachyon, astra, pine or midnight, got {raw}"
            ))
        })
}

fn parse_update_check(raw: &str) -> Result<UpdateCheckMode> {
    UpdateCheckMode::parse(raw).ok_or_else(|| {
        Error::Cli(format!(
            "invalid config: update_check must be off, daily, or weekly, got {raw}"
        ))
    })
}

fn want_string(key: &str, v: &Value) -> Result<String> {
    v.as_str()
        .map(str::to_string)
        .ok_or_else(|| type_err(key, "a string"))
}

fn want_bool(key: &str, v: &Value) -> Result<bool> {
    v.as_bool().ok_or_else(|| type_err(key, "true or false"))
}

fn want_uint(key: &str, v: &Value) -> Result<u64> {
    v.as_integer()
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| type_err(key, "a non-negative integer"))
}

fn want_strings(key: &str, v: &Value) -> Result<Vec<String>> {
    let arr = v
        .as_array()
        .ok_or_else(|| type_err(key, "a list of strings"))?;
    arr.iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| type_err(key, "a list of strings"))
        })
        .collect()
}

fn type_err(key: &str, want: &str) -> Error {
    Error::Cli(format!("invalid config: {key} must be {want}"))
}

/// Config plus the file mtime it was read at. `reload_if_changed` is the only refresh path: the
/// palette calls it when it opens, so no watcher runs while the palette is hidden (D5).
#[derive(Debug)]
pub struct ConfigCache {
    path: PathBuf,
    mtime: Option<SystemTime>,
    pub config: Config,
    reported: BTreeSet<String>,
}

impl ConfigCache {
    pub fn load(path: &Path) -> Result<Self> {
        let config = Config::load(path)?;
        let mut cache = Self {
            path: path.to_path_buf(),
            mtime: file_mtime(path),
            config,
            reported: BTreeSet::new(),
        };
        cache.config.report_unknown(&mut cache.reported);
        Ok(cache)
    }

    /// Returns `Ok(true)` when the file changed and the config was replaced. A file that no longer
    /// parses keeps the previous config and returns the error so the palette can show a notice.
    pub fn reload_if_changed(&mut self) -> Result<bool> {
        let now = file_mtime(&self.path);
        if now == self.mtime {
            return Ok(false);
        }
        self.mtime = now;
        self.config = Config::load(&self.path)?;
        self.config.report_unknown(&mut self.reported);
        Ok(true)
    }
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Replaces a top-level value in the config text. `literal` is already TOML-encoded.
pub fn set_key_in_text(text: &str, key: &str, literal: &str) -> String {
    let Ok(values) = toml::from_str::<BTreeMap<String, Spanned<Value>>>(text) else {
        return text.to_owned();
    };
    if let Some(value) = values.get(key) {
        let mut updated = text.to_owned();
        updated.replace_range(value.span(), literal);
        return updated;
    }
    let key = if !key.is_empty()
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
    {
        key.to_owned()
    } else {
        Value::String(key.to_owned()).to_string()
    };
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    format!("{key} = {literal}{newline}{text}")
}

fn write_toml_key(path: &Path, key: &str, literal: &str) -> Result<()> {
    let raw = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => {
            return Err(Error::Io {
                context: "read config file",
                source,
            });
        }
    };
    let existing = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let updated = set_key_in_text(existing, key, literal);
    Config::parse(&updated)?;
    replace_config(path, &updated).map_err(|source| Error::Io {
        context: "write config file",
        source,
    })
}

fn replace_config(path: &Path, text: &str) -> io::Result<()> {
    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);
    let (path, permissions) = match fs::metadata(path) {
        Ok(metadata) => (fs::canonicalize(path)?, Some(metadata.permissions())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (path.to_owned(), None),
        Err(error) => return Err(error),
    };
    let (temp, mut file) = loop {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_file_name(format!(".tachyon-config-{}-{id}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Writes `key = "value"` into the config file at `path`, creating it when missing.
pub fn write_string_key(path: &Path, key: &str, value: &str) -> Result<()> {
    let literal = Value::String(value.to_string()).to_string();
    write_toml_key(path, key, &literal)
}

/// Writes `key = true|false` into the config file at `path`, creating it when missing.
pub fn write_bool_key(path: &Path, key: &str, value: bool) -> Result<()> {
    let literal = Value::Boolean(value).to_string();
    write_toml_key(path, key, &literal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_when_empty() {
        let cfg = Config::parse("").unwrap();
        assert_eq!(cfg, Config::default());
        assert!(cfg.default_excludes);
        assert!(!cfg.show_hidden);
        assert!(!cfg.hide_on_blur);
    }

    #[test]
    fn parses_every_key() {
        let cfg = Config::parse(
            r#"
            hotkey = "Ctrl+Alt+Space"
            excludes = ["*.tmp", 'C:\x']
            default_excludes = false
            show_hidden = true
            hide_on_blur = true
            roots = ["D:\\data"]
            walk_removable = true
            follow_links = true
            busy_timeout_ms = 500
            max_results = 20
            theme = "dark"
            autostart = true
            update_check = "weekly"
            "#,
        )
        .unwrap();
        assert_eq!(cfg.hotkey, "Ctrl+Alt+Space");
        assert_eq!(cfg.excludes, vec!["*.tmp".to_string(), r"C:\x".to_string()]);
        assert!(!cfg.default_excludes && cfg.show_hidden && cfg.walk_removable);
        assert!(cfg.follow_links && cfg.autostart);
        assert!(cfg.hide_on_blur);
        assert!(!Config::parse("hide_on_blur = false").unwrap().hide_on_blur);
        assert_eq!(cfg.update_check, UpdateCheckMode::Weekly);
        assert_eq!(cfg.roots, vec![r"D:\data".to_string()]);
        assert_eq!((cfg.busy_timeout_ms, cfg.max_results), (500, 20));
        assert_eq!(cfg.theme, ThemeSetting::Dark);
        assert!(cfg.unknown_keys.is_empty());
    }

    #[test]
    fn unknown_keys_are_collected_not_fatal() {
        let cfg = Config::parse("colour = 3\nhotkey = \"F1\"\n").unwrap();
        assert_eq!(cfg.unknown_keys, vec!["colour".to_string()]);
        assert_eq!(cfg.hotkey, "F1");
        let mut seen = BTreeSet::new();
        cfg.report_unknown(&mut seen);
        assert!(seen.contains("colour"));
    }

    #[test]
    fn daily_update_check_loads_from_config() {
        let cfg = Config::parse("update_check = \"daily\"").unwrap();
        assert_eq!(cfg.update_check, UpdateCheckMode::Daily);
    }

    #[test]
    fn wrong_types_and_bad_toml_are_cli_errors() {
        for bad in [
            "hotkey = 3",
            "show_hidden = \"yes\"",
            "hide_on_blur = \"yes\"",
            "busy_timeout_ms = -1",
            "excludes = \"x\"",
            "theme = \"neon\"",
            "update_check = \"hourly\"",
            "this is not toml",
        ] {
            let err = Config::parse(bad).unwrap_err();
            assert_eq!(err.exit(), crate::exit::Exit::Cli, "{bad}");
        }
    }

    #[test]
    fn set_key_replaces_or_inserts_before_tables() {
        let text = "# my settings\nhotkey = \"Alt+Space\" # old\nshow_hidden = true\n";
        let out = set_key_in_text(text, "hotkey", "\"Ctrl+Space\"");
        assert_eq!(
            out,
            "# my settings\nhotkey = \"Ctrl+Space\" # old\nshow_hidden = true\n"
        );
        let out = set_key_in_text("[x]\na = 1\n", "hotkey", "\"F1\"");
        assert_eq!(out, "hotkey = \"F1\"\n[x]\na = 1\n");
        assert_eq!(set_key_in_text("", "hotkey", "\"F1\""), "hotkey = \"F1\"\n");
    }

    #[test]
    fn write_string_key_round_trips() {
        let dir = std::env::temp_dir().join(format!("tachyon-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tachyon.toml");
        write_string_key(&path, "hotkey", "Ctrl+Alt+K").unwrap();
        assert_eq!(Config::load(&path).unwrap().hotkey, "Ctrl+Alt+K");
        let raw = "# My settings\r\n'hotkey' = 'F1' # my shortcut\r\nhide_on_blur = true\r\n[other]\r\nhotkey = 'F2'\r\n";
        fs::write(&path, raw).unwrap();
        let value = "C:\\Démo\\\"A\" # a value\nsecond\tline";
        write_string_key(&path, "hotkey", value).unwrap();
        let updated = fs::read_to_string(&path).unwrap();
        let serialized = Value::String(value.to_owned()).to_string();
        assert_eq!(updated, raw.replace("'F1'", &serialized));
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.hotkey, value);
        assert!(cfg.hide_on_blur);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_bool_key_round_trips() {
        let dir = std::env::temp_dir().join(format!("tachyon-cfg-bool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tachyon.toml");
        write_bool_key(&path, "autostart", true).unwrap();
        assert!(Config::load(&path).unwrap().autostart);
        write_bool_key(&path, "autostart", false).unwrap();
        assert!(!Config::load(&path).unwrap().autostart);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_key_strips_bom_and_rejects_malformed_file_without_truncating() {
        let dir = std::env::temp_dir().join(format!("tachyon-cfg-bom-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tachyon.toml");

        std::fs::write(&path, "\u{feff}theme = \"dark\"\n").unwrap();
        write_bool_key(&path, "autostart", true).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.starts_with('\u{feff}'));
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.theme, ThemeSetting::Dark);
        assert!(cfg.autostart);

        // Non-NotFound read error (directory at config path) propagates rather than truncating.
        let dir_as_file = dir.join("dir_cfg");
        std::fs::create_dir_all(&dir_as_file).unwrap();
        assert!(write_bool_key(&dir_as_file, "autostart", true).is_err());

        // Malformed TOML fails validation before overwriting the existing file.
        let bad_toml = "this is not valid toml = = =\n";
        std::fs::write(&path, bad_toml).unwrap();
        assert!(write_string_key(&path, "hotkey", "F2").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), bad_toml);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_reloads_only_when_mtime_changes() {
        let dir = std::env::temp_dir().join(format!("tachyon-cfgc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tachyon.toml");
        std::fs::write(&path, "max_results = 10\n").unwrap();
        let mut cache = ConfigCache::load(&path).unwrap();
        assert_eq!(cache.config.max_results, 10);
        assert!(!cache.reload_if_changed().unwrap());
        std::fs::write(&path, "max_results = 11\n").unwrap();
        let later = SystemTime::now() + std::time::Duration::from_secs(5);
        let f = std::fs::File::options().write(true).open(&path).unwrap();
        f.set_modified(later).unwrap();
        assert!(cache.reload_if_changed().unwrap());
        assert_eq!(cache.config.max_results, 11);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
