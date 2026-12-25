//! Move only our own panel when an exact desktop target would be obscured.
//! Target and monitor rectangles must both be in physical desktop pixels.
use tao::window::Window;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rect {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
}
impl Rect {
    pub(super) fn from_rect(rect: [i32; 4]) -> Option<Self> {
        (rect[2] > 0 && rect[3] > 0).then_some(Self {
            x: rect[0].into(),
            y: rect[1].into(),
            width: rect[2].into(),
            height: rect[3].into(),
        })
    }
    fn panel(win: &Window) -> Option<Self> {
        let origin = win.outer_position().ok()?;
        let size = win.outer_size();
        Some(Self {
            x: origin.x.into(),
            y: origin.y.into(),
            width: size.width.into(),
            height: size.height.into(),
        })
    }
    fn overlaps(self, other: Self) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }

    pub(super) fn contains_with_margin(self, px: i32, py: i32, margin: i64) -> bool {
        let x = i64::from(px);
        let y = i64::from(py);
        x >= self.x - margin
            && x <= self.x + self.width + margin
            && y >= self.y - margin
            && y <= self.y + self.height + margin
    }

    #[cfg(test)]
    fn nearest_clear_corner(self, area: Self, target: Self) -> Option<Self> {
        if !self.overlaps(target) || self.width + 48 > area.width || self.height + 120 > area.height
        {
            return None;
        }
        let right = area.x + area.width - self.width - 24;
        let bottom = area.y + area.height - self.height - 96;
        let left = area.x + 24;
        let top = area.y + 24;
        [(left, bottom), (right, bottom), (left, top), (right, top)]
            .into_iter()
            .map(|(x, y)| Self { x, y, ..self })
            .filter(|r| !r.overlaps(target))
            .min_by_key(|r| r.x.abs_diff(self.x) + r.y.abs_diff(self.y))
    }
}

/// Dock the panel at top-center of its current monitor for minimal
/// Dynamic-Island-style execution feedback, returning the previous position.
pub(super) fn dock_top_center(panel: &Window) -> Option<tao::dpi::PhysicalPosition<i32>> {
    let monitor = panel
        .current_monitor()
        .or_else(|| panel.primary_monitor())?;
    let origin = monitor.position();
    let size = monitor.size();
    let panel_size = panel.outer_size();
    let prev = panel.outer_position().ok()?;
    let x = origin.x + (size.width as i32 - panel_size.width as i32) / 2;
    let y = origin.y + 8;
    panel.set_outer_position(tao::dpi::PhysicalPosition::new(x, y));
    Some(prev)
}

/// Convert WebView logical region rects (`[x, y, w, h, r]`) into a physical
/// desktop bounding rectangle so yield checks track the visible pill, not the
/// invisible transparent window canvas.
pub(super) fn shaped_bounds(panel: &Window, rects: &[[f64; 5]]) -> Option<Rect> {
    if rects.is_empty() {
        return None;
    }
    let origin = panel
        .inner_position()
        .or_else(|_| panel.outer_position())
        .ok()?;
    let scale = panel.scale_factor();
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &[x, y, w, h, _] in rects {
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x + w);
        max_y = max_y.max(y + h);
    }
    if !min_x.is_finite() || max_x <= min_x || max_y <= min_y {
        return None;
    }
    Some(Rect {
        x: i64::from(origin.x) + (min_x * scale).round() as i64,
        y: i64::from(origin.y) + (min_y * scale).round() as i64,
        width: ((max_x - min_x) * scale).round() as i64,
        height: ((max_y - min_y) * scale).round() as i64,
    })
}

pub(super) fn needs_yield(panel: &Window, target: Option<Rect>) -> bool {
    target
        .zip(Rect::panel(panel))
        .is_none_or(|(a, b)| a.overlaps(b))
}

/// Only demote the floating window when an action could actually collide with
/// its visible shaped footprint. In docked top-center execution mode the panel
/// has `WDA_EXCLUDEFROMCAPTURE`, so frame reads, keyboard steps, and pointer
/// actions away from the pill never stall for a panel yield.
pub(super) fn needs_yield_for_action(
    panel: &Window,
    shaped: Option<Rect>,
    target: Option<Rect>,
    action_point: Option<[i32; 2]>,
    exec_docked: bool,
) -> bool {
    if exec_docked {
        return match shaped {
            Some(pill) => {
                action_point.is_some_and(|[px, py]| pill.contains_with_margin(px, py, 28))
            }
            None => needs_yield(panel, target),
        };
    }
    target
        .zip(shaped.or_else(|| Rect::panel(panel)))
        .is_none_or(|(a, b)| a.overlaps(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn avoids_a_bound_editor_on_either_side_without_moving_the_editor() {
        let screen = Rect {
            x: 0,
            y: 0,
            width: 2360,
            height: 1640,
        };
        let panel = Rect {
            x: 1518,
            y: 345,
            width: 818,
            height: 1199,
        };
        let editor = Rect {
            x: 1546,
            y: 697,
            width: 799,
            height: 727,
        };
        let next = panel.nearest_clear_corner(screen, editor).unwrap();
        assert_eq!((next.x, next.y), (24, 345));
        assert!(!next.overlaps(editor));
        assert!(next.nearest_clear_corner(screen, editor).is_none());
        assert!(panel.nearest_clear_corner(screen, screen).is_none());
        let external = Rect { x: -2360, ..screen };
        let target = Rect { x: -814, ..editor };
        let prior = Rect { x: -842, ..panel };
        assert_eq!(
            prior.nearest_clear_corner(external, target).unwrap().x,
            -2336
        );
    }

    #[test]
    fn top_center_island_only_yields_for_points_near_pill() {
        let pill = Rect {
            x: 820,
            y: 14,
            width: 280,
            height: 44,
        };
        assert!(pill.contains_with_margin(960, 36, 28));
        assert!(pill.contains_with_margin(800, 70, 28));
        assert!(!pill.contains_with_margin(960, 420, 28));
        assert!(!pill.contains_with_margin(300, 36, 28));
    }
}
