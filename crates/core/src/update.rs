//! Update scheduling, version comparison, and release asset verification.

use std::collections::HashMap;
use std::fmt::{self, Write};

/// Release tag prefix accepted from `https://github.com/mariyaholic/tachyon/releases/latest`.
pub const RELEASE_TAG_PREFIX: &str = "https://github.com/mariyaholic/tachyon/releases/tag/";
pub const LATEST_RELEASE_URL: &str = "https://github.com/mariyaholic/tachyon/releases/latest";

pub const DAILY_INTERVAL_SECS: i64 = 24 * 60 * 60;
pub const DAILY_ERROR_BACKOFF_SECS: i64 = 60 * 60;
pub const WEEKLY_INTERVAL_SECS: i64 = 7 * 24 * 60 * 60;
pub const ERROR_BACKOFF_SECS: i64 = 24 * 60 * 60;
pub const MAX_INSTALLER_BYTES: usize = 50 * 1024 * 1024;
pub const MAX_SUMS_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateCheckMode {
    #[default]
    Off,
    Daily,
    Weekly,
}

impl UpdateCheckMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Daily => "daily",
            Self::Weekly => "weekly",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "daily" => Some(Self::Daily),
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

pub fn installer_asset_name(version: SemVer) -> String {
    format!("tachyon-{version}-windows-x64-setup.exe")
}

pub fn installer_download_url(version: SemVer) -> String {
    format!(
        "https://github.com/mariyaholic/tachyon/releases/download/v{version}/{}",
        installer_asset_name(version)
    )
}

pub fn checksums_download_url(version: SemVer) -> String {
    format!("https://github.com/mariyaholic/tachyon/releases/download/v{version}/SHA256SUMS.txt")
}

pub fn is_allowed_download_host(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https")
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    [
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
    ]
    .iter()
    .any(|allowed| host.eq_ignore_ascii_case(allowed))
}

/// Reads UTF-8 checksums in the format produced by `sha256sum`.
pub fn parse_sha256sums(bytes: &[u8]) -> HashMap<String, String> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    bytes
        .split(|&byte| byte == b'\n')
        .filter_map(|line| {
            let line = std::str::from_utf8(line).ok()?;
            let line = line.strip_suffix('\r').unwrap_or(line);
            let (hash, rest) = line.split_at_checked(64)?;
            let filename = rest
                .strip_prefix("  ")
                .or_else(|| rest.strip_prefix(" *"))?;
            if filename.is_empty() || !is_sha256_hex(hash) {
                return None;
            }
            Some((filename.to_owned(), hash.to_ascii_lowercase()))
        })
        .collect()
}

pub fn verify_sha256(
    sums: &HashMap<String, String>,
    filename: &str,
    actual_hex: &str,
) -> std::result::Result<(), String> {
    let expected = sums
        .get(filename)
        .ok_or_else(|| format!("SHA256SUMS.txt has no checksum for {filename}"))?;
    if is_sha256_hex(actual_hex) && expected.eq_ignore_ascii_case(actual_hex) {
        Ok(())
    } else {
        Err(format!("SHA-256 checksum mismatch for {filename}"))
    }
}

fn is_sha256_hex(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateInstallPhase {
    #[default]
    Idle,
    Downloading,
    Verifying,
    Installing,
    Error(String),
}

/// Computes a SHA-256 digest from successive chunks using FIPS 180-4.
pub struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    block_len: usize,
    bit_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub const fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            block: [0; 64],
            block_len: 0,
            bit_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.bit_len = self
            .bit_len
            .wrapping_add((data.len() as u64).wrapping_mul(8));

        if self.block_len != 0 {
            let copied = data.len().min(self.block.len() - self.block_len);
            self.block[self.block_len..self.block_len + copied].copy_from_slice(&data[..copied]);
            self.block_len += copied;
            if self.block_len < self.block.len() {
                return;
            }
            compress_sha256(&mut self.state, &self.block);
            data = &data[copied..];
        }

        let (blocks, tail) = data.as_chunks::<64>();
        for block in blocks {
            compress_sha256(&mut self.state, block);
        }
        self.block[..tail.len()].copy_from_slice(tail);
        self.block_len = tail.len();
    }

    pub fn finalize(mut self) -> [u8; 32] {
        self.block[self.block_len] = 0x80;
        self.block[self.block_len + 1..].fill(0);
        if self.block_len >= 56 {
            compress_sha256(&mut self.state, &self.block);
            self.block.fill(0);
        }
        self.block[56..].copy_from_slice(&self.bit_len.to_be_bytes());
        compress_sha256(&mut self.state, &self.block);

        let mut digest = [0; 32];
        let (parts, _) = digest.as_chunks_mut::<4>();
        for (bytes, word) in parts.iter_mut().zip(self.state) {
            *bytes = word.to_be_bytes();
        }
        digest
    }

    pub fn finalize_hex(self) -> String {
        let mut hex = String::with_capacity(64);
        for byte in self.finalize() {
            write!(hex, "{byte:02x}").unwrap();
        }
        hex
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut sha256 = Sha256::new();
    sha256.update(data);
    sha256.finalize_hex()
}

fn compress_sha256(state: &mut [u32; 8], block: &[u8; 64]) {
    const ROUND_CONSTANTS: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut words = [0u32; 64];
    let (parts, _) = block.as_chunks::<4>();
    for (word, bytes) in words.iter_mut().zip(parts) {
        *word = u32::from_be_bytes(*bytes);
    }
    for i in 16..64 {
        let x = words[i - 15];
        let y = words[i - 2];
        let sigma0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
        let sigma1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
        words[i] = words[i - 16]
            .wrapping_add(sigma0)
            .wrapping_add(words[i - 7])
            .wrapping_add(sigma1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for (constant, word) in ROUND_CONSTANTS.into_iter().zip(words) {
        let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choose = (e & f) ^ (!e & g);
        let temp1 = h
            .wrapping_add(sum1)
            .wrapping_add(choose)
            .wrapping_add(constant)
            .wrapping_add(word);
        let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = sum0.wrapping_add(majority);

        [a, b, c, d, e, f, g, h] = [
            temp1.wrapping_add(temp2),
            a,
            b,
            c,
            d.wrapping_add(temp1),
            e,
            f,
            g,
        ];
    }
    for (word, working) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *word = word.wrapping_add(working);
    }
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
    let (interval, backoff) = match mode {
        UpdateCheckMode::Off => return false,
        UpdateCheckMode::Daily => (DAILY_INTERVAL_SECS, DAILY_ERROR_BACKOFF_SECS),
        UpdateCheckMode::Weekly => (WEEKLY_INTERVAL_SECS, ERROR_BACKOFF_SECS),
    };
    if let Some(until) = state.backoff_until {
        if now < until && until <= now.saturating_add(backoff) {
            return false;
        }
    }
    match state.last_checked_at {
        None => true,
        Some(last) => {
            if last > now.saturating_add(300) {
                true
            } else {
                now.saturating_sub(last) >= interval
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
    fn update_check_mode_parses_and_round_trips() {
        for (mode, value) in [
            (UpdateCheckMode::Off, "off"),
            (UpdateCheckMode::Daily, "daily"),
            (UpdateCheckMode::Weekly, "weekly"),
        ] {
            assert_eq!(mode.as_str(), value);
            assert_eq!(UpdateCheckMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(
            UpdateCheckMode::parse(" DAILY "),
            Some(UpdateCheckMode::Daily)
        );
        assert_eq!(UpdateCheckMode::parse("hourly"), None);
        assert_eq!(UpdateCheckMode::default(), UpdateCheckMode::Off);
    }

    #[test]
    fn should_auto_check_honours_each_interval_and_backoff() {
        let now = 1_000_000;
        assert!(!should_auto_check(
            UpdateCheckMode::Off,
            &UpdateState::default(),
            now
        ));
        for (mode, interval, backoff) in [
            (UpdateCheckMode::Daily, 86_400, 3_600),
            (UpdateCheckMode::Weekly, 604_800, 86_400),
        ] {
            let mut state = UpdateState::default();
            assert!(should_auto_check(mode, &state, now));

            state.backoff_until = Some(now + backoff);
            assert!(!should_auto_check(mode, &state, now));
            assert!(!should_auto_check(mode, &state, now + backoff - 1));
            assert!(should_auto_check(mode, &state, now + backoff));

            state.backoff_until = Some(now + backoff + 1);
            assert!(should_auto_check(mode, &state, now));

            state.last_checked_at = Some(now - interval);
            state.backoff_until = Some(now + backoff);
            assert!(!should_auto_check(mode, &state, now));
            assert!(should_auto_check(mode, &state, now + backoff));

            state.backoff_until = None;
            state.last_checked_at = Some(now);
            assert!(!should_auto_check(mode, &state, now + interval - 1));
            assert!(should_auto_check(mode, &state, now + interval));
            assert!(!should_auto_check(mode, &state, now - 300));
            assert!(should_auto_check(mode, &state, now - 301));
        }
    }

    #[test]
    fn asset_locations_match_release_names() {
        let version = SemVer::new(1, 2, 30);
        assert_eq!(
            installer_asset_name(version),
            "tachyon-1.2.30-windows-x64-setup.exe"
        );
        assert_eq!(
            installer_download_url(version),
            "https://github.com/mariyaholic/tachyon/releases/download/v1.2.30/tachyon-1.2.30-windows-x64-setup.exe"
        );
        assert_eq!(
            checksums_download_url(version),
            "https://github.com/mariyaholic/tachyon/releases/download/v1.2.30/SHA256SUMS.txt"
        );
        assert!(is_allowed_download_host(&installer_download_url(version)));
        assert!(is_allowed_download_host(&checksums_download_url(version)));
    }

    #[test]
    fn download_urls_require_an_allowed_https_authority() {
        for url in [
            "https://github.com",
            "https://objects.githubusercontent.com/object",
            "https://release-assets.githubusercontent.com/object?signature=abc%2Fdef",
            "HTTPS://GITHUB.COM:443/asset",
            "https://github.com?asset",
        ] {
            assert!(is_allowed_download_host(url), "{url}");
        }
        for url in [
            "",
            "//github.com",
            "http://github.com/asset",
            "https:///github.com",
            "https://github.com.example/asset",
            "https://www.github.com/asset",
            "https://github.com./asset",
            "https://github.com:/asset",
            "https://github.com:80/asset",
            "https://github.com:443:443/asset",
            "https://user:password@github.com/asset",
            "https://@github.com/asset",
            "https://github.com@evil.example/asset",
            "https://github%2ecom/asset",
            "https://github.com\\@evil.example/asset",
            "https://github.com/\0",
            "https://github.com\n/asset",
            "https://github.com /asset",
        ] {
            assert!(!is_allowed_download_host(url), "{url:?}");
        }
    }

    #[test]
    fn checksum_parser_reads_bom_and_both_file_modes() {
        let hash = sha256_hex(b"abc");
        let upper = hash.to_ascii_uppercase();
        let file = format!(
            "\u{feff}{upper}  installer.exe\r\n{hash} *file with spaces.zip\n\
             {hash}   leading space.exe\n{upper}  unicode-æ.exe"
        );
        let sums = parse_sha256sums(file.as_bytes());
        assert_eq!(sums.len(), 4);
        for filename in [
            "installer.exe",
            "file with spaces.zip",
            " leading space.exe",
            "unicode-æ.exe",
        ] {
            assert_eq!(sums[filename], hash);
        }
    }

    #[test]
    fn checksum_parser_skips_malformed_lines() {
        let hash = sha256_hex(b"abc");
        let mut input = format!(
            "\n{}  short\n{hash}0  long\n{}g  wrong-digit\n{hash} single-space\n\
             {hash}\ttab\n{hash}  \n{}  non-ascii-hash\n{hash}  valid\n",
            &hash[..63],
            &hash[..63],
            "é".repeat(33),
        )
        .into_bytes();
        input.extend_from_slice(hash.as_bytes());
        input.extend_from_slice(b"  \xff.exe");
        assert_eq!(
            parse_sha256sums(&input),
            HashMap::from([("valid".into(), hash)])
        );
        assert!(parse_sha256sums(b"").is_empty());
    }

    #[test]
    fn checksum_verification_requires_an_exact_filename_and_valid_digest() {
        let filename = "installer.exe";
        let hash = sha256_hex(b"abc");
        let sums = HashMap::from([(filename.into(), hash.to_ascii_uppercase())]);
        assert_eq!(verify_sha256(&sums, filename, &hash), Ok(()));
        assert!(verify_sha256(&sums, "Installer.exe", &hash)
            .unwrap_err()
            .contains("no checksum"));
        assert!(verify_sha256(&sums, filename, &sha256_hex(b""))
            .unwrap_err()
            .contains("mismatch"));
        let invalid = HashMap::from([(filename.into(), "g".repeat(64))]);
        assert!(verify_sha256(&invalid, filename, &invalid[filename]).is_err());
    }

    #[test]
    fn sha256_matches_nist_short_and_multi_block_vectors() {
        for (bytes, expected) in [
            (
                &b""[..],
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                &b"abc"[..],
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                &b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"[..],
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
        ] {
            assert_eq!(sha256_hex(bytes), expected);
            let mut sha256 = Sha256::default();
            for byte in bytes {
                sha256.update(std::slice::from_ref(byte));
                sha256.update(&[]);
            }
            assert_eq!(sha256.finalize_hex(), expected);
        }
    }

    #[test]
    fn sha256_streams_the_nist_million_byte_vector() {
        let chunk = [b'a'; 1_000];
        let mut sha256 = Sha256::new();
        for _ in 0..1_000 {
            sha256.update(&chunk);
        }
        assert_eq!(
            sha256.finalize_hex(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn install_phase_starts_idle_and_retains_error_message() {
        assert_eq!(UpdateInstallPhase::default(), UpdateInstallPhase::Idle);
        let error = UpdateInstallPhase::Error("checksum mismatch".into());
        assert_eq!(error.clone(), error);
        assert_ne!(error, UpdateInstallPhase::Installing);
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
