//! What a rule with `capture = false` hides: drawn on the screen, and left out
//! of every picture that leaves the compositor, with a black box in its place.
//!
//! The mark travels with the element, and both ends are closed. A client's
//! surfaces become elements only through [`client_elements`], which takes the
//! rules' answer as a [`Hidden`], and a picture is rendered only from
//! [`CaptureElements`], which leaves out what is marked.

use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::element::utils::{Relocate, RelocateRenderElement};
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer, Physical, Point, Rectangle, Scale, Transform};

use super::elements::OutputRenderElements;
use super::renderer::DriftRenderer;
use crate::state::Hidden;

/// Sets the box's id apart from the id of what it stands for.
const BOX_NAMESPACE: usize = usize::MAX;

/// An element that is on the screen and in no capture. To the screen it is the
/// element itself, down to its damage and its storage for direct scan-out.
pub struct Uncaptured<R: DriftRenderer> {
    element: Box<OutputRenderElements<R>>,
    /// What captures show in its place, where it was drawn already.
    stand_in: Option<Box<OutputRenderElements<R>>>,
}

impl<R: DriftRenderer> Uncaptured<R> {
    /// Marks `element`, unless it is already.
    pub(super) fn wrap(element: OutputRenderElements<R>) -> OutputRenderElements<R> {
        match element {
            marked @ OutputRenderElements::Uncaptured(_) => marked,
            element => OutputRenderElements::Uncaptured(Self {
                element: Box::new(element),
                stand_in: None,
            }),
        }
    }

    /// Moves the element only: a box gets its place once the run has its own.
    pub(super) fn nudge(&mut self, by: Point<i32, Physical>) {
        self.element.nudge(by);
    }
}

impl<R: DriftRenderer> Element for Uncaptured<R> {
    fn id(&self) -> &Id {
        self.element.id()
    }
    fn current_commit(&self) -> CommitCounter {
        self.element.current_commit()
    }
    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.element.location(scale)
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        self.element.src()
    }
    fn transform(&self) -> Transform {
        self.element.transform()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.element.geometry(scale)
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.element.damage_since(scale, commit)
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.element.opaque_regions(scale)
    }
    fn alpha(&self) -> f32 {
        self.element.alpha()
    }
    fn kind(&self) -> Kind {
        self.element.kind()
    }
    fn is_framebuffer_effect(&self) -> bool {
        self.element.is_framebuffer_effect()
    }
}

impl<R: DriftRenderer> RenderElement<R> for Uncaptured<R>
where
    OutputRenderElements<R>: RenderElement<R>,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        self.element
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }

    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        self.element.underlying_storage(renderer)
    }

    fn capture_framebuffer(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &UserDataMap,
    ) -> Result<(), R::Error> {
        self.element.capture_framebuffer(frame, src, dst, cache)
    }
}

/// The elements of clients' surfaces. They come out only as
/// [`OutputRenderElements`], marked where they are hidden from captures.
pub(super) struct ClientElements<R: DriftRenderer>(Vec<ClientElement<R>>);

struct ClientElement<R: DriftRenderer> {
    element: WaylandSurfaceRenderElement<R>,
    hidden: bool,
}

/// What smithay collects the elements through, hidden until
/// [`client_elements`] says otherwise.
impl<R: DriftRenderer> From<WaylandSurfaceRenderElement<R>> for ClientElement<R> {
    fn from(element: WaylandSurfaceRenderElement<R>) -> Self {
        Self {
            element,
            hidden: true,
        }
    }
}

impl<R: DriftRenderer> ClientElements<R> {
    pub(super) fn none() -> Self {
        Self(Vec::new())
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    pub(super) fn append(&mut self, more: Self) {
        self.0.extend(more.0);
    }

    pub(super) fn map(
        self,
        mut draw: impl FnMut(WaylandSurfaceRenderElement<R>) -> OutputRenderElements<R>,
    ) -> impl Iterator<Item = OutputRenderElements<R>> {
        self.0
            .into_iter()
            .map(move |ClientElement { element, hidden }| {
                let element = draw(element);
                if hidden {
                    Uncaptured::wrap(element)
                } else {
                    element
                }
            })
    }
}

/// The elements of `surface` and its subsurfaces.
#[allow(clippy::disallowed_methods)] // the one place that may: it marks what is hidden
pub(super) fn client_elements<R: DriftRenderer>(
    renderer: &mut R,
    surface: &WlSurface,
    location: Point<i32, Physical>,
    scale: Scale<f64>,
    alpha: f32,
    kind: Kind,
    hidden: Hidden,
) -> ClientElements<R> {
    let mut elements: Vec<ClientElement<R>> =
        render_elements_from_surface_tree(renderer, surface, location, scale, alpha, kind);
    for element in &mut elements {
        element.hidden = hidden.yes();
    }
    ClientElements(elements)
}

/// The black box captures show over `rect`, in place of what `id` names. Its
/// commit never changes, so what goes on inside is no damage to a recorder.
pub(super) fn black_box<R: DriftRenderer>(
    id: &Id,
    rect: Rectangle<i32, Physical>,
) -> OutputRenderElements<R> {
    OutputRenderElements::Solid(SolidColorRenderElement::new(
        id.namespaced(BOX_NAMESPACE),
        rect,
        CommitCounter::default(),
        Color32F::BLACK,
        Kind::Unspecified,
    ))
}

/// Marks the `count` elements of `target` from `start`, the run of one window
/// or panel at its final place. The first `popups` of them leave nothing in
/// captures, the rest one black box over `rect`.
pub(super) fn hide_run<R: DriftRenderer>(
    target: &mut Vec<OutputRenderElements<R>>,
    start: usize,
    count: usize,
    popups: usize,
    id: &Id,
    rect: Rectangle<i32, Physical>,
) {
    let run = target.split_off(start);
    target.extend(run.into_iter().enumerate().map(|(i, element)| {
        if i >= count {
            return element;
        }
        let mut element = Uncaptured::wrap(element);
        if i == popups
            && let OutputRenderElements::Uncaptured(marked) = &mut element
        {
            marked.stand_in = Some(Box::new(black_box(id, rect)));
        }
        element
    }));
}

/// What a picture that leaves the compositor is drawn from: the composed
/// elements, less what a rule hides.
pub(super) struct CaptureElements<'a, R: DriftRenderer>(
    Vec<RelocateRenderElement<&'a OutputRenderElements<R>>>,
);

impl<'a, R: DriftRenderer> CaptureElements<'a, R> {
    /// `elements` moved by `offset`, without the cursor's unless
    /// `paint_cursors`.
    pub(super) fn new(
        elements: impl IntoIterator<Item = &'a OutputRenderElements<R>>,
        paint_cursors: bool,
        offset: Point<i32, Physical>,
    ) -> Self {
        let shown = elements.into_iter().filter_map(|element| match element {
            OutputRenderElements::Uncaptured(marked) => marked.stand_in.as_deref(),
            OutputRenderElements::Cursor(_) | OutputRenderElements::CursorSurface(_)
                if !paint_cursors =>
            {
                None
            }
            element => Some(element),
        });
        Self(
            shown
                .map(|e| RelocateRenderElement::from_element(e, offset, Relocate::Relative))
                .collect(),
        )
    }

    pub(super) fn as_slice(&self) -> &[RelocateRenderElement<&'a OutputRenderElements<R>>] {
        &self.0
    }
}
