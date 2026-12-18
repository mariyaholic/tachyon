//! Tachyon privileged indexer library: USN journal, walk fallback, and service host.

pub mod busy;
pub mod initial;
pub mod migrate;
pub mod service;
pub mod stat_pass;
pub mod supervisor;
pub mod usn;
pub mod usn_live;
pub mod volumes;
pub mod walk;

/// Current UTC Unix timestamp in seconds using `std::time::SystemTime`.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
