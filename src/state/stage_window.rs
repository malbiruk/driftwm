//! The stage element type: a live client window or a suspended stand-in.
//!
//! `StageWindow` presents a `Window`-shaped facade (`geometry()`,
//! `wl_surface()`, `toplevel()`, …) so stage consumers stay mechanical; the
//! `Suspended` arms answer "no surface" and existing guards do the right
//! thing.

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Rectangle, Size};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::xdg::ToplevelSurface;

use driftwm::config::AppliedWindowRule;
use driftwm::desktop_entry::AppIdentity;
use driftwm::session::Origin;
use driftwm::stage::StageElement;
use driftwm::window_ext::WindowExt;

/// Durable session-record key for a suspended window. Distinct from the
/// per-process stage `ElementId`: this one survives compositor restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SuspendedId(pub u64);

/// Compositor-drawn body + centered label, cached across frames so the damage
/// tracker sees stable element ids. Lives on the `Rc<SuspendedWindow>` (interior
/// mutability) so the render pass can refresh it without a `&mut DriftWm`
/// borrow while the stage iterator is live.
#[derive(Debug, Default)]
pub struct SuspendedChrome {
    /// Body fill in the SSD background color.
    pub body: Option<crate::render::FillCacheEntry>,
    /// Centered app-name label (transparent background, foreground text).
    pub label: Option<MemoryRenderBuffer>,
    /// `(body_w, body_h, scale, launching, fonts_ready)` the label buffer was
    /// built for. `fonts_ready` is tracked so a label built before the
    /// background font scan completes re-rasters with text once it lands.
    pub label_key: Option<(i32, i32, i32, bool, bool)>,
    /// Label rect in body-local logical coords, for the `Label` hit region.
    pub label_rect: Option<Rectangle<i32, Logical>>,
    /// Smaller, fainter line under the label naming what a click relaunches:
    /// the relaunch command's label, else its words. Absent without a relaunch
    /// command, and when the body is too short for two lines.
    pub relaunch_line: Option<MemoryRenderBuffer>,
    /// The relaunch text both lines were laid out for. Kept beside `label_key`
    /// because a command set over IPC changes nothing that key sees.
    pub relaunch_line_key: Option<String>,
    /// Relaunch line rect in body-local logical coords; part of the `Label` hit
    /// region too.
    pub relaunch_line_rect: Option<Rectangle<i32, Logical>>,
}

/// A window kept on the canvas after its client is gone: size and identity,
/// no surface. Its canvas position lives in the stage entry, like any other
/// element's.
pub struct SuspendedWindow {
    pub id: SuspendedId,
    pub size: Cell<Size<i32, Logical>>,
    pub identity: AppIdentity,
    /// A live suspend is `Explicit`; one restored from a `Quit` record keeps
    /// `Quit` across rematerialize→quit cycles. Immutable once set.
    pub origin: Origin,
    /// Records the origin decoration mode, for geometry reassembly on adopt:
    /// `true` for a CSD-origin stand-in (whose body was shrunk under the bar so
    /// the outer footprint still matches the original window), `false` for
    /// SSD-origin. Every stand-in draws the same textless bar regardless.
    pub csd: bool,
    /// `snap` and `resize_on_border` of the rule its window has.
    snap: Option<bool>,
    resize_on_border: Option<bool>,
    /// The id of the black box captures show in its place, when the rule hides
    /// its window from them.
    capture_box: Option<Id>,
    /// Relaunch command overriding the `.desktop` entry's `Exec=`.
    pub relaunch_command: RefCell<Option<RelaunchCommand>>,
    pub chrome: RefCell<SuspendedChrome>,
}

/// The argv a window relaunches with in place of its `.desktop` entry's
/// `Exec=`, and an optional short name kept with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelaunchCommand {
    argv: Vec<String>,
    label: Option<String>,
}

#[derive(Default)]
struct WindowRelaunchCommand(RefCell<Option<RelaunchCommand>>);

impl RelaunchCommand {
    /// `None` when `argv` has no program to spawn: a raw socket client or a
    /// hand-edited session file can hand over an empty list or an empty first
    /// word. The label is trimmed, since the stand-in draws it, and one left
    /// empty is no label.
    pub fn new(argv: Vec<String>, label: Option<String>) -> Option<Self> {
        let runnable = argv.first().is_some_and(|program| !program.is_empty());
        runnable.then(|| Self {
            argv,
            label: label
                .map(|label| label.trim().to_owned())
                .filter(|label| !label.is_empty()),
        })
    }

    pub fn argv(&self) -> &[String] {
        &self.argv
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub fn get(window: &Window) -> Option<Self> {
        window
            .user_data()
            .get::<WindowRelaunchCommand>()?
            .0
            .borrow()
            .clone()
    }

    pub fn set(window: &Window, command: Option<Self>) {
        *window
            .user_data()
            .get_or_insert(WindowRelaunchCommand::default)
            .0
            .borrow_mut() = command;
    }
}

impl std::fmt::Debug for SuspendedWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SuspendedWindow")
            .field("id", &self.id)
            .field("size", &self.size.get())
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl SuspendedWindow {
    pub fn new(
        id: SuspendedId,
        size: Size<i32, Logical>,
        identity: AppIdentity,
        origin: Origin,
        csd: bool,
    ) -> Self {
        Self {
            id,
            size: Cell::new(size),
            identity,
            origin,
            csd,
            snap: None,
            resize_on_border: None,
            capture_box: None,
            relaunch_command: RefCell::new(None),
            chrome: RefCell::new(SuspendedChrome::default()),
        }
    }

    pub fn with_rule(mut self, rule: Option<AppliedWindowRule>) -> Self {
        self.snap = rule.as_ref().and_then(|r| r.snap);
        self.resize_on_border = rule.as_ref().and_then(|r| r.resize_on_border);
        if rule.is_some_and(|r| r.hidden_from_captures()) {
            self = self.hidden_from_captures();
        }
        self
    }

    pub fn hidden_from_captures(mut self) -> Self {
        self.capture_box.get_or_insert_with(Id::new);
        self
    }

    pub fn capture_box(&self) -> Option<&Id> {
        self.capture_box.as_ref()
    }
}

#[derive(Debug, Clone)]
pub enum StageWindow {
    Client(Window),
    Suspended(Rc<SuspendedWindow>),
}

impl PartialEq for StageWindow {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Client(a), Self::Client(b)) => a == b,
            (Self::Suspended(a), Self::Suspended(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for StageWindow {}

// Hash mirrors the pointer-identity `PartialEq`: a client hashes on its
// `Window` (Arc pointer identity), a stand-in on its `Rc` pointer, with an arm
// discriminant so the two never collide. Lets `StageWindow` key the snap /
// cluster `HashSet`s on pointer identity.
impl Hash for StageWindow {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Client(w) => {
                0u8.hash(state);
                w.hash(state);
            }
            Self::Suspended(s) => {
                1u8.hash(state);
                (Rc::as_ptr(s) as usize).hash(state);
            }
        }
    }
}

impl PartialEq<Window> for StageWindow {
    fn eq(&self, other: &Window) -> bool {
        matches!(self, Self::Client(w) if w == other)
    }
}

impl From<Window> for StageWindow {
    fn from(window: Window) -> Self {
        Self::Client(window)
    }
}

impl StageWindow {
    /// The live client window, if this element has one.
    pub fn client(&self) -> Option<&Window> {
        match self {
            Self::Client(w) => Some(w),
            Self::Suspended(_) => None,
        }
    }

    /// The suspended stand-in, if this element is one.
    pub fn suspended(&self) -> Option<&Rc<SuspendedWindow>> {
        match self {
            Self::Suspended(s) => Some(s),
            Self::Client(_) => None,
        }
    }

    pub fn geometry(&self) -> Rectangle<i32, Logical> {
        match self {
            Self::Client(w) => w.geometry(),
            Self::Suspended(s) => Rectangle::from_size(s.size.get()),
        }
    }

    pub fn toplevel(&self) -> Option<&ToplevelSurface> {
        match self {
            Self::Client(w) => w.toplevel(),
            Self::Suspended(_) => None,
        }
    }

    pub fn set_activated(&self, active: bool) -> bool {
        match self {
            Self::Client(w) => w.set_activated(active),
            Self::Suspended(_) => false,
        }
    }
}

impl WaylandFocus for StageWindow {
    fn wl_surface(&self) -> Option<std::borrow::Cow<'_, WlSurface>> {
        match self {
            Self::Client(w) => w.wl_surface(),
            Self::Suspended(_) => None,
        }
    }
}

impl IsAlive for StageWindow {
    fn alive(&self) -> bool {
        match self {
            Self::Client(w) => w.alive(),
            // No surface to die: suspended windows leave only on dismissal.
            Self::Suspended(_) => true,
        }
    }
}

impl WindowExt for StageWindow {
    fn send_close(&self) {
        if let Self::Client(w) = self {
            w.send_close();
        }
    }

    fn app_id_or_class(&self) -> Option<String> {
        match self {
            Self::Client(w) => w.app_id_or_class(),
            Self::Suspended(s) => Some(s.identity.app_id.clone()),
        }
    }

    fn window_title(&self) -> Option<String> {
        match self {
            Self::Client(w) => w.window_title(),
            // No live client, and relaunch starts the app fresh — nothing to
            // truthfully report as the current title.
            Self::Suspended(_) => None,
        }
    }

    fn wants_ssd(&self) -> bool {
        match self {
            Self::Client(w) => w.wants_ssd(),
            Self::Suspended(_) => false,
        }
    }

    fn enter_fullscreen_configure(&self, size: Size<i32, Logical>) {
        if let Self::Client(w) = self {
            w.enter_fullscreen_configure(size);
        }
    }

    fn exit_fullscreen_configure(&self, saved_size: Size<i32, Logical>) {
        if let Self::Client(w) = self {
            w.exit_fullscreen_configure(saved_size);
        }
    }

    fn enter_fit_configure(&self, size: Size<i32, Logical>) {
        if let Self::Client(w) = self {
            w.enter_fit_configure(size);
        }
    }

    fn exit_fit_configure(&self, saved_size: Size<i32, Logical>) {
        if let Self::Client(w) = self {
            w.exit_fit_configure(saved_size);
        }
    }

    fn parent_surface(&self) -> Option<WlSurface> {
        match self {
            Self::Client(w) => w.parent_surface(),
            Self::Suspended(_) => None,
        }
    }

    fn is_modal(&self) -> bool {
        match self {
            Self::Client(w) => w.is_modal(),
            Self::Suspended(_) => false,
        }
    }

    fn is_widget(&self) -> bool {
        match self {
            Self::Client(w) => WindowExt::is_widget(w),
            Self::Suspended(_) => false,
        }
    }

    fn widget_is_immovable(&self) -> bool {
        match self {
            Self::Client(w) => WindowExt::widget_is_immovable(w),
            Self::Suspended(_) => false,
        }
    }

    fn takes_part_in_snapping(&self) -> bool {
        match self {
            Self::Client(w) => WindowExt::takes_part_in_snapping(w),
            Self::Suspended(s) => s.snap != Some(false),
        }
    }

    fn resize_on_border_rule(&self) -> Option<bool> {
        match self {
            Self::Client(w) => WindowExt::resize_on_border_rule(w),
            Self::Suspended(s) => s.resize_on_border,
        }
    }

    fn is_suspended(&self) -> bool {
        matches!(self, Self::Suspended(_))
    }
}

impl StageElement for StageWindow {
    fn size(&self) -> Size<i32, Logical> {
        match self {
            Self::Client(w) => StageElement::size(w),
            Self::Suspended(s) => s.size.get(),
        }
    }

    fn is_alive(&self) -> bool {
        IsAlive::alive(self)
    }

    fn is_child_of(&self, parent: &Self) -> bool {
        match (self, parent) {
            (Self::Client(w), Self::Client(p)) => StageElement::is_child_of(w, p),
            _ => false,
        }
    }
}
