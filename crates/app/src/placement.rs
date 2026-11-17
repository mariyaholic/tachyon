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
pub const LOGICAL_WIDTH: f32 = 680.0;
pub const LOGICAL_HEIGHT: f32 = 440.0;

/// Top-left corner in physical pixels for a window of `logical` size on a monitor whose work
/// area is `work` and whose DPI scale is `scale` (1.0 at 96 dpi). The window is clamped so it
/// stays inside the work area.
pub fn place(work: Rect, logical: (f32, f32), scale: f32) -> (i32, i32) {
    let w = (logical.0 * scale).round() as i32;
    let h = (logical.1 * scale).round() as i32;
    let x = work.left + (work.width() - w) / 2;
    let y = work.top + work.height() / 4;
    let x = x.clamp(work.left, (work.right - w).max(work.left));
    let y = y.clamp(work.top, (work.bottom - h).max(work.top));
    (x, y)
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
    }
}
