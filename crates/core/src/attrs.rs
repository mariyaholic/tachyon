//! `FILE_ATTRIBUTE_*` helpers over the `attrs` column of `tachyon_files` (F10, F28).

pub const READONLY: u32 = 0x0000_0001;
pub const HIDDEN: u32 = 0x0000_0002;
pub const SYSTEM: u32 = 0x0000_0004;
pub const DIRECTORY: u32 = 0x0000_0010;
pub const REPARSE_POINT: u32 = 0x0000_0400;
/// `FILE_ATTRIBUTE_OFFLINE`: data is not locally available.
pub const OFFLINE: u32 = 0x0000_1000;
/// `FILE_ATTRIBUTE_RECALL_ON_OPEN`: opening the item triggers a download.
pub const RECALL_ON_OPEN: u32 = 0x0004_0000;
/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`: reading the data triggers a download (cloud placeholder).
pub const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// Attribute column value as the unsigned bit set (the column is a signed 64-bit integer).
pub fn bits(attrs: i64) -> u32 {
    attrs as u32
}

/// True for rows the query layer hides unless `show_hidden` or `hidden:yes` is set.
pub fn is_hidden_or_system(attrs: i64) -> bool {
    bits(attrs) & (HIDDEN | SYSTEM) != 0
}

/// True for OneDrive/Dropbox style placeholders whose content is not on disk.
/// Anything that reads file content (the H2 content index, previews) must skip these.
pub fn is_cloud_placeholder(attrs: i64) -> bool {
    bits(attrs) & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_and_system_bits() {
        assert!(is_hidden_or_system(i64::from(HIDDEN)));
        assert!(is_hidden_or_system(i64::from(SYSTEM | DIRECTORY)));
        assert!(!is_hidden_or_system(i64::from(READONLY | DIRECTORY)));
        assert!(!is_hidden_or_system(0));
    }

    #[test]
    fn cloud_bits() {
        assert!(is_cloud_placeholder(i64::from(OFFLINE)));
        assert!(is_cloud_placeholder(i64::from(RECALL_ON_OPEN)));
        assert!(is_cloud_placeholder(i64::from(RECALL_ON_DATA_ACCESS)));
        assert!(!is_cloud_placeholder(i64::from(HIDDEN)));
    }

    #[test]
    fn bits_reads_high_attribute_values() {
        assert_eq!(bits(0x0040_0000), RECALL_ON_DATA_ACCESS);
    }
}
