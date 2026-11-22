//! Indexing decisions for discovered drives.

use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskDecision {
    Yes,
    No,
    Later,
}

impl DiskDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Later => "later",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "yes" => Some(Self::Yes),
            "no" => Some(Self::No),
            "later" => Some(Self::Later),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInfo {
    pub letter: char,
    pub root: String,
    pub label: String,
    pub total_bytes: Option<u64>,
    pub is_system: bool,
}

pub fn order_disks(mut disks: Vec<DiskInfo>) -> Vec<DiskInfo> {
    disks.sort_by_key(disk_order);
    disks
}

fn disk_order(disk: &DiskInfo) -> (bool, char) {
    (!disk.is_system, disk.letter.to_ascii_uppercase())
}

pub fn next_disk_to_prompt(
    disks: &[DiskInfo],
    persisted: &BTreeMap<String, DiskDecision>,
    session_later: &BTreeSet<String>,
    auto_index_new_disks: bool,
) -> Option<DiskInfo> {
    if auto_index_new_disks {
        return None;
    }
    disks
        .iter()
        .filter(|disk| effective_decision(disk, persisted, session_later, false).is_none())
        .min_by_key(|disk| disk_order(disk))
        .cloned()
}

pub fn effective_decision(
    disk: &DiskInfo,
    persisted: &BTreeMap<String, DiskDecision>,
    session_later: &BTreeSet<String>,
    auto_index_new_disks: bool,
) -> Option<DiskDecision> {
    let letter = disk.letter.to_ascii_uppercase().to_string();
    let saved = persisted.get(&letter).copied();
    if disk.is_system {
        return Some(match saved {
            Some(DiskDecision::No) => DiskDecision::No,
            _ => DiskDecision::Yes,
        });
    }
    saved.or_else(|| {
        if session_later.contains(&letter) {
            Some(DiskDecision::Later)
        } else if auto_index_new_disks {
            Some(DiskDecision::Yes)
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use DiskDecision::{Later, No, Yes};

    fn disk(letter: char, is_system: bool) -> DiskInfo {
        DiskInfo {
            letter,
            root: format!("{letter}:\\"),
            label: format!("Drive {letter}"),
            total_bytes: Some(1_000),
            is_system,
        }
    }

    #[test]
    fn decisions_round_trip() {
        for (decision, value) in [(Yes, "yes"), (No, "no"), (Later, "later")] {
            assert_eq!(decision.as_str(), value);
            assert_eq!(DiskDecision::parse(value), Some(decision));
        }
        assert_eq!(DiskDecision::parse(" Yes "), Some(Yes));
        assert_eq!(DiskDecision::parse("always"), None);
    }

    #[test]
    fn system_drive_precedes_letter_order() {
        let c = disk('c', false);
        let d = disk('D', false);
        let z = disk('Z', true);
        assert_eq!(
            order_disks(vec![d.clone(), z.clone(), c.clone()]),
            [z, c, d]
        );
    }

    #[test]
    fn prompts_one_drive_at_a_time_and_remembers_decisions() {
        let e = disk('E', false);
        let d = disk('d', false);
        let f = disk('F', false);
        let g = disk('G', false);
        let disks = [g.clone(), e.clone(), disk('C', true), f.clone(), d.clone()];
        let mut persisted = BTreeMap::new();
        let mut later = BTreeSet::new();
        assert_eq!(
            next_disk_to_prompt(&disks, &persisted, &later, false),
            Some(d)
        );
        persisted.insert("D".into(), Yes);
        assert_eq!(
            next_disk_to_prompt(&disks, &persisted, &later, false),
            Some(e.clone())
        );
        persisted.insert("E".into(), No);
        assert_eq!(
            next_disk_to_prompt(&disks, &persisted, &later, false),
            Some(f.clone())
        );
        later.insert("F".into());
        assert_eq!(
            next_disk_to_prompt(&disks, &persisted, &later, false),
            Some(g.clone())
        );
        assert_eq!(next_disk_to_prompt(&disks, &persisted, &later, true), None);
        assert_eq!(effective_decision(&g, &persisted, &later, true), Some(Yes));
        assert_eq!(effective_decision(&e, &persisted, &later, true), Some(No));
        assert_eq!(
            effective_decision(&f, &persisted, &later, true),
            Some(Later)
        );
        persisted.insert("G".into(), Yes);
        assert_eq!(next_disk_to_prompt(&disks, &persisted, &later, false), None);
        assert_eq!(
            next_disk_to_prompt(&disks, &persisted, &BTreeSet::new(), false),
            Some(f)
        );
    }

    #[test]
    fn settings_override_defaults_and_session_choices() {
        let c = disk('C', true);
        let d = disk('d', false);
        let mut persisted = BTreeMap::new();
        let mut later = BTreeSet::from(["C".into(), "D".into()]);
        assert_eq!(effective_decision(&c, &persisted, &later, false), Some(Yes));
        persisted.insert("C".into(), Later);
        assert_eq!(effective_decision(&c, &persisted, &later, true), Some(Yes));
        persisted.insert("C".into(), No);
        assert_eq!(effective_decision(&c, &persisted, &later, true), Some(No));
        persisted.insert("D".into(), Yes);
        assert_eq!(effective_decision(&d, &persisted, &later, false), Some(Yes));
        persisted.insert("D".into(), Later);
        later.clear();
        assert_eq!(
            effective_decision(&d, &persisted, &later, true),
            Some(Later)
        );
        assert_eq!(
            next_disk_to_prompt(&[c, d], &persisted, &later, false),
            None
        );
    }
}
