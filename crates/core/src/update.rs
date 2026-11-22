//! Pure update-check state machine, SemVer comparison, and release redirect validation.
//!
//! No network I/O lives here; the Windows WinHTTP caller sits in `tachyon` (`update_check.rs`).

use std::fmt;

/// Release tag prefix accepted from `https://github.com/mariyaholic/tachyon/releases/latest`.
pub const RELEASE_TAG_PREFIX: &str = "https://github.com/mariyaholic/tachyon/releases/tag/";
pub const LATEST_RELEASE_URL: &str = "https://github.com/mariyaholic/tachyon/releases/latest";

/// Seven days in seconds.
pub const WEEKLY_INTERVAL_SECS: i64 = 7 * 24 * 60 * 60;
/// Twenty-four hours in seconds (cooldown after a transient network error).
pub const ERROR_BACKOFF_SECS: i64 = 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateCheckMode {
    #[default]
    Off,
    Weekly,
}

impl UpdateCheckMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Weekly => "weekly",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "weekly" => Some(Self::Weekly),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Parses `"0.2.0"` or `"v0.2.0"`. Pre-release/build suffixes are rejected so draft or
    /// pre-release tags never trigger stable update notices.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let rest = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        let mut parts = rest.split('.');
        let major = parse_component(parts.next()?)?;
        let minor = parse_component(parts.next()?)?;
        let patch = parse_component(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

fn parse_component(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Validates a redirect `Location` from GitHub Releases and extracts `(version, canonical_url)`.
///
/// Enforces the exact `https://github.com/mariyaholic/tachyon/releases/tag/` prefix so open
/// redirects or spoofed hosts are never surfaced to the user.
pub fn parse_release_tag_from_location(location: &str) -> Option<(SemVer, String)> {
    let trimmed = location.trim();
    let tail = trimmed.strip_prefix(RELEASE_TAG_PREFIX)?;
    let tag = tail.split(['?', '#']).next()?.trim_end_matches('/');
    let version = SemVer::parse(tag)?;
    let canonical = format!("{RELEASE_TAG_PREFIX}v{version}");
    Some((version, canonical))
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateState {
    pub last_checked_at: Option<i64>,
    pub latest_version: Option<String>,
    pub release_url: Option<String>,
    pub dismissed_version: Option<String>,
    pub backoff_until: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: SemVer,
    pub release_url: String,
}

/// Returns `true` when an automatic check should run at `now` (Unix seconds).
pub fn should_auto_check(mode: UpdateCheckMode, state: &UpdateState, now: i64) -> bool {
    if mode == UpdateCheckMode::Off {
        return false;
    }
    if let Some(until) = state.backoff_until {
        if now < until && until <= now.saturating_add(ERROR_BACKOFF_SECS) {
            return false;
        }
    }
    match state.last_checked_at {
        None => true,
        Some(last) => {
            if last > now.saturating_add(300) {
                true
            } else {
                now.saturating_sub(last) >= WEEKLY_INTERVAL_SECS
            }
        }
    }
}

/// Returns `Some(AvailableUpdate)` only when `latest_version > current` and no version `>= latest`
/// has been dismissed.
pub fn available_update(current: SemVer, state: &UpdateState) -> Option<AvailableUpdate> {
    let latest_raw = state.latest_version.as_deref()?;
    let latest = SemVer::parse(latest_raw)?;
    if latest <= current {
        return None;
    }
    if let Some(dismissed_raw) = state.dismissed_version.as_deref() {
        if let Some(dismissed) = SemVer::parse(dismissed_raw) {
            if dismissed >= latest {
                return None;
            }
        }
    }
    let release_url = state
        .release_url
        .clone()
        .filter(|u| u.starts_with(RELEASE_TAG_PREFIX))
        .unwrap_or_else(|| format!("{RELEASE_TAG_PREFIX}v{latest}"));
    Some(AvailableUpdate {
        version: latest,
        release_url,
    })
}

/// Returns the `SemVer` compiled into this workspace.
pub fn current_version() -> SemVer {
    SemVer::parse(env!("CARGO_PKG_VERSION")).unwrap_or(SemVer::new(0, 1, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parses_and_orders() {
        assert_eq!(SemVer::parse("0.1.0"), Some(SemVer::new(0, 1, 0)));
        assert_eq!(SemVer::parse("v1.2.3"), Some(SemVer::new(1, 2, 3)));
        assert_eq!(SemVer::parse(" V2.10.0 "), Some(SemVer::new(2, 10, 0)));
        assert!(SemVer::parse("0.2.0-rc1").is_none());
        assert!(SemVer::parse("0.2").is_none());
        assert!(SemVer::parse("0.2.0.1").is_none());
        assert!(SemVer::parse("abc").is_none());

        let a = SemVer::new(0, 1, 9);
        let b = SemVer::new(0, 2, 0);
        let c = SemVer::new(1, 0, 0);
        assert!(a < b && b < c);
        assert_eq!(b.to_string(), "0.2.0");
    }

    #[test]
    fn location_parser_validates_prefix_and_tag() {
        let ok = parse_release_tag_from_location(
            "https://github.com/mariyaholic/tachyon/releases/tag/v0.2.1",
        );
        assert_eq!(
            ok,
            Some((
                SemVer::new(0, 2, 1),
                "https://github.com/mariyaholic/tachyon/releases/tag/v0.2.1".to_string()
            ))
        );

        let with_query = parse_release_tag_from_location(
            "https://github.com/mariyaholic/tachyon/releases/tag/0.3.0/?ref=1",
        );
        assert_eq!(
            with_query,
            Some((
                SemVer::new(0, 3, 0),
                "https://github.com/mariyaholic/tachyon/releases/tag/v0.3.0".to_string()
            ))
        );

        assert!(parse_release_tag_from_location(
            "https://evil.example/mariyaholic/tachyon/releases/tag/v0.2.0"
        )
        .is_none());
        assert!(parse_release_tag_from_location(
            "http://github.com/mariyaholic/tachyon/releases/tag/v0.2.0"
        )
        .is_none());
        assert!(parse_release_tag_from_location(
            "https://github.com/mariyaholic/tachyon/releases/tag/v0.2.0-beta.1"
        )
        .is_none());
    }

    #[test]
    fn should_auto_check_honours_off_backoff_and_weekly_interval() {
        let mut st = UpdateState::default();
        assert!(!should_auto_check(UpdateCheckMode::Off, &st, 1_000_000));
        assert!(should_auto_check(UpdateCheckMode::Weekly, &st, 1_000_000));

        st.backoff_until = Some(1_000_000 + ERROR_BACKOFF_SECS);
        assert!(!should_auto_check(UpdateCheckMode::Weekly, &st, 1_000_000));
        assert!(should_auto_check(
            UpdateCheckMode::Weekly,
            &st,
            1_000_000 + ERROR_BACKOFF_SECS
        ));

        // Corrupt or far-future backoff beyond ERROR_BACKOFF_SECS is treated as expired.
        st.backoff_until = Some(1_000_000 + ERROR_BACKOFF_SECS + 1);
        assert!(should_auto_check(UpdateCheckMode::Weekly, &st, 1_000_000));

        st.backoff_until = None;
        st.last_checked_at = Some(1_000_000);
        assert!(!should_auto_check(
            UpdateCheckMode::Weekly,
            &st,
            1_000_000 + WEEKLY_INTERVAL_SECS - 1
        ));
        assert!(should_auto_check(
            UpdateCheckMode::Weekly,
            &st,
            1_000_000 + WEEKLY_INTERVAL_SECS
        ));

        // Backward clock jump: slight skew (<= 300 s) stays throttled; larger jump checks again.
        assert!(!should_auto_check(
            UpdateCheckMode::Weekly,
            &st,
            1_000_000 - 300
        ));
        assert!(should_auto_check(
            UpdateCheckMode::Weekly,
            &st,
            1_000_000 - 301
        ));
    }

    #[test]
    fn available_update_compares_versions_and_respects_dismissed() {
        let current = SemVer::new(0, 1, 0);
        let mut st = UpdateState {
            last_checked_at: Some(100),
            latest_version: Some("0.1.0".to_string()),
            release_url: Some(
                "https://github.com/mariyaholic/tachyon/releases/tag/v0.1.0".to_string(),
            ),
            dismissed_version: None,
            backoff_until: None,
        };
        assert!(available_update(current, &st).is_none());

        st.latest_version = Some("0.2.0".to_string());
        st.release_url =
            Some("https://github.com/mariyaholic/tachyon/releases/tag/v0.2.0".to_string());
        let avail = available_update(current, &st).unwrap();
        assert_eq!(avail.version, SemVer::new(0, 2, 0));

        st.dismissed_version = Some("v0.2.0".to_string());
        assert!(available_update(current, &st).is_none());

        st.latest_version = Some("0.2.1".to_string());
        st.release_url = None;
        let newer = available_update(current, &st).unwrap();
        assert_eq!(newer.version, SemVer::new(0, 2, 1));
        assert_eq!(
            newer.release_url,
            "https://github.com/mariyaholic/tachyon/releases/tag/v0.2.1"
        );

        // Dismissed newer version also suppresses an older cached latest (e.g., release yanked).
        st.dismissed_version = Some("0.3.0".to_string());
        st.latest_version = Some("0.2.1".to_string());
        assert!(available_update(current, &st).is_none());
    }
}
