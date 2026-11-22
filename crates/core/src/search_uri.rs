//! Parse `search-ms:` and `tachyon:` search URIs into an initial query and folder scope.

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedSearchUri {
    pub query: Option<String>,
    pub scope: Option<String>,
}

pub fn parse(raw: &str) -> Option<ParsedSearchUri> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }

    let (scheme, rest) = if let Some(r) = strip_prefix_ignore_ascii_case(raw, "search-ms:") {
        ("search-ms", r)
    } else if let Some(r) = strip_prefix_ignore_ascii_case(raw, "tachyon://") {
        ("tachyon", r)
    } else {
        let r = strip_prefix_ignore_ascii_case(raw, "tachyon:")?;
        ("tachyon", r)
    };

    let rest = if scheme == "tachyon" {
        if let Some(r) = strip_prefix_ignore_ascii_case(rest, "search?") {
            r
        } else if let Some(r) = strip_prefix_ignore_ascii_case(rest, "search/?") {
            r
        } else if let Some(r) = strip_prefix_ignore_ascii_case(rest, "search") {
            if r.is_empty() || r.starts_with('/') {
                r.trim_start_matches('/')
            } else {
                rest
            }
        } else {
            rest.strip_prefix('?').unwrap_or(rest)
        }
    } else {
        rest.strip_prefix('?').unwrap_or(rest)
    };

    let mut query_parts = Vec::new();
    let mut scope: Option<String> = None;

    for part in rest.split(['&', ';']) {
        if part.is_empty() {
            continue;
        }
        let Some((key, val_raw)) = part.split_once('=') else {
            continue;
        };
        let key_lower = key.trim().to_ascii_lowercase();
        let val = percent_decode(val_raw.trim());
        let val = val.trim();
        if val.is_empty() {
            continue;
        }

        if scheme == "search-ms" {
            if key_lower == "crumb" {
                if let Some(q) = strip_prefix_ignore_ascii_case(val, "System.Generic.String:") {
                    let q = q.trim();
                    if !q.is_empty() {
                        query_parts.push(q.to_string());
                    }
                } else if let Some(loc) = strip_prefix_ignore_ascii_case(val, "location:") {
                    let loc = loc.trim();
                    if !loc.is_empty() && scope.is_none() {
                        scope = Some(loc.to_string());
                    }
                } else {
                    query_parts.push(val.to_string());
                }
            } else if key_lower == "query" || key_lower == "q" {
                query_parts.push(val.to_string());
            }
        } else if key_lower == "q" || key_lower == "query" {
            query_parts.push(val.to_string());
        } else if (key_lower == "in" || key_lower == "scope" || key_lower == "location")
            && scope.is_none()
        {
            scope = Some(val.to_string());
        }
    }

    let query = (!query_parts.is_empty()).then(|| query_parts.join(" "));
    Some(ParsedSearchUri { query, scope })
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_search_ms_with_crumbs_and_location() {
        let uri = "search-ms:displayname=Search%20Results&crumb=System.Generic.String%3Afoo&crumb=location:C%3A%5CUsers%5Cmaria";
        let parsed = parse(uri).unwrap();
        assert_eq!(parsed.query.as_deref(), Some("foo"));
        assert_eq!(parsed.scope.as_deref(), Some(r"C:\Users\maria"));
    }

    #[test]
    fn parses_search_ms_case_insensitively() {
        let uri = "SEARCH-MS:query=report&crumb=LOCATION%3AD%3A%5CDocs";
        let parsed = parse(uri).unwrap();
        assert_eq!(parsed.query.as_deref(), Some("report"));
        assert_eq!(parsed.scope.as_deref(), Some(r"D:\Docs"));
    }

    #[test]
    fn parses_tachyon_both_forms() {
        let a = parse("tachyon://search?q=hello+world&in=D%3A%5CProjects").unwrap();
        assert_eq!(a.query.as_deref(), Some("hello world"));
        assert_eq!(a.scope.as_deref(), Some(r"D:\Projects"));

        let b = parse("tachyon:search?query=notes&scope=C%3A%5CTemp").unwrap();
        assert_eq!(b.query.as_deref(), Some("notes"));
        assert_eq!(b.scope.as_deref(), Some(r"C:\Temp"));
    }

    #[test]
    fn handles_malformed_percent_and_invalid_utf8_without_panicking() {
        let uri = "tachyon:search?q=bad%ZZ%20percent%FF%&in=";
        let parsed = parse(uri).unwrap();
        assert!(parsed
            .query
            .as_deref()
            .unwrap()
            .starts_with("bad%ZZ percent"));
        assert_eq!(parsed.scope, None);
    }

    #[test]
    fn handles_empty_and_unknown_schemes() {
        assert_eq!(parse("search-ms:"), Some(ParsedSearchUri::default()));
        assert_eq!(parse("tachyon://search"), Some(ParsedSearchUri::default()));
        assert!(parse("http://example.com").is_none());
        assert!(parse("").is_none());
    }

    #[test]
    fn parses_multiple_crumbs() {
        let uri = "search-ms:crumb=foo&crumb=bar&crumb=location:C%3A%5CWindows";
        let parsed = parse(uri).unwrap();
        assert_eq!(parsed.query.as_deref(), Some("foo bar"));
        assert_eq!(parsed.scope.as_deref(), Some(r"C:\Windows"));
    }
}
