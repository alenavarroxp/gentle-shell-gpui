//! A conversation image, larger: clicking a tool's screenshot or an image
//! sent with a message opens it over the tab on a dimmed scrim, fitted to it.
//! The wheel (with or without ⌘/Ctrl) and a pinch zoom around the pointer,
//! the buttons and `+`/`-` around the middle, `0` and the fit button fit it
//! again and a double-click on the image toggles between fitted and actual
//! size. Dragging moves it. Esc, the close button or a click on the scrim
//! around the image closes it.
//!
//! The zoom and pan math ([`Placement`]) follows the generative UI canvas'
//! (`genui::pointer`): a scale and an origin, zoomed keeping the point under
//! the anchor still.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::SessionView;
use crate::shared::button::ActionButton;
use crate::shared::{language, ui};

/// One zoom button or key press.
const STEP: f32 = 1.25;
/// The closest zoom: 16 screen pixels per image pixel (or the fit, if closer).
const MAX_SCALE: f32 = 16.;
/// Space left around a fitted image, in pixels.
const MARGIN: f32 = 24.;
/// How far a press moves before it is a drag rather than a click.
const DRAG_SLOP: f32 = 3.;

/// Where the image sits in the viewer: `image` is its size in its own
/// pixels, `scale` the screen pixels each of them takes, `origin` its
/// top-left corner in viewer pixels, `fit` the scale that shows it whole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Placement {
    pub(super) image: (f32, f32),
    pub(super) fit: f32,
    pub(super) scale: f32,
    pub(super) origin: (f32, f32),
}

impl Placement {
    /// The whole image in `view` less `margin` on every side, centered
    /// (`ObjectFit::Contain`): small images grow, large ones shrink.
    pub(super) fn fit(image: (f32, f32), view: (f32, f32), margin: f32) -> Self {
        let image = (image.0.max(1.), image.1.max(1.));
        let room = ((view.0 - 2. * margin).max(1.), (view.1 - 2. * margin).max(1.));
        let scale = (room.0 / image.0).min(room.1 / image.1);
        Self {
            image,
            fit: scale,
            scale,
            origin: (
                (view.0 - image.0 * scale) / 2.,
                (view.1 - image.1 * scale) / 2.,
            ),
        }
    }

    /// The farthest and closest scales: a quarter of the fit (or of actual
    /// size, if that is smaller) out, [`MAX_SCALE`] (or the fit) in.
    pub(super) fn limits(&self) -> (f32, f32) {
        (self.fit.min(1.) / 4., self.fit.max(MAX_SCALE))
    }

    /// Zoom by `factor`, within [`Self::limits`], keeping the image point
    /// under `anchor` (viewer pixels) where it is.
    pub(super) fn zoom_at(&mut self, factor: f32, anchor: (f32, f32)) {
        let (lo, hi) = self.limits();
        self.scale_to((self.scale * factor).clamp(lo, hi), anchor);
    }

    /// Zoom by `factor` around the middle of `view`.
    pub(super) fn zoom_center(&mut self, factor: f32, view: (f32, f32)) {
        self.zoom_at(factor, (view.0 / 2., view.1 / 2.));
    }

    fn scale_to(&mut self, scale: f32, anchor: (f32, f32)) {
        let k = scale / self.scale;
        self.origin = (
            anchor.0 - (anchor.0 - self.origin.0) * k,
            anchor.1 - (anchor.1 - self.origin.1) * k,
        );
        self.scale = scale;
    }

    /// The drawn size, in viewer pixels.
    pub(super) fn size(&self) -> (f32, f32) {
        (self.image.0 * self.scale, self.image.1 * self.scale)
    }

    /// Whether `at` (viewer pixels) is on the image.
    pub(super) fn contains(&self, at: (f32, f32)) -> bool {
        let (w, h) = self.size();
        (self.origin.0..=self.origin.0 + w).contains(&at.0)
            && (self.origin.1..=self.origin.1 + h).contains(&at.1)
    }

    /// Showing the image at its fit.
    pub(super) fn fitted(&self) -> bool {
        (self.scale - self.fit).abs() <= self.fit * 1e-3
    }

    /// A double-click at `anchor`: from the fit to actual size (to twice
    /// the fit when the fit is actual size) around it, otherwise back to
    /// the fit in `view`.
    pub(super) fn toggle(&mut self, anchor: (f32, f32), view: (f32, f32), margin: f32) {
        if self.fitted() {
            let target: f32 = if (self.fit - 1.).abs() < 1e-2 { 2. } else { 1. };
            let (lo, hi) = self.limits();
            self.scale_to(target.clamp(lo, hi), anchor);
        } else {
            *self = Self::fit(self.image, view, margin);
        }
    }
}

/// The image's own size in pixels, read from its header; `None` for a
/// format the header reader doesn't know, which the viewer then treats as
/// the viewer's own size.
fn natural_size(image: &Image) -> Option<(f32, f32)> {
    let size = imagesize::blob_size(&image.bytes).ok()?;
    (size.width > 0 && size.height > 0).then_some((size.width as f32, size.height as f32))
}

/// The open viewer.
pub(in crate::features::session) struct ImageViewer {
    image: Arc<Image>,
    natural: Option<(f32, f32)>,
    focus: FocusHandle,
    /// The focus to give back on close.
    previous_focus: Option<FocusHandle>,
    /// The viewer's bounds in the window, as last drawn.
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    placement: Option<Placement>,
    /// The viewer size the image was last fitted to.
    fitted_for: Option<(f32, f32)>,
    /// Zoomed or moved by hand: a resize no longer fits it again.
    touched: bool,
    drag: Option<Drag>,
}

/// A press on the viewer: where it went down, where the image was, whether
/// it moved past [`DRAG_SLOP`] yet and whether it landed on the image.
struct Drag {
    start: Point<Pixels>,
    origin: (f32, f32),
    moved: bool,
    on_image: bool,
}

impl ImageViewer {
    fn view_size(&self) -> Option<(f32, f32)> {
        self.bounds
            .get()
            .map(|b| (f32::from(b.size.width), f32::from(b.size.height)))
    }

    /// `position` (window pixels) in viewer pixels.
    fn local(&self, position: Point<Pixels>) -> (f32, f32) {
        let origin = self
            .bounds
            .get()
            .map_or(point(px(0.), px(0.)), |b| b.origin);
        (
            f32::from(position.x - origin.x),
            f32::from(position.y - origin.y),
        )
    }

    /// Fit the image the first time the viewer's size is known, and again
    /// on a resize until it is zoomed or moved by hand.
    /// `window` is the window size, used until the viewer has been laid out.
    fn place(&mut self, window: Option<(f32, f32)>) {
        let Some(view) = self.view_size().or(window) else {
            return;
        };
        if self.placement.is_none() || (!self.touched && self.fitted_for != Some(view)) {
            self.placement = Some(Placement::fit(self.natural.unwrap_or(view), view, MARGIN));
            self.fitted_for = Some(view);
        }
    }

    fn fit(&mut self) {
        self.touched = false;
        self.fitted_for = None;
        self.placement = None;
        self.place(None);
    }

    fn zoom_center(&mut self, factor: f32) {
        if let (Some(view), Some(p)) = (self.view_size(), self.placement.as_mut()) {
            p.zoom_center(factor, view);
            self.touched = true;
        }
    }
}

impl SessionView {
    /// Show `image` larger, over the tab, with the keyboard.
    pub(in crate::features::session) fn open_image_viewer(
        &mut self,
        image: Arc<Image>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        let previous_focus = window.focused(cx);
        window.focus(&focus, cx);
        self.live.image_viewer = Some(ImageViewer {
            natural: natural_size(&image),
            image,
            focus,
            previous_focus,
            bounds: Rc::default(),
            placement: None,
            fitted_for: None,
            touched: false,
            drag: None,
        });
        cx.notify();
    }

    /// Close the viewer, giving the keyboard back; whether one was open.
    pub(in crate::features::session) fn close_image_viewer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(viewer) = self.live.image_viewer.take() else {
            return false;
        };
        if viewer.focus.contains_focused(window, cx) {
            let target = viewer
                .previous_focus
                .unwrap_or_else(|| self.keyboard_target(cx));
            window.focus(&target, cx);
        }
        cx.notify();
        true
    }

    fn image_viewer_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = &event.keystroke.modifiers;
        if m.alt || m.function {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.escape_closes_over(cx);
            self.close_image_viewer(window, cx);
            cx.stop_propagation();
            return;
        }
        let Some(viewer) = self.live.image_viewer.as_mut() else {
            return;
        };
        match key {
            "+" | "=" => viewer.zoom_center(STEP),
            "-" => viewer.zoom_center(1. / STEP),
            "0" => viewer.fit(),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The open viewer, over the whole tab.
    pub(in crate::features::session) fn render_image_viewer(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let viewer = self.live.image_viewer.as_mut()?;
        let size = window.viewport_size();
        viewer.place(Some((f32::from(size.width), f32::from(size.height))));
        let placement = viewer.placement;
        let dragging = viewer.drag.as_ref().is_some_and(|d| d.moved);
        let bounds = viewer.bounds.clone();
        let image = viewer.image.clone();
        let entity = cx.entity_id();
        let control = |id: &'static str, icon: IconName, tip: String| {
            ActionButton::new(id)
                .debug_selector(|| id.into())
                .ghost()
                .xsmall()
                .text_color(ui::muted())
                .icon(Icon::new(icon))
                .tooltip(tip)
        };
        let percent = placement.map_or(100., |p| (p.scale * 100.).round());
        let toolbar = h_flex()
            .absolute()
            .top_2()
            .right_2()
            .p_0p5()
            .gap_0p5()
            .items_center()
            .rounded_lg()
            .bg(ui::popover_bg())
            .border_1()
            .border_color(ui::border())
            .shadow_sm()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                control(
                    "image-viewer-zoom-out",
                    IconName::ZoomOut,
                    language::text(cx, "session.image_viewer.zoom_out"),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(viewer) = this.live.image_viewer.as_mut() {
                        viewer.zoom_center(1. / STEP);
                    }
                    cx.notify();
                })),
            )
            .child(
                h_flex()
                    .debug_selector(|| "image-viewer-percent".into())
                    .justify_center()
                    .min_w(rems(44. / 16.))
                    .text_size(rems(12. / 16.))
                    .text_color(ui::muted())
                    .child(format!("{percent}%")),
            )
            .child(
                control(
                    "image-viewer-zoom-in",
                    IconName::ZoomIn,
                    language::text(cx, "session.image_viewer.zoom_in"),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(viewer) = this.live.image_viewer.as_mut() {
                        viewer.zoom_center(STEP);
                    }
                    cx.notify();
                })),
            )
            .child(
                control(
                    "image-viewer-fit",
                    IconName::Scan,
                    language::text(cx, "session.image_viewer.fit"),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(viewer) = this.live.image_viewer.as_mut() {
                        viewer.fit();
                    }
                    cx.notify();
                })),
            )
            .child(
                control(
                    "image-viewer-close",
                    IconName::Close,
                    language::text(cx, "session.image_viewer.close"),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.close_image_viewer(window, cx);
                })),
            );
        let root = div()
            .id("image-viewer")
            .debug_selector(|| "image-viewer".into())
            .role(Role::Group)
            .aria_label(language::text(cx, "session.image_viewer.label"))
            .absolute()
            .inset_0()
            .occlude()
            .overflow_hidden()
            .bg(ui::backdrop())
            .track_focus(&viewer.focus)
            .when(dragging, |d| d.cursor(CursorStyle::ClosedHand))
            .on_key_down(cx.listener(Self::image_viewer_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let Some(viewer) = this.live.image_viewer.as_mut() else {
                        return;
                    };
                    let at = viewer.local(event.position);
                    let view = viewer.view_size();
                    let Some(placement) = viewer.placement.as_mut() else {
                        return;
                    };
                    let on_image = placement.contains(at);
                    if event.click_count == 2 && on_image {
                        if let Some(view) = view {
                            placement.toggle(at, view, MARGIN);
                            viewer.touched = true;
                        }
                        viewer.drag = None;
                    } else {
                        viewer.drag = Some(Drag {
                            start: event.position,
                            origin: placement.origin,
                            moved: false,
                            on_image,
                        });
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let Some(viewer) = this.live.image_viewer.as_mut() else {
                    return;
                };
                let Some(drag) = viewer.drag.as_mut() else {
                    return;
                };
                if event.pressed_button != Some(MouseButton::Left) {
                    viewer.drag = None;
                    cx.notify();
                    return;
                }
                let dx = f32::from(event.position.x - drag.start.x);
                let dy = f32::from(event.position.y - drag.start.y);
                if !drag.moved && dx.hypot(dy) < DRAG_SLOP {
                    return;
                }
                drag.moved = true;
                let origin = drag.origin;
                if let Some(p) = viewer.placement.as_mut() {
                    p.origin = (origin.0 + dx, origin.1 + dy);
                    viewer.touched = true;
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, window, cx| {
                    let Some(drag) = this
                        .live
                        .image_viewer
                        .as_mut()
                        .and_then(|viewer| viewer.drag.take())
                    else {
                        return;
                    };
                    // A click on the scrim, not on the image: close.
                    if !drag.moved && !drag.on_image {
                        this.close_image_viewer(window, cx);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if let Some(viewer) = this.live.image_viewer.as_mut() {
                        viewer.drag = None;
                    }
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                let line = window.line_height();
                let zoom = event.modifiers.secondary(cx)
                    || matches!(event.delta, ScrollDelta::Lines(_));
                let Some(viewer) = this.live.image_viewer.as_mut() else {
                    return;
                };
                let at = viewer.local(event.position);
                let delta = event.delta.pixel_delta(line);
                if let Some(p) = viewer.placement.as_mut() {
                    if zoom {
                        // A mouse wheel, or ⌘/Ctrl with a trackpad: zoom.
                        let factor = (1. + f32::from(delta.y) / 300.).clamp(0.5, 2.);
                        p.zoom_at(factor, at);
                    } else {
                        // A trackpad's two fingers: move.
                        p.origin = (
                            p.origin.0 + f32::from(delta.x),
                            p.origin.1 + f32::from(delta.y),
                        );
                    }
                    viewer.touched = true;
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .on_pinch(cx.listener(|this, event: &PinchEvent, _, cx| {
                if let Some(viewer) = this.live.image_viewer.as_mut() {
                    let at = viewer.local(event.position);
                    if let Some(p) = viewer.placement.as_mut() {
                        p.zoom_at(1. + event.delta, at);
                        viewer.touched = true;
                    }
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                canvas(
                    move |drawn, window, _| {
                        if bounds.get() != Some(drawn) {
                            bounds.set(Some(drawn));
                            // Laid out before the size was known: fit it in
                            // the next frame.
                            window.on_next_frame(move |_, cx| cx.notify(entity));
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .when_some(placement, |d, p| {
                let (w, h) = p.size();
                d.child(
                    div()
                        .debug_selector(|| "image-viewer-image".into())
                        .absolute()
                        .left(px(p.origin.0))
                        .top(px(p.origin.1))
                        .w(px(w))
                        .h(px(h))
                        .when(!dragging, |d| d.cursor(CursorStyle::OpenHand))
                        .child(img(image).size_full().object_fit(ObjectFit::Contain)),
                )
            })
            .child(toolbar);
        Some(deferred(root).with_priority(2).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::Placement;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn fit_shows_the_whole_image_centered() {
        // Wide image in a tall viewer: the width decides.
        let p = Placement::fit((400., 100.), (200., 300.), 0.);
        assert!(close(p.scale, 0.5));
        assert!(close(p.fit, 0.5));
        assert_eq!(p.size(), (200., 50.));
        assert!(close(p.origin.0, 0.) && close(p.origin.1, 125.));
        // Tall image: the height decides; the margin is kept on every side.
        let p = Placement::fit((100., 400.), (300., 220.), 10.);
        assert!(close(p.scale, 0.5));
        assert!(close(p.origin.0, 125.) && close(p.origin.1, 10.));
        // A small image grows to the viewer (contain).
        let p = Placement::fit((10., 10.), (100., 50.), 0.);
        assert!(close(p.scale, 5.));
    }

    #[test]
    fn zoom_keeps_the_point_under_the_anchor_still() {
        let mut p = Placement::fit((400., 300.), (400., 300.), 0.);
        let anchor = (100., 50.);
        let before = (
            (anchor.0 - p.origin.0) / p.scale,
            (anchor.1 - p.origin.1) / p.scale,
        );
        p.zoom_at(2., anchor);
        assert!(close(p.scale, 2.));
        let after = (
            (anchor.0 - p.origin.0) / p.scale,
            (anchor.1 - p.origin.1) / p.scale,
        );
        assert!(close(before.0, after.0) && close(before.1, after.1));
    }

    #[test]
    fn zoom_is_clamped() {
        let mut p = Placement::fit((400., 300.), (400., 300.), 0.);
        for _ in 0..100 {
            p.zoom_at(2., (10., 10.));
        }
        assert!(close(p.scale, p.limits().1));
        assert!(close(p.limits().1, 16.));
        for _ in 0..100 {
            p.zoom_at(0.5, (10., 10.));
        }
        assert!(close(p.scale, p.limits().0));
        assert!(close(p.limits().0, 0.25));
    }

    #[test]
    fn zoom_center_anchors_the_middle() {
        let mut p = Placement::fit((400., 300.), (400., 300.), 0.);
        p.zoom_center(2., (400., 300.));
        assert!(close(p.origin.0, -200.) && close(p.origin.1, -150.));
    }

    #[test]
    fn a_double_click_toggles_fit_and_actual_size() {
        let mut p = Placement::fit((800., 600.), (400., 300.), 0.);
        assert!(p.fitted());
        p.toggle((200., 150.), (400., 300.), 0.);
        assert!(close(p.scale, 1.));
        assert!(!p.fitted());
        p.toggle((0., 0.), (400., 300.), 0.);
        assert!(p.fitted());
        assert_eq!(p, Placement::fit((800., 600.), (400., 300.), 0.));
    }

    #[test]
    fn contains_is_the_drawn_image() {
        let p = Placement::fit((400., 100.), (200., 300.), 0.);
        assert!(p.contains((100., 150.)));
        assert!(!p.contains((100., 10.)), "the scrim above it");
    }
}
