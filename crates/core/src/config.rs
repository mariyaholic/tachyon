//! Minimal configuration loader for Tachyon (`tachyon.toml`).

use std::path::Path;

use crate::exit::{Error, Result};

#[derive(Debug, Clone)]
pub struct Config {
    pub excludes: Vec<String>,
    pub hotkey: String,
    pub busy_timeout_ms: u64,
    pub follow_links: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            excludes: Vec::new(),
            hotkey: "Alt+Space".to_string(),
            busy_timeout_ms: 2_000,
            follow_links: false,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let mut cfg = Self::default();
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Ok(cfg);
        };
        for line in raw.lines() {
            let trimmed = line.split('#').next().unwrap_or("").trim();
            if trimmed.is_empty() || trimmed.starts_with('[') {
                continue;
            }
            let Some((key, val)) = trimmed.split_once('=') else {
                return Err(Error::Cli(format!("invalid config line: {trimmed}")));
            };
            let k = key.trim();
            let v = val.trim();
            match k {
                "hotkey" => cfg.hotkey = unquote(v),
                "busy_timeout_ms" => {
                    cfg.busy_timeout_ms = v
                        .parse::<u64>()
                        .map_err(|_| Error::Cli(format!("invalid busy_timeout_ms: {v}")))?;
                }
                "follow_links" => {
                    cfg.follow_links = v
                        .parse::<bool>()
                        .map_err(|_| Error::Cli(format!("invalid follow_links: {v}")))?;
                }
                "excludes" => {
                    let inner = v.trim_start_matches('[').trim_end_matches(']');
                    cfg.excludes = inner
                        .split(',')
                        .map(unquote)
                        .filter(|s| !s.is_empty())
                        .collect();
                }
                _ => {}
            }
        }
        Ok(cfg)
    }
}

fn unquote(raw: &str) -> String {
    raw.trim().trim_matches('"').trim_matches('\'').to_string()
}
