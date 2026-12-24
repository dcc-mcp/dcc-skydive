//! Move only our own panel when an exact desktop target would be obscured.
//! Target and monitor rectangles must both be in physical desktop pixels.
use crate::cua::WindowBounds;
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

pub(super) fn avoid(panel: &Window, bounds: &WindowBounds) -> Option<Rect> {
    if !cfg!(windows) || bounds.width == 0 || bounds.height == 0 {
        return None;
    }
    let target = Rect {
        x: bounds.x?.into(),
        y: bounds.y?.into(),
        width: bounds.width.into(),
        height: bounds.height.into(),
    };
    let monitor = panel
        .current_monitor()
        .or_else(|| panel.primary_monitor())?;
    let origin = monitor.position();
    let size = monitor.size();
    let area = Rect {
        x: origin.x.into(),
        y: origin.y.into(),
        width: size.width.into(),
        height: size.height.into(),
    };
    if let Some(next) = Rect::panel(panel)?.nearest_clear_corner(area, target) {
        panel.set_outer_position(tao::dpi::PhysicalPosition::new(
            i32::try_from(next.x).ok()?,
            i32::try_from(next.y).ok()?,
        ));
        crate::timing::mark("panel_moved_clear");
    }
    Some(target)
}

pub(super) fn needs_yield(panel: &Window, target: Option<Rect>) -> bool {
    target
        .zip(Rect::panel(panel))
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
}
