mod device_config;
mod hold;
mod pinch;
mod swipe;

use smithay::input::keyboard::ModifiersState;
use smithay::output::Output;
use smithay::utils::{Logical, Point};

use driftwm::canvas::ZoomDetent;
use driftwm::config::{
    Action, AdaptivePanAction, AdaptivePanType, BindingContext, Direction, GestureConfigEntry,
    GestureTrigger, ThresholdAction,
};

use crate::state::DriftWm;

/// Active gesture — decided at Begin, locked for the gesture's duration.
pub enum GestureState {
    /// Continuous swipe → pan viewport (with momentum via drift_pan).
    SwipePan,
    /// Double-tap+drag → move window via MoveGrab on the pointer.
    SwipeMove,
    /// Swipe → resize window via ResizeGrab on the pointer (gesture
    /// updates warp the cursor; the grab does the resize math).
    SwipeResizeGrab,
    /// Threshold swipe — accumulate delta, detect direction, fire once.
    SwipeThreshold {
        cumulative: Point<f64, Logical>,
        fired: bool,
        /// Per-direction overrides (from SwipeUp/Down/Left/Right config entries).
        up: Option<ThresholdAction>,
        down: Option<ThresholdAction>,
        left: Option<ThresholdAction>,
        right: Option<ThresholdAction>,
        /// 8-direction fallback from the Swipe trigger's threshold action.
        directional: Option<ThresholdAction>,
    },
    /// Adaptive pan — pan viewport, but navigate to nearest window if gesture is short.
    SwipeAdaptivePan {
        start_time: std::time::Instant,
        cumulative: Point<f64, Logical>,
        action: AdaptivePanAction,
    },
    /// Continuous pinch → cursor-anchored zoom. `min_zoom` is captured at begin
    /// (it does a full window scan) so update events don't recompute it.
    /// `detent` stops the pinch at native zoom on its way through.
    PinchZoom {
        initial_zoom: f64,
        min_zoom: f64,
        detent: ZoomDetent,
    },
    /// Pinch forwarded to client (unbound in this context).
    PinchForward,
    /// Threshold pinch — pinch-in/out fire discrete actions.
    PinchThreshold {
        fired_in: bool,
        fired_out: bool,
        action_in: Option<Action>,
        action_out: Option<Action>,
    },
    /// Hold gesture — fires action on release.
    HoldAction { action: Action },
}

pub(crate) const DOUBLE_TAP_WINDOW_MS: u64 = 300;

/// Squared distance, in the drag's own units, a quick adaptive pan has to end
/// from where it began for its step to have a direction: 5.
const ADAPTIVE_STEP_MIN_SQ: f64 = 25.0;

impl DriftWm {
    /// Read camera/zoom from the pinned gesture output, falling back to active output.
    pub(super) fn gesture_camera_zoom(&self) -> (f64, Point<f64, Logical>) {
        match self.gesture_output {
            Some(ref o) => {
                let os = crate::state::output_state(o);
                (os.zoom, os.camera)
            }
            None => (self.zoom(), self.camera()),
        }
    }

    /// The output a gesture drives: the one it was pinned to at begin, else the
    /// active one — the same fallback [`Self::gesture_camera_zoom`] reads through.
    pub(super) fn gesture_output_or_active(&self) -> Option<Output> {
        self.gesture_output.clone().or_else(|| self.active_output())
    }

    /// Whether the output this gesture drives has its camera and zoom locked by
    /// fullscreen. Resolved here rather than at each write site so a gesture's
    /// raw `output_state` branch and its setter-based fallback can't disagree
    /// about which output they mean.
    pub(super) fn gesture_output_fullscreen(&self) -> bool {
        self.gesture_output_or_active()
            .is_some_and(|o| self.is_output_fullscreen(&o))
    }

    /// The bindings a gesture that begins now resolves from: those of a press or
    /// a scroll at the pointer.
    fn gesture_context(&mut self) -> BindingContext {
        self.refresh_pointer_focus();
        self.binding_context()
    }

    pub(crate) fn cancel_animations(&mut self) {
        if let Some(output) = self.active_output() {
            self.cancel_animations_on(&output);
        }
    }

    /// Run an adaptive pan's quick-release `step` on `output`, the one the drag
    /// panned. The navigation acts on the active output, which another input
    /// can have moved elsewhere mid-drag. A pointer's step runs after its
    /// release, so the session can have locked or `output` gone by then.
    pub(crate) fn step_adaptive_pan_on(&mut self, output: &Output, step: &Action) {
        if self.session_lock.is_locked() || !self.space.outputs().any(|o| o == output) {
            return;
        }
        self.focused_output = Some(output.clone());
        self.execute_action(step);
    }

    /// A gesture begun on a window whose binding resolves from the on-window
    /// table acts on that window, as a gesture resize does without pressing a
    /// button. An `anywhere` binding reached over it (the default pans and
    /// zooms) acts on whatever lies under the pointer. A continuous action on
    /// the first of `triggers` is what the gesture does, whatever the rest are
    /// bound to.
    fn touch_young_window_by_gesture(
        &mut self,
        context: BindingContext,
        mods: &ModifiersState,
        triggers: &[GestureTrigger],
    ) {
        if context != BindingContext::OnWindow {
            return;
        }
        let resolving = match triggers
            .first()
            .and_then(|t| self.config.gesture_lookup(mods, t, context))
        {
            Some(GestureConfigEntry::Continuous(_)) => &triggers[..1],
            _ => triggers,
        };
        if resolving
            .iter()
            .any(|t| self.config.gesture_bound_on_window(mods, t))
        {
            self.touch_young_window_under_pointer();
        }
    }
}

/// The step an adaptive pan released within its threshold takes: to the
/// nearest window in the sense its net movement `net` panned. A drag that ends
/// about where it began, even after going far, has no direction to step in.
pub(crate) fn adaptive_step(
    action: &AdaptivePanAction,
    net: Point<f64, Logical>,
) -> Option<Action> {
    if net.x * net.x + net.y * net.y < ADAPTIVE_STEP_MIN_SQ {
        return None;
    }
    let dir = direction_from_vector(net);
    Some(match action.pan_type {
        AdaptivePanType::Center => Action::CenterNearest(dir),
        AdaptivePanType::Focus => Action::FocusNearest(dir),
    })
}

/// Map a 2D vector to the nearest of 8 directions (4 cardinal + 4 diagonal).
/// Uses 45° octants: tan(22.5°) ≈ 0.4142 as the minor/major axis ratio threshold.
pub(crate) fn direction_from_vector(v: Point<f64, Logical>) -> Direction {
    let ax = v.x.abs();
    let ay = v.y.abs();
    let minor = ax.min(ay);
    let major = ax.max(ay);

    // If the minor axis is > 41.4% of the major axis, the vector is diagonal
    if major > 0.0 && minor > major * 0.4142 {
        match (v.x > 0.0, v.y > 0.0) {
            (true, true) => Direction::DownRight,
            (true, false) => Direction::UpRight,
            (false, true) => Direction::DownLeft,
            (false, false) => Direction::UpLeft,
        }
    } else if ax > ay {
        if v.x > 0.0 {
            Direction::Right
        } else {
            Direction::Left
        }
    } else if v.y > 0.0 {
        Direction::Down
    } else {
        Direction::Up
    }
}
