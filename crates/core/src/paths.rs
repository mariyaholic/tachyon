//! Suite ledger paths (`sugu.sqlite`) and bounded 8,192-entry FRN-to-path resolver.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use crate::exit::{Error, Result};

pub const FRN_CACHE_CAP: usize = 8_192;

#[derive(Debug, Clone, Default)]
pub struct PathEnvironment {
    pub uika_home: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

impl PathEnvironment {
    pub fn capture() -> Self {
        Self {
            uika_home: std::env::var_os("UIKA_HOME").map(PathBuf::from),
            local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            home: std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub db: PathBuf,
    /// Palette-owned ledger (launches, history, pins); see `ui_db`.
    pub ui_db: PathBuf,
    pub config: PathBuf,
    pub logs: PathBuf,
}

impl Paths {
    pub fn from_home(home: PathBuf) -> Self {
        Self {
            db: home.join("sugu.sqlite"),
            ui_db: home.join(crate::ui_db::UI_DB_FILE),
            config: home.join("tachyon.toml"),
            logs: home.join("logs"),
            home,
        }
    }

    pub fn resolve(env: &PathEnvironment) -> Result<Self> {
        if let Some(ref home) = env.uika_home {
            if !home.as_os_str().is_empty() {
                return Ok(Self::from_home(home.clone()));
            }
        }
        if let Some(ref local) = env.local_app_data {
            if !local.as_os_str().is_empty() {
                return Ok(Self::from_home(local.join("uika")));
            }
        }
        if let Some(ref home) = env.home {
            if !home.as_os_str().is_empty() {
                return Ok(Self::from_home(
                    home.join(".local").join("share").join("uika"),
                ));
            }
        }
        Err(Error::Io {
            context: "resolve UIKA_HOME / LOCALAPPDATA path",
            source: std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "neither UIKA_HOME nor LOCALAPPDATA is set",
            ),
        })
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        std::fs::create_dir_all(&self.home).map_err(|source| Error::Io {
            context: "create uika home directory",
            source,
        })?;
        std::fs::create_dir_all(&self.logs).map_err(|source| Error::Io {
            context: "create tachyon logs directory",
            source,
        })?;
        Ok(())
    }
}

/// Bounded FIFO/LRU-lite cache resolving `(volume_id, frn)` pairs to full paths.
#[derive(Debug, Clone)]
pub struct FrnCache {
    capacity: usize,
    entries: HashMap<(i64, i64), String>,
    order: VecDeque<(i64, i64)>,
}

impl Default for FrnCache {
    fn default() -> Self {
        Self::new(FRN_CACHE_CAP)
    }
}

impl FrnCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, volume_id: i64, frn: i64) -> Option<&str> {
        self.entries.get(&(volume_id, frn)).map(String::as_str)
    }

    pub fn insert(&mut self, volume_id: i64, frn: i64, path: String) {
        let key = (volume_id, frn);
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.entries.entry(key) {
            e.insert(path);
            return;
        }
        while self.entries.len() >= self.capacity {
            if let Some(evicted) = self.order.pop_front() {
                self.entries.remove(&evicted);
            } else {
                break;
            }
        }
        self.entries.insert(key, path);
        self.order.push_back(key);
    }

    pub fn invalidate_volume(&mut self, volume_id: i64) {
        self.entries.retain(|&(v, _), _| v != volume_id);
        self.order.retain(|&(v, _)| v != volume_id);
    }
}

pub fn join_child_path(parent: &str, name: &str) -> String {
    let trimmed = parent.trim_end_matches(['\\', '/']);
    if trimmed.ends_with(':') {
        format!("{trimmed}\\{name}")
    } else if parent == "\\" || parent == "/" {
        format!("{parent}{name}")
    } else if parent.starts_with('/') && !parent.contains('\\') {
        format!("{trimmed}/{name}")
    } else {
        format!("{trimmed}\\{name}")
    }
}
