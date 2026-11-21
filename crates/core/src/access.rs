//! Result visibility for the viewing user (F09).
//!
//! The indexing service runs elevated and stores every profile's names. The palette and the CLI
//! run as the signed-in user and drop any candidate whose parent directory that user cannot list.
//! Answers are cached (4,096 entries, 60 s) so one query costs one probe per distinct directory.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::fold;

pub const CACHE_CAP: usize = 4_096;
pub const CACHE_TTL: Duration = Duration::from_secs(60);

pub trait AccessFilter {
    /// True when the current user can list `dir`.
    fn can_list(&mut self, dir: &Path) -> bool;
}

/// One uncached directory probe.
pub trait DirProbe {
    fn can_list(&self, dir: &Path) -> bool;
}

/// Portable probe: `read_dir` succeeds.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReadDirProbe;

impl DirProbe for ReadDirProbe {
    fn can_list(&self, dir: &Path) -> bool {
        std::fs::read_dir(dir).is_ok()
    }
}

/// Windows probe: opens the directory with `FILE_LIST_DIRECTORY` and backup semantics as the
/// calling (never elevated) user.
#[cfg(windows)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsProbe;

#[cfg(windows)]
impl DirProbe for WindowsProbe {
    fn can_list(&self, dir: &Path) -> bool {
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };

        let wide: Vec<u16> = dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is NUL-terminated and outlives the call; the handle is closed below.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return false;
        }
        // SAFETY: `handle` is a valid open handle.
        unsafe {
            CloseHandle(handle);
        }
        true
    }
}

#[cfg(windows)]
pub type PlatformProbe = WindowsProbe;
#[cfg(not(windows))]
pub type PlatformProbe = ReadDirProbe;

/// TTL cache in front of a [`DirProbe`].
#[derive(Debug)]
pub struct AccessCache<P: DirProbe> {
    probe: P,
    entries: HashMap<String, (bool, Instant)>,
    cap: usize,
    ttl: Duration,
}

impl<P: DirProbe> AccessCache<P> {
    pub fn new(probe: P) -> Self {
        Self::with_limits(probe, CACHE_CAP, CACHE_TTL)
    }

    pub fn with_limits(probe: P, cap: usize, ttl: Duration) -> Self {
        Self {
            probe,
            entries: HashMap::new(),
            cap: cap.max(1),
            ttl,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `can_list` with an explicit clock, for tests.
    pub fn can_list_at(&mut self, dir: &Path, now: Instant) -> bool {
        let key = fold::key(&dir.to_string_lossy());
        if let Some(&(ok, at)) = self.entries.get(&key) {
            if now.saturating_duration_since(at) < self.ttl {
                return ok;
            }
        }
        let ok = self.probe.can_list(dir);
        if self.entries.len() >= self.cap && !self.entries.contains_key(&key) {
            let ttl = self.ttl;
            self.entries
                .retain(|_, (_, at)| now.saturating_duration_since(*at) < ttl);
            if self.entries.len() >= self.cap {
                self.entries.clear();
            }
        }
        self.entries.insert(key, (ok, now));
        ok
    }
}

impl<P: DirProbe> AccessFilter for AccessCache<P> {
    fn can_list(&mut self, dir: &Path) -> bool {
        self.can_list_at(dir, Instant::now())
    }
}

/// The filter the CLI and the palette use.
pub fn platform_filter() -> AccessCache<PlatformProbe> {
    AccessCache::new(PlatformProbe::default())
}

/// Parent directory of an indexed path, accepting both separators.
pub fn parent_dir(path: &str) -> &str {
    match path.rfind(['\\', '/']) {
        Some(0) => &path[..1],
        Some(i) if path[..i].ends_with(':') => &path[..=i],
        Some(i) => &path[..i],
        None => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    struct Counting {
        calls: Rc<Cell<usize>>,
        deny: &'static str,
    }

    impl DirProbe for Counting {
        fn can_list(&self, dir: &Path) -> bool {
            self.calls.set(self.calls.get() + 1);
            !dir.to_string_lossy().contains(self.deny)
        }
    }

    #[test]
    fn caches_per_directory_until_ttl() {
        let calls = Rc::new(Cell::new(0));
        let mut c = AccessCache::new(Counting {
            calls: calls.clone(),
            deny: "secret",
        });
        let t0 = Instant::now();
        assert!(c.can_list_at(Path::new(r"C:\Users\me"), t0));
        assert!(c.can_list_at(Path::new(r"c:\users\ME"), t0 + Duration::from_secs(30)));
        assert_eq!(calls.get(), 1, "case-folded key hits the cache");
        assert!(!c.can_list_at(Path::new(r"C:\Users\secret"), t0));
        assert!(c.can_list_at(Path::new(r"C:\Users\me"), t0 + Duration::from_secs(61)));
        assert_eq!(calls.get(), 3, "entry expired after 60 s");
    }

    #[test]
    fn cache_is_bounded() {
        let calls = Rc::new(Cell::new(0));
        let mut c = AccessCache::with_limits(Counting { calls, deny: "zzz" }, 4, CACHE_TTL);
        let t0 = Instant::now();
        for i in 0..20 {
            c.can_list_at(Path::new(&format!(r"C:\d{i}")), t0);
            assert!(c.len() <= 4);
        }
    }

    #[test]
    fn read_dir_probe_matches_filesystem() {
        let mut c = AccessCache::new(ReadDirProbe);
        assert!(c.can_list(&std::env::temp_dir()));
        assert!(!c.can_list(Path::new("/definitely/not/a/real/dir/xyz")));
    }

    #[test]
    fn parent_dir_handles_roots_and_separators() {
        assert_eq!(parent_dir(r"C:\a\b.txt"), r"C:\a");
        assert_eq!(parent_dir(r"C:\b.txt"), r"C:\");
        assert_eq!(parent_dir("/a/b"), "/a");
        assert_eq!(parent_dir("/b"), "/");
        assert_eq!(parent_dir("b"), "");
    }
}
