//! Ingest exclusions (F10): the shipped default list and the user glob list.
//!
//! An excluded entry is dropped at ingest together with its whole subtree, so it is absent from
//! the index rather than hidden by the query layer.

/// Default exclude list. An entry starting with `\` is a sequence of path components that matches
/// anywhere inside the path below the walk root or volume root. Any other entry matches one
/// component name.
pub const DEFAULT: [&str; 7] = [
    "$Recycle.Bin",
    "System Volume Information",
    r"\Windows\WinSxS",
    r"\Windows\Installer",
    "node_modules",
    ".git",
    r"\AppData\Local\Temp",
];

/// Which rule excluded a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcludeMatch {
    pub pattern: String,
    pub is_default: bool,
}

/// Exclusion matcher: user globs plus (optionally) the shipped defaults.
#[derive(Debug, Clone, Default)]
pub struct Excludes {
    pub user: Vec<String>,
    pub defaults: bool,
}

impl Excludes {
    pub fn new(user: Vec<String>, defaults: bool) -> Self {
        Self { user, defaults }
    }

    /// `name` is the entry name, `full_path` the path as stored in the index and `rel_path` the
    /// path below the walk or volume root (any leading separator is ignored).
    pub fn check(&self, name: &str, full_path: &str, rel_path: &str) -> Option<ExcludeMatch> {
        if let Some(pattern) = user_match(name, full_path, &self.user) {
            return Some(ExcludeMatch {
                pattern,
                is_default: false,
            });
        }
        if self.defaults {
            if let Some(p) = default_match(rel_path) {
                return Some(ExcludeMatch {
                    pattern: p.to_string(),
                    is_default: true,
                });
            }
        }
        None
    }

    pub fn is_excluded(&self, name: &str, full_path: &str, rel_path: &str) -> bool {
        self.check(name, full_path, rel_path).is_some()
    }
}

fn user_match(name: &str, full_path: &str, excludes: &[String]) -> Option<String> {
    if excludes.is_empty() {
        return None;
    }
    let name_lower = name.to_ascii_lowercase();
    let path_lower = if full_path.contains('\\') {
        full_path.replace('\\', "/").to_ascii_lowercase()
    } else {
        full_path.to_ascii_lowercase()
    };
    for raw_pat in excludes {
        let trimmed = raw_pat.trim();
        if trimmed.is_empty() {
            continue;
        }
        let pat = if trimmed.contains('\\') {
            trimmed.replace('\\', "/").to_ascii_lowercase()
        } else {
            trimmed.to_ascii_lowercase()
        };
        if glob_match(&pat, &name_lower) || glob_match(&pat, &path_lower) {
            return Some(raw_pat.clone());
        }
    }
    None
}

/// Pre-split ASCII default patterns paired with their canonical label from [`DEFAULT`].
const DEFAULT_SINGLE: [(&str, &str); 4] = [
    ("$Recycle.Bin", "$recycle.bin"),
    ("System Volume Information", "system volume information"),
    ("node_modules", "node_modules"),
    (".git", ".git"),
];

const DEFAULT_MULTI: [(&str, &[&str]); 3] = [
    (r"\Windows\WinSxS", &["windows", "winsxs"]),
    (r"\Windows\Installer", &["windows", "installer"]),
    (r"\AppData\Local\Temp", &["appdata", "local", "temp"]),
];

/// Returns the default pattern that matches `rel_path`, if any.
pub fn default_match(rel_path: &str) -> Option<&'static str> {
    // Check single-component defaults and multi-component sequences in one zero-allocation pass.
    // All DEFAULT patterns are pure ASCII, so `eq_ignore_ascii_case` matches exact NFC folded form
    // (no non-ASCII code point folds to an ASCII letter or punctuation).
    let mut prev2: Option<&str> = None;
    let mut prev1: Option<&str> = None;
    let mut multi_hit: Option<&'static str> = None;

    for comp in rel_path.split(['\\', '/']).filter(|c| !c.is_empty()) {
        for &(pat, needle) in &DEFAULT_SINGLE {
            if comp.eq_ignore_ascii_case(needle) {
                return Some(pat);
            }
        }
        if multi_hit.is_none() {
            for &(pat, seq) in &DEFAULT_MULTI {
                let matched = match seq {
                    [a, b] => {
                        comp.eq_ignore_ascii_case(b)
                            && prev1.is_some_and(|p| p.eq_ignore_ascii_case(a))
                    }
                    [a, b, c] => {
                        comp.eq_ignore_ascii_case(c)
                            && prev1.is_some_and(|p| p.eq_ignore_ascii_case(b))
                            && prev2.is_some_and(|p| p.eq_ignore_ascii_case(a))
                    }
                    _ => false,
                };
                if matched {
                    multi_hit = Some(pat);
                    break;
                }
            }
        }
        prev2 = prev1;
        prev1 = Some(comp);
    }
    multi_hit
}

/// `*` and `?` glob over chars, with a zero-allocation byte fast path for ASCII.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        return glob_match_slice(pattern.as_bytes(), text.as_bytes(), b'*', b'?');
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_slice(&p, &t, '*', '?')
}

fn glob_match_slice<T: Copy + PartialEq>(p: &[T], t: &[T], star: T, qmark: T) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == qmark || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == star {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == star {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_defaults_match_any_component() {
        assert_eq!(
            default_match(r"\proj\node_modules\x\y.js"),
            Some("node_modules")
        );
        assert_eq!(default_match(r"\repo\.GIT\config"), Some(".git"));
        assert_eq!(default_match(r"\$recycle.bin\S-1\a"), Some("$Recycle.Bin"));
        assert_eq!(default_match(r"\proj\src\main.rs"), None);
    }

    #[test]
    fn path_defaults_match_component_sequences() {
        assert_eq!(
            default_match(r"\Windows\WinSxS\amd64_x"),
            Some(r"\Windows\WinSxS")
        );
        assert_eq!(
            default_match(r"\Users\me\AppData\Local\Temp\a.tmp"),
            Some(r"\AppData\Local\Temp")
        );
        assert_eq!(default_match(r"\Users\me\AppData\Local\Programs"), None);
        assert_eq!(default_match(r"\WinSxS\x"), None);
    }

    #[test]
    fn user_globs_and_defaults_report_their_source() {
        let ex = Excludes::new(vec!["*.tmp".to_string()], true);
        let m = ex.check("a.tmp", r"C:\x\a.tmp", r"\x\a.tmp").unwrap();
        assert!(!m.is_default);
        assert_eq!(m.pattern, "*.tmp");
        let m = ex.check(".git", r"C:\x\.git", r"\x\.git").unwrap();
        assert!(m.is_default);
        assert!(ex.check("a.rs", r"C:\x\a.rs", r"\x\a.rs").is_none());
    }

    #[test]
    fn defaults_can_be_turned_off() {
        let ex = Excludes::new(Vec::new(), false);
        assert!(!ex.is_excluded("node_modules", "C:/node_modules", "/node_modules"));
    }
}
