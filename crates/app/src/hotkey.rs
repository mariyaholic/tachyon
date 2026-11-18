//! Hotkey combos: `"Ctrl+Alt+Space"` to a [`HotkeyBinding`] (F17).
//!
//! Modifiers: Ctrl (Control), Alt, Shift, Win (Windows, Super). Keys: A-Z, 0-9, F1-F24, Space.
//! At least one modifier is required, because a bare key registered globally would take the key
//! from every other application.

use tachyon_core::exit::{Error, Result};

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;
pub const VK_SPACE: u32 = 0x20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyBinding {
    pub id: i32,
    /// Canonical spelling: modifiers in the order Ctrl, Alt, Shift, Win, then the key.
    pub label: String,
    pub modifiers: u32,
    pub vk: u32,
}

impl Default for HotkeyBinding {
    fn default() -> Self {
        Self {
            id: 1,
            label: "Ctrl+Alt+Space".to_string(),
            modifiers: MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            vk: VK_SPACE,
        }
    }
}

pub fn parse(combo: &str) -> Result<HotkeyBinding> {
    let bad = |why: &str| Error::Cli(format!("invalid hotkey '{combo}': {why}"));
    let parts: Vec<&str> = combo.split('+').map(str::trim).collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(bad("empty part"));
    }
    let (key, mods) = parts.split_last().ok_or_else(|| bad("empty"))?;
    let mut flags = 0u32;
    for m in mods {
        let flag = match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => MOD_CONTROL,
            "alt" => MOD_ALT,
            "shift" => MOD_SHIFT,
            "win" | "windows" | "super" => MOD_WIN,
            other => return Err(bad(&format!("unknown modifier '{other}'"))),
        };
        if flags & flag != 0 {
            return Err(bad("repeated modifier"));
        }
        flags |= flag;
    }
    if flags == 0 {
        return Err(bad("needs at least one modifier (Ctrl, Alt, Shift or Win)"));
    }
    let (vk, key_label) = parse_key(key).ok_or_else(|| bad(&format!("unknown key '{key}'")))?;
    let mut label = String::new();
    for (flag, name) in [
        (MOD_CONTROL, "Ctrl"),
        (MOD_ALT, "Alt"),
        (MOD_SHIFT, "Shift"),
        (MOD_WIN, "Win"),
    ] {
        if flags & flag != 0 {
            label.push_str(name);
            label.push('+');
        }
    }
    label.push_str(&key_label);
    Ok(HotkeyBinding {
        id: 1,
        label,
        modifiers: flags | MOD_NOREPEAT,
        vk,
    })
}

fn parse_key(key: &str) -> Option<(u32, String)> {
    let upper = key.to_ascii_uppercase();
    if upper == "SPACE" {
        return Some((VK_SPACE, "Space".to_string()));
    }
    let mut chars = upper.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_uppercase() || c.is_ascii_digit() {
            return Some((c as u32, c.to_string()));
        }
    }
    if let Some(n) = upper.strip_prefix('F').and_then(|d| d.parse::<u32>().ok()) {
        if (1..=24).contains(&n) && !upper[1..].starts_with('0') {
            return Some((0x70 + n - 1, format!("F{n}")));
        }
    }
    None
}

/// Tray notice for a hotkey that another application holds.
pub fn conflict_notice(label: &str, owner: &str) -> String {
    format!(
        "Hotkey {label} is already used by {owner}. Run `tachyon hotkey set <combo>` to choose another, for example `tachyon hotkey set Ctrl+Alt+Space`."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_canonicalises() {
        let b = parse("alt+ctrl+SPACE").unwrap();
        assert_eq!(b.label, "Ctrl+Alt+Space");
        assert_eq!(b.modifiers, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT);
        assert_eq!(b.vk, 0x20);
        let b = parse("Win + Shift + k").unwrap();
        assert_eq!(b.label, "Shift+Win+K");
        assert_eq!(b.vk, 'K' as u32);
        assert_eq!(parse("Ctrl+7").unwrap().vk, '7' as u32);
        assert_eq!(parse("Ctrl+F1").unwrap().vk, 0x70);
        assert_eq!(parse("Ctrl+F24").unwrap().vk, 0x87);
    }

    #[test]
    fn default_matches_parse_of_its_label() {
        assert_eq!(parse("Ctrl+Alt+Space").unwrap(), HotkeyBinding::default());
    }

    #[test]
    fn rejects_bad_combos_with_exit_2() {
        for bad in [
            "",
            "Space",
            "Alt+",
            "+Space",
            "Ctrl+Ctrl+A",
            "Hyper+A",
            "Alt+F25",
            "Alt+F0",
            "Alt+F01",
            "Alt+Enter",
            "Alt+AB",
        ] {
            let e = parse(bad).unwrap_err();
            assert_eq!(e.exit(), tachyon_core::exit::Exit::Cli, "{bad}");
        }
    }

    #[test]
    fn notice_names_owner_and_command() {
        let n = conflict_notice("Alt+Space", "PowerToys Run");
        assert!(n.contains("PowerToys Run"));
        assert!(n.contains("tachyon hotkey set"));
    }
}
