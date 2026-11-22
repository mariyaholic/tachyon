pub const ICON_SIZE: u32 = 64;
pub const ICON_RGBA: &[u8] = include_bytes!("../assets/icons/tachyon-64x64.rgba");

#[cfg(windows)]
pub fn viewport_icon() -> std::sync::Arc<eframe::egui::IconData> {
    std::sync::Arc::new(eframe::egui::IconData {
        rgba: ICON_RGBA.to_vec(),
        width: ICON_SIZE,
        height: ICON_SIZE,
    })
}

#[cfg(windows)]
pub fn color_image() -> eframe::egui::ColorImage {
    eframe::egui::ColorImage::from_rgba_unmultiplied(
        [ICON_SIZE as usize, ICON_SIZE as usize],
        ICON_RGBA,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_icon_has_visible_rgba_pixels() {
        assert_eq!(ICON_RGBA.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        assert!(ICON_RGBA.iter().skip(3).step_by(4).any(|&alpha| alpha != 0));
    }
}
