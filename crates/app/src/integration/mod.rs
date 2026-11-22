//! Optional Windows integrations: Explorer context menu, Default Apps URI handler, and the
//! opt-in `Win+S` / `Win+F` keyboard hook.

pub mod context_menu;
pub mod default_app;
pub mod win_hook;

use std::path::Path;

use serde::{Deserialize, Serialize};
use tachyon_core::config::Config;
use tachyon_core::exit::{Error, Result};

pub const LAUNCH_HANDOFF_FILE: &str = "tachyon-launch.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationTarget {
    ContextMenu,
    DefaultApp,
    WinSearch,
}

impl IntegrationTarget {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "context-menu" | "context_menu" => Some(Self::ContextMenu),
            "default-app" | "default_app" => Some(Self::DefaultApp),
            "win-search" | "win_search" => Some(Self::WinSearch),
            _ => None,
        }
    }

    pub fn config_key(self) -> &'static str {
        match self {
            Self::ContextMenu => "context_menu",
            Self::DefaultApp => "default_app",
            Self::WinSearch => "intercept_win_search",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ContextMenu => "context-menu",
            Self::DefaultApp => "default-app",
            Self::WinSearch => "win-search",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationAction {
    Enable,
    Disable,
    Status,
}

impl IntegrationAction {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "enable" => Some(Self::Enable),
            "disable" => Some(Self::Disable),
            "status" => Some(Self::Status),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchHandoff {
    pub scope: Option<String>,
    pub query: Option<String>,
}

impl LaunchHandoff {
    pub fn is_empty(&self) -> bool {
        self.scope.is_none() && self.query.is_none()
    }
}

pub fn handoff_path(home: &Path) -> std::path::PathBuf {
    home.join(LAUNCH_HANDOFF_FILE)
}

pub fn write_launch_handoff(home: &Path, handoff: &LaunchHandoff) -> Result<()> {
    let path = handoff_path(home);
    if handoff.is_empty() {
        match std::fs::remove_file(&path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(source) => {
                return Err(Error::Io {
                    context: "remove stale launch handoff",
                    source,
                });
            }
        }
    }
    let json = serde_json::to_string(handoff).map_err(|e| Error::Io {
        context: "serialize launch handoff",
        source: std::io::Error::other(e.to_string()),
    })?;
    let tmp = home.join(format!("{LAUNCH_HANDOFF_FILE}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, json).map_err(|source| Error::Io {
        context: "write temporary launch handoff",
        source,
    })?;
    std::fs::rename(&tmp, &path).map_err(|source| Error::Io {
        context: "rename launch handoff",
        source,
    })
}

pub fn take_launch_handoff(home: &Path) -> Option<LaunchHandoff> {
    let path = handoff_path(home);
    let raw = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    serde_json::from_str(&raw).ok()
}

pub fn run_command(
    config_path: &Path,
    cfg: &Config,
    target: IntegrationTarget,
    action: IntegrationAction,
) -> Result<String> {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "tachyon.exe".to_string());

    match action {
        IntegrationAction::Enable => {
            match target {
                IntegrationTarget::ContextMenu => context_menu::apply(&exe)?,
                IntegrationTarget::DefaultApp => default_app::apply(&exe)?,
                IntegrationTarget::WinSearch => {
                    if !win_hook::is_supported() {
                        return Err(Error::Unsupported(
                            "Win+S keyboard hook requires Windows".to_string(),
                        ));
                    }
                }
            }
            tachyon_core::config::write_bool_key(config_path, target.config_key(), true)?;
            Ok(format!("{} enabled", target.label()))
        }
        IntegrationAction::Disable => {
            match target {
                IntegrationTarget::ContextMenu => context_menu::remove()?,
                IntegrationTarget::DefaultApp => default_app::remove()?,
                IntegrationTarget::WinSearch => {
                    if !win_hook::is_supported() {
                        return Err(Error::Unsupported(
                            "Win+S keyboard hook requires Windows".to_string(),
                        ));
                    }
                }
            }
            if config_path.exists() {
                tachyon_core::config::write_bool_key(config_path, target.config_key(), false)?;
            }
            Ok(format!("{} disabled", target.label()))
        }
        IntegrationAction::Status => {
            let configured = match target {
                IntegrationTarget::ContextMenu => cfg.context_menu,
                IntegrationTarget::DefaultApp => cfg.default_app,
                IntegrationTarget::WinSearch => cfg.intercept_win_search,
            };
            let state = match target {
                IntegrationTarget::ContextMenu => {
                    if cfg!(windows) {
                        if context_menu::is_enabled()? {
                            "enabled"
                        } else {
                            "disabled"
                        }
                    } else if configured {
                        "enabled in config"
                    } else {
                        "disabled"
                    }
                }
                IntegrationTarget::DefaultApp => {
                    if cfg!(windows) {
                        if default_app::is_enabled()? {
                            "enabled"
                        } else {
                            "disabled"
                        }
                    } else if configured {
                        "enabled in config"
                    } else {
                        "disabled"
                    }
                }
                IntegrationTarget::WinSearch => {
                    if configured {
                        "enabled"
                    } else {
                        "disabled"
                    }
                }
            };
            Ok(format!("{} {}", target.label(), state))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_and_action_parse() {
        assert_eq!(
            IntegrationTarget::parse("context-menu"),
            Some(IntegrationTarget::ContextMenu)
        );
        assert_eq!(
            IntegrationTarget::parse("default-app"),
            Some(IntegrationTarget::DefaultApp)
        );
        assert_eq!(
            IntegrationTarget::parse("win-search"),
            Some(IntegrationTarget::WinSearch)
        );
        assert_eq!(IntegrationTarget::parse("unknown"), None);
        assert_eq!(
            IntegrationAction::parse("Enable"),
            Some(IntegrationAction::Enable)
        );
        assert_eq!(IntegrationAction::parse("nope"), None);
    }

    #[test]
    fn launch_handoff_round_trips_and_deletes_file() {
        let dir = std::env::temp_dir().join(format!("tachyon-handoff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shared_tmp = dir.join(format!("{LAUNCH_HANDOFF_FILE}.tmp"));
        std::fs::write(&shared_tmp, "untouched").unwrap();

        let h = LaunchHandoff {
            scope: Some(r"C:\Users\maria".to_string()),
            query: Some("notes".to_string()),
        };
        write_launch_handoff(&dir, &h).unwrap();
        assert!(handoff_path(&dir).exists());

        let taken = take_launch_handoff(&dir).unwrap();
        assert_eq!(taken, h);
        assert!(!handoff_path(&dir).exists());
        assert!(take_launch_handoff(&dir).is_none());

        // Writing an empty handoff removes any stale file on disk.
        write_launch_handoff(&dir, &h).unwrap();
        assert!(handoff_path(&dir).exists());
        write_launch_handoff(&dir, &LaunchHandoff::default()).unwrap();
        assert!(!handoff_path(&dir).exists());
        assert_eq!(std::fs::read_to_string(shared_tmp).unwrap(), "untouched");
        assert!(!dir
            .join(format!("{LAUNCH_HANDOFF_FILE}.{}.tmp", std::process::id()))
            .exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
