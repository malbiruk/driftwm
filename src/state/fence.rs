//! The fence: under a fixed canvas size, a window's frame (content, border and
//! server-side title bar) stays inside the canvas through every move a hand
//! drives and every placement of a new window. Something already outside may
//! come in but never goes farther out, and nothing moves it by itself.

use smithay::utils::{Logical, Point, Rectangle, Size};

use driftwm::canvas::{CanvasBounds, CanvasLoc, Chrome, content_to_rule, rule_to_content};
use driftwm::config::CanvasSize;

use super::{DriftWm, StageWindow};

/// The frame a window wearing `chrome` occupies, relative to its content
/// top-left.
pub(crate) fn frame_of(chrome: Chrome, size: Size<i32, Logical>) -> Rectangle<f64, Logical> {
    Rectangle::new(
        Point::<i32, Logical>::from((-chrome.border, -(chrome.bar + chrome.border))).to_f64(),
        chrome.frame_size(size).to_f64(),
    )
}

/// The content top-left the inward rule gives `frame` going to `want`, from
/// a frame top-left of `cur`. Every input is whole, so the result is exact.
fn inward_loc(
    rect: CanvasBounds,
    cur: Point<f64, Logical>,
    want: CanvasLoc,
    frame: Rectangle<f64, Logical>,
) -> CanvasLoc {
    CanvasLoc::rounded(rect.inward_frame(cur, want.to_f64() + frame.loc, frame.size) - frame.loc)
}

impl DriftWm {
    /// The rect the fence holds frames to. Only a fixed size has one: the box
    /// round the windows follows them instead.
    pub(crate) fn fence_rect(&self) -> Option<CanvasBounds> {
        match self.config.canvas_size {
            CanvasSize::Fixed(rect) => Some(rect),
            CanvasSize::Infinite | CanvasSize::Windows => None,
        }
    }

    /// Where a window of `frame` moving from `cur` to `want` may go.
    pub(crate) fn fenced(
        &self,
        cur: CanvasLoc,
        want: CanvasLoc,
        frame: Rectangle<f64, Logical>,
    ) -> CanvasLoc {
        match self.fence_rect() {
            Some(rect) => inward_loc(rect, cur.to_f64() + frame.loc, want, frame),
            None => want,
        }
    }

    /// Where a new window of `frame` placed at `want` lands: held inside, and
    /// the top-left kept when the frame is larger than the canvas.
    pub(crate) fn fenced_new(&self, want: CanvasLoc, frame: Rectangle<f64, Logical>) -> CanvasLoc {
        match self.fence_rect() {
            Some(rect) => inward_loc(rect, Point::from((rect.left, rect.top)), want, frame),
            None => want,
        }
    }

    /// Whether `frame` at content top-left `loc` lies inside the fence; always
    /// true with no fence.
    pub(crate) fn frame_fits(&self, loc: CanvasLoc, frame: Rectangle<f64, Logical>) -> bool {
        self.fenced_new(loc, frame) == loc
    }

    /// Where a window of content `size` wearing `chrome`, sitting at `cur`, lands
    /// when sent to the rule point `(x, y)`: as far toward it as the fence lets
    /// it, or exactly there with no `cur` to fence from. Returns its content
    /// top-left and that spot as a rule point.
    pub(crate) fn fenced_rule_point(
        &self,
        cur: Option<CanvasLoc>,
        (x, y): (i64, i64),
        size: Size<i32, Logical>,
        chrome: Chrome,
    ) -> (CanvasLoc, (i64, i64)) {
        let want = rule_to_content(x, y, size, chrome);
        let loc = cur.map_or(want, |cur| self.fenced(cur, want, frame_of(chrome, size)));
        // An odd frame does not round-trip through the rule point, so a request
        // the fence left alone answers with exactly what was asked.
        let point = if loc == want {
            (x, y)
        } else {
            content_to_rule(loc, size, chrome)
        };
        (loc, point)
    }

    pub(crate) fn element_frame(
        &self,
        element: &StageWindow,
        size: Size<i32, Logical>,
    ) -> Rectangle<f64, Logical> {
        frame_of(self.element_chrome(element), size)
    }

    /// [`Self::fenced`] for `primary` dragged with its frozen cluster: the
    /// members, at their offsets from the primary, stop with it as one frame.
    pub(crate) fn fenced_drag(
        &self,
        primary: &StageWindow,
        members: &[(StageWindow, Point<f64, Logical>)],
        want: CanvasLoc,
    ) -> CanvasLoc {
        let Some(cur) = self
            .fence_rect()
            .and_then(|_| self.stage.position_of(primary))
        else {
            return want;
        };
        let frame = members.iter().fold(
            self.element_frame(primary, primary.geometry().size),
            |frame, (member, offset)| {
                let mut member_frame = self.element_frame(member, member.geometry().size);
                member_frame.loc += *offset;
                frame.merge(member_frame)
            },
        );
        self.fenced(cur, want, frame)
    }
}
