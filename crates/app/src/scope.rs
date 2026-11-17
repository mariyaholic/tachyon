//! Search scope from the folder open in Explorer (F22). The URL conversion is pure; the COM
//! lookup is in `shell.rs`.

/// Explorer top-level window class.
pub const EXPLORER_CLASS: &str = "CabinetWClass";

/// `file:///C:/Users/me/My%20Docs` to `C:\Users\me\My Docs`; `file://server/share/x` to
/// `\\server\share\x`. Other schemes (search folders, `shell:` locations) have no path.
pub fn file_url_to_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let decoded = percent_decode(rest)?;
    let (host, path) = match decoded.strip_prefix('/') {
        Some(p) => (String::new(), p.to_string()),
        None => {
            let (h, p) = decoded.split_once('/').unwrap_or((decoded.as_str(), ""));
            (h.to_string(), p.to_string())
        }
    };
    let path = path.replace('/', "\\");
    if host.is_empty() {
        let b = path.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            Some(path)
        } else {
            None
        }
    } else {
        Some(format!("\\\\{host}\\{path}"))
    }
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The scope chip label for a folder: the last two components, or the whole path when shorter.
pub fn chip_label(folder: &str) -> String {
    let parts: Vec<&str> = folder
        .split(['\\', '/'])
        .filter(|p| !p.is_empty())
        .collect();
    match parts.len() {
        0 => folder.to_string(),
        1 | 2 => parts.join("\\"),
        n => format!("...\\{}\\{}", parts[n - 2], parts[n - 1]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_and_unc_urls() {
        assert_eq!(
            file_url_to_path("file:///C:/Users/me/My%20Docs").as_deref(),
            Some(r"C:\Users\me\My Docs")
        );
        assert_eq!(
            file_url_to_path("file://nas/share/a%2Bb").as_deref(),
            Some(r"\\nas\share\a+b")
        );
        assert_eq!(
            file_url_to_path("file:///C:/%E3%83%86%E3%82%B9%E3%83%88").as_deref(),
            Some("C:\\テスト")
        );
    }

    #[test]
    fn non_file_urls_have_no_path() {
        assert_eq!(file_url_to_path("shell:::{20D04FE0}"), None);
        assert_eq!(file_url_to_path("file:///not-a-drive/x"), None);
        assert_eq!(file_url_to_path("file:///C:/bad%zz"), None);
        assert_eq!(file_url_to_path(""), None);
    }

    #[test]
    fn chip_label_keeps_the_tail() {
        assert_eq!(
            chip_label(r"C:\Users\me\Documents\Notes"),
            r"...\Documents\Notes"
        );
        assert_eq!(chip_label(r"C:\Notes"), r"C:\Notes");
        assert_eq!(chip_label(r"C:\"), "C:");
    }
}
