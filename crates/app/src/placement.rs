//! Palette window placement (F12): the monitor under the cursor, centred horizontally, top edge
//! at a quarter of the work-area height. The window size is in logical pixels, so each
//! monitor's DPI scale decides the physical size.

/// A rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

/// Palette size in logical pixels.
pub const LOGICAL_WIDTH: f32 = 860.0;
pub const LOGICAL_HEIGHT: f32 = 580.0;

/// Returns the top-left corner in physical pixels at the monitor's DPI scale (1.0 at 96 DPI).
pub fn place(work: Rect, logical: (f32, f32), scale: f32) -> (i32, i32) {
    let rect = place_scaled(work, logical, scale);
    (rect.left, rect.top)
}

/// Returns a physical-pixel rectangle sized to fit the monitor's work area.
pub fn place_window_rect(work_area: Rect, dpi: u32, logical_w: f32, logical_h: f32) -> Rect {
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    place_scaled(work_area, (logical_w, logical_h), scale)
}

fn place_scaled(work: Rect, logical: (f32, f32), scale: f32) -> Rect {
    let width = work.width().max(0);
    let height = work.height().max(0);
    let w = ((logical.0 * scale).round() as i32).clamp(width.min(1), width);
    let h = ((logical.1 * scale).round() as i32).clamp(height.min(1), height);
    let left = work.left + (width - w) / 2;
    let top = work.top + (height / 4).min(height - h);
    Rect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// Index of the monitor containing the cursor, or the first monitor.
pub fn monitor_for_cursor(work_areas: &[Rect], cursor: (i32, i32)) -> usize {
    work_areas
        .iter()
        .position(|r| r.contains(cursor.0, cursor.1))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const R1080: Rect = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    #[test]
    fn centred_at_a_quarter_height() {
        assert_eq!(place(R1080, (680.0, 440.0), 1.0), (620, 260));
    }

    #[test]
    fn hidpi_scales_the_physical_size() {
        let work = Rect {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2100,
        };
        // 680 * 2 = 1360 wide
        assert_eq!(place(work, (680.0, 440.0), 2.0), (1240, 525));
    }

    #[test]
    fn second_monitor_with_negative_origin() {
        let left = Rect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        assert_eq!(place(left, (680.0, 440.0), 1.0), (-1300, 260));
        assert_eq!(monitor_for_cursor(&[R1080, left], (-100, 50)), 1);
        assert_eq!(monitor_for_cursor(&[R1080, left], (5000, 50)), 0);
    }

    #[test]
    fn small_work_areas_clamp() {
        let tiny = Rect {
            left: 100,
            top: 50,
            right: 500,
            bottom: 300,
        };
        let (x, y) = place(tiny, (680.0, 440.0), 1.0);
        assert_eq!((x, y), (100, 50));
        assert_eq!(place_window_rect(tiny, 144, 860.0, 580.0), tiny);
    }

    #[test]
    fn configured_size_scales_to_monitor_dpi() {
        let rect = place_window_rect(R1080, 144, 800.0, 600.0);
        assert_eq!((rect.left, rect.top), (360, 140));
        assert_eq!((rect.width(), rect.height()), (1200, 900));
    }
}
