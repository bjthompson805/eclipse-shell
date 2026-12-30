//! Undocking: a popout worth keeping open comes off the bar and floats.
//!
//! It's the same card on the same surface throughout. The pill in its top
//! margin is the handle: pulled, the card slides along the bar until it tears
//! free and follows the pointer; clicked, it drops just clear of the bar. Its
//! flares melt into round corners as it comes away. While it floats, only
//! the card takes the pointer and nothing takes the keyboard, so the desktop
//! works as if it weren't there. Back at the bar, by hand or by its bar item,
//! it's a popout again. A round X on its corner, shown while the pointer is
//! over the card, closes it where it is.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{cairo, gdk, glib, graphene};
use gtk4 as gtk;
use gtk4_layer_shell::{KeyboardMode, LayerShell};

use super::{flare, on_click, on_hover, Popout};
use crate::anim::{self, Tween, MORPH};
use crate::theme::{self, CREAM, DIM, ICON_DIM};
use crate::{config, hint};

/// The card coming away under the pointer, and gliding to a place by itself.
const TEAR_MS: f64 = 260.0;
const GLIDE_MS: f64 = 420.0;
/// Gliding back to the bar.
const DOCK_MS: f64 = 300.0;
const FADE_MS: f64 = 160.0;
/// How far the handle is pulled down before the card comes off the bar, how
/// close to the bar it goes back on, and where a click leaves it; before
/// scaling, as all of these.
const TEAR: f64 = 18.0;
const CATCH: f64 = 8.0;
const DROP: f64 = 22.0;
/// The strip along the card's top that drags it: the margin its content keeps.
const STRIP: f64 = 13.0;
const BADGE: f64 = 20.0;
/// The badge's centre, in from the card's corner.
const BADGE_IN: f64 = 4.0;
/// How far the shadow spreads; within what the card keeps from the edges.
const SPREAD: f64 = 12.0;

/// What a popout that can float has besides.
pub(super) struct Float {
    grip: gtk::DrawingArea,
    close: gtk::DrawingArea,
    shadow: gtk::DrawingArea,
    /// Holds the shadow and moves it: a widget whose own margins change is
    /// drawn anew, and the shadow is the dearest part to draw.
    shadow_slot: gtk::Box,
    /// 0 on the bar .. 1 free of it.
    freedom: Rc<RefCell<Tween>>,
    /// The same, for the card's drawing.
    pub(super) freed: Rc<Cell<f64>>,
    /// Going back and as good as there, so drawn as part of the bar: the
    /// glide's soft end would leave its top edge showing a while longer.
    pub(super) joined: Rc<Cell<bool>>,
    /// The card's top-left when free.
    at: Cell<(f64, f64)>,
    /// Its left when docked, and where it hangs under its bar item.
    dock_x: Cell<f64>,
    home_x: Cell<f64>,
    /// While dragged: where the card would be, had it followed all along.
    dragging: Cell<Option<(f64, f64)>>,
    /// Whether this drag has had it off the bar, so isn't a click, wherever
    /// it ends.
    pulled: Cell<bool>,
    /// How lit the handle is, and how visible the X.
    lit: Rc<RefCell<Tween>>,
    shown: Rc<RefCell<Tween>>,
    s: Cell<f64>,
}

impl Float {
    pub(super) fn new() -> Self {
        round_corners();
        let shadow = crate::canvas::builder().hexpand(true).build();
        let shadow_slot = gtk::Box::builder().halign(gtk::Align::Start).valign(gtk::Align::Start).can_target(false).visible(false).build();
        shadow_slot.append(&shadow);
        Self {
            grip: crate::canvas::builder().valign(gtk::Align::Start).build(),
            close: crate::canvas::builder().halign(gtk::Align::Start).valign(gtk::Align::Start).visible(false).build(),
            shadow,
            shadow_slot,
            freedom: Tween::closed(GLIDE_MS, MORPH),
            freed: Rc::default(),
            joined: Rc::default(),
            at: Cell::default(),
            dock_x: Cell::default(),
            home_x: Cell::default(),
            dragging: Cell::default(),
            pulled: Cell::default(),
            lit: Tween::closed(FADE_MS, MORPH),
            shown: Tween::closed(FADE_MS, MORPH),
            s: Cell::new(1.0),
        }
    }

    /// Takes down the handle's hint, which would stay behind as the card
    /// moves: unmapping what it's for does.
    fn drop_hint(&self) {
        self.grip.set_visible(false);
        self.grip.set_visible(true);
    }

    /// Goes under the card.
    pub(super) fn shadow(&self) -> &gtk::Box {
        &self.shadow_slot
    }

    /// Free of the bar, or on its way.
    fn free(&self) -> bool {
        self.freedom.borrow().target() > 0.0
    }
}

/// Clips the card's content to its round corners: the bottom ones on the bar,
/// all four off it.
fn round_corners() {
    thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
    let Some(display) = gdk::Display::default().filter(|_| !DONE.with(|d| d.replace(true))) else { return };
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&format!(
        "window.eclipse-shell scrolledwindow.curtain {{ border-radius: 0 0 {r}px {r}px; transition: border-radius {TEAR_MS}ms; }}
        window.eclipse-shell scrolledwindow.curtain.free {{ border-radius: {r}px; }}",
        r = config::get().launcher_radius
    ));
    gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
}

impl Popout {
    /// Whether it's off the bar.
    pub(super) fn floating(&self) -> bool {
        self.float.as_ref().is_some_and(Float::free)
    }

    /// Puts the handle, the X and the shadow around the card, and wires them.
    pub(super) fn wire_float(self: &Rc<Self>, layers: &gtk::Overlay, body: &gtk::DrawingArea) {
        let Some(float) = &self.float else { return };
        self.curtain.set_overflow(gtk::Overflow::Hidden);
        self.card.add_overlay(&float.grip);
        float.grip.set_cursor_from_name(Some("grab"));

        float.grip.set_draw_func({
            let popout = Rc::downgrade(self);
            move |_, cr, w, h| {
                let Some(p) = popout.upgrade() else { return };
                let Some(f) = &p.float else { return };
                let (s, lit) = (f.s.get(), f.lit.borrow().value);
                let (long, thick) = ((30.0 + 14.0 * lit) * s, 3.5 * s);
                theme::rounded_rect(cr, (f64::from(w) - long) / 2.0, (f64::from(h) - thick) / 2.0 + s, long, thick, thick / 2.0);
                theme::set_source(cr, if lit > 0.5 { CREAM.alpha(0.35 + 0.5 * lit) } else { DIM.alpha(0.55 + 0.9 * lit) });
                let _ = cr.fill();
            }
        });
        on_hover(&float.grip, {
            let popout = Rc::downgrade(self);
            move |inside| {
                if let Some(p) = popout.upgrade() {
                    p.light(inside);
                }
            }
        });
        hint::float_if(&float.grip, &self.hints, {
            let popout = Rc::downgrade(self);
            move || {
                let p = popout.upgrade().filter(|p| !p.floating() && p.float.as_ref().is_some_and(|f| f.dragging.get().is_none()))?;
                Some(hint::pill(p.scale(), "Pull or click to undock"))
            }
        });

        float.close.set_draw_func({
            let hovered = Rc::new(Cell::new(false));
            on_hover(&float.close, {
                let (hovered, close) = (hovered.clone(), float.close.downgrade());
                move |inside| {
                    hovered.set(inside);
                    close.upgrade().into_iter().for_each(|c| c.queue_draw());
                }
            });
            move |_, cr, w, h| draw_badge(cr, f64::from(w), f64::from(h), hovered.get())
        });
        float.close.update_property(&[gtk::accessible::Property::Label("Close")]);
        on_click(&float.close, {
            let popout = Rc::downgrade(self);
            move || popout.upgrade().into_iter().for_each(|p| p.shut())
        });
        layers.add_overlay(&float.close);

        float.shadow.set_draw_func({
            let popout = Rc::downgrade(self);
            move |_, cr, w, h| {
                let Some(spread) = popout.upgrade().and_then(|p| Some(SPREAD * p.float.as_ref()?.s.get())) else { return };
                draw_shadow(cr, f64::from(w), f64::from(h), spread);
            }
        });

        // The X comes and goes with the pointer: while the card floats, the
        // surface takes it only there.
        on_hover(layers, {
            let popout = Rc::downgrade(self);
            move |inside| {
                let Some(p) = popout.upgrade() else { return };
                let Some(f) = &p.float else { return };
                anim::animate_to(&f.close, &f.shown, if inside { 1.0 } else { 0.0 }, |close, t| close.set_opacity(t));
            }
        });
        // What the card covers changes with its content.
        body.connect_resize({
            let popout = Rc::downgrade(self);
            move |_, _, _| {
                let popout = popout.clone();
                glib::idle_add_local_once(move || popout.upgrade().into_iter().filter(|p| p.floating()).for_each(|p| p.place()));
            }
        });
        // It can be up while the wallpaper's colours change.
        theme::on_palette_change({
            let areas = [body, &float.grip, &float.close].map(|a| a.downgrade());
            move || areas.iter().filter_map(|a| a.upgrade()).for_each(|a| a.queue_draw())
        });
        // If its monitor goes away it may come back on another, which has its
        // own size and hasn't been told what takes the pointer.
        self.window.connect_realize({
            let popout = Rc::downgrade(self);
            move |window| {
                let Some(surface) = window.surface() else { return };
                let (popout, last) = (popout.clone(), Cell::new((0, 0)));
                surface.connect_layout(move |_, w, h| {
                    if last.replace((w, h)) == (w, h) {
                        return;
                    }
                    let popout = popout.clone();
                    glib::idle_add_local_once(move || popout.upgrade().into_iter().filter(|p| p.floating()).for_each(|p| p.place()));
                });
            }
        });
        // Or the surface is closed; then it opens anew.
        self.window.connect_close_request({
            let popout = Rc::downgrade(self);
            move |_| {
                if let Some(p) = popout.upgrade() {
                    p.open.set(false);
                    p.openness.borrow_mut().jump(0.0);
                    p.window.set_visible(false);
                    p.land();
                }
                glib::Propagation::Stop
            }
        });
        self.wire_drag(layers);
    }

    /// The drag is on the whole surface, which holds still while the card moves.
    fn wire_drag(self: &Rc<Self>, layers: &gtk::Overlay) {
        let drag = gtk::GestureDrag::new();
        drag.set_button(gdk::BUTTON_PRIMARY);
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        drag.connect_drag_begin({
            let popout = Rc::downgrade(self);
            move |drag, x, y| {
                let begun = popout.upgrade().is_some_and(|p| p.grab(x, y));
                drag.set_state(if begun { gtk::EventSequenceState::Claimed } else { gtk::EventSequenceState::Denied });
            }
        });
        drag.connect_drag_update({
            let popout = Rc::downgrade(self);
            move |_, dx, dy| popout.upgrade().into_iter().for_each(|p| p.drag_by(dx, dy))
        });
        drag.connect_drag_end({
            let popout = Rc::downgrade(self);
            move |drag, dx, dy| {
                let Some(p) = popout.upgrade() else { return };
                p.let_go(dx.hypot(dy) < 4.0 && released(drag));
            }
        });
        layers.add_controller(drag);
    }

    /// Takes hold of the card if (x, y) is on its handle.
    fn grab(self: &Rc<Self>, x: f64, y: f64) -> bool {
        let Some(f) = self.float.as_ref().filter(|_| self.open.get()) else { return false };
        let Some(layers) = self.window.child() else { return false };
        let on = |area: &gtk::DrawingArea| {
            let at = layers.compute_point(area, &graphene::Point::new(x as f32, y as f32));
            area.is_mapped() && at.is_some_and(|p| area.contains(f64::from(p.x()), f64::from(p.y())))
        };
        // The X lies over the strip's end.
        if on(&f.close) || !on(&f.grip) {
            return false;
        }
        // From where it is, even mid-glide.
        let here = self.position();
        f.dragging.set(Some(here));
        f.pulled.set(false);
        if f.free() {
            f.at.set(here);
            f.freedom.borrow_mut().jump(1.0);
        } else {
            f.dock_x.set(here.0);
        }
        f.grip.set_cursor_from_name(Some("grabbing"));
        f.drop_hint();
        self.light(true);
        true
    }

    fn drag_by(self: &Rc<Self>, dx: f64, dy: f64) {
        let Some(f) = &self.float else { return };
        let Some((x, y)) = f.dragging.get() else { return };
        // A click's jitter isn't a pull.
        if !f.free() && dx.hypot(dy) < 4.0 {
            return;
        }
        let s = f.s.get();
        let (x, y) = (x + dx, y + dy);
        let above = y - self.top.get();
        f.at.set((x, y));
        // On the bar it slides with the pointer, so it's right under it
        // whenever it comes off or goes back on.
        f.dock_x.set(self.within((x, y)).0);
        if !f.free() && above > TEAR * s {
            f.pulled.set(true);
            self.set_free(true, TEAR_MS);
        } else if f.free() && above < CATCH * s {
            self.set_free(false, TEAR_MS);
        } else {
            self.place();
        }
    }

    fn let_go(self: &Rc<Self>, click: bool) {
        let Some(f) = &self.float else { return };
        if f.dragging.take().is_none() {
            return;
        }
        f.grip.set_cursor_from_name(Some("grab"));
        self.light(f.grip.state_flags().contains(gtk::StateFlags::PRELIGHT));
        if click && !f.free() && !f.pulled.get() {
            f.at.set((f.dock_x.get(), self.top.get() + DROP * f.s.get()));
            return self.set_free(true, GLIDE_MS);
        }
        f.at.set(self.within(f.at.get()));
        self.place();
        self.take_input();
    }

    /// Sends a floating card back to where it hung.
    pub(super) fn dock(self: &Rc<Self>) {
        let Some(f) = &self.float else { return };
        // Without the monitor it was laid out for, there's no such place.
        if self.monitor.borrow().as_ref().is_some_and(|m| !m.is_valid()) {
            return self.shut();
        }
        f.dragging.set(None);
        f.dock_x.set(f.home_x.get());
        self.set_free(false, DOCK_MS);
    }

    fn set_free(self: &Rc<Self>, free: bool, ms: f64) {
        let Some(f) = &self.float else { return };
        f.freedom.borrow_mut().set_duration(ms);
        if free {
            self.curtain.add_css_class("free");
            f.close.set_visible(true);
            f.shadow_slot.set_visible(true);
        } else {
            self.curtain.remove_css_class("free");
            f.close.set_visible(false);
        }
        let popout = Rc::downgrade(self);
        anim::animate_to(&self.card, &f.freedom, if free { 1.0 } else { 0.0 }, move |_, _| {
            popout.upgrade().into_iter().for_each(|p| p.place());
        });
        self.take_input();
    }

    /// Back on the bar at once, for the next open.
    pub(super) fn land(&self) {
        let Some(f) = &self.float else { return };
        f.dragging.set(None);
        f.freedom.borrow_mut().jump(0.0);
        f.close.set_visible(false);
        self.curtain.remove_css_class("free");
        self.card.set_opacity(1.0);
        self.take_input();
        self.place();
    }

    /// Readies the float for an open at `left`, `s` big.
    pub(super) fn hang(&self, left: f64, s: f64) {
        let Some(f) = &self.float else { return };
        let px = |v: f64| (v * s).round() as i32;
        f.s.set(s);
        f.home_x.set(left);
        f.dock_x.set(left);
        f.grip.set_margin_top(self.curtain.margin_top());
        f.grip.set_margin_start(flare() as i32);
        f.grip.set_margin_end(flare() as i32);
        f.grip.set_content_height(px(STRIP));
        f.close.set_content_width(px(BADGE));
        f.close.set_content_height(px(BADGE));
        self.land();
    }

    /// Fades the card out where it floats.
    fn shut(self: &Rc<Self>) {
        self.open.set(false);
        self.animate(0.0);
    }

    /// Fades a floating card, `t` of the way to shown.
    pub(super) fn fade(&self, t: f64) {
        self.card.set_opacity(t);
        if let Some(f) = &self.float {
            f.shadow_slot.set_opacity(t);
            f.close.set_opacity(t.min(f.shown.borrow().value));
        }
        if t <= 0.0 {
            self.window.set_visible(false);
            self.land();
        }
    }

    pub(super) fn show_grip(&self, opacity: f64) {
        if let Some(f) = &self.float {
            f.grip.set_opacity(opacity);
        }
    }

    fn light(&self, on: bool) {
        let Some(f) = &self.float else { return };
        if on || f.dragging.get().is_none() {
            anim::animate_to(&f.grip, &f.lit, if on { 1.0 } else { 0.0 }, |grip, _| grip.queue_draw());
        }
    }

    /// The card's size, its flares included.
    fn size(&self) -> (f64, f64) {
        // A measurement counts the margins that place it. Text wraps, so the
        // height depends on the width.
        let w = self.card.measure(gtk::Orientation::Horizontal, -1).1;
        let h = self.card.measure(gtk::Orientation::Vertical, w).1 - self.card.margin_top();
        (f64::from(w - self.card.margin_start() - self.card.margin_end()), f64::from(h))
    }

    /// `at`, kept on the monitor and clear of its frame.
    fn within(&self, at: (f64, f64)) -> (f64, f64) {
        let s = self.float.as_ref().map_or(1.0, |f| f.s.get());
        // The surface covers its monitor, whichever that is by now.
        let screen = (f64::from(self.window.width()), f64::from(self.window.height()));
        let gap = config::get().frame_edge + SPREAD * s;
        keep_in(at, self.size(), screen, gap - flare(), self.top.get(), gap)
    }

    /// Where the card is now.
    fn position(&self) -> (f64, f64) {
        let top = self.top.get();
        let Some(f) = &self.float else { return (0.0, top) };
        let t = f.freedom.borrow().value;
        if t <= 0.0 {
            return (f.dock_x.get(), top);
        }
        let (x, y) = self.within(f.at.get());
        (f.dock_x.get() + (x - f.dock_x.get()) * t, top + (y - top) * t)
    }

    /// Puts the card, its X and its shadow where they belong.
    pub(super) fn place(&self) {
        let (x, y) = self.position();
        self.card.set_margin_top(y.round() as i32);
        let Some(f) = &self.float else { return };
        self.card.set_margin_start(x.round() as i32);
        let t = f.freedom.borrow().value;
        // Within a pixel of the bar it covers the bar's edge line; its top
        // corners are square again by 0.4 (see `body`).
        let joined = !f.free() && t < 0.4 && y - self.top.get() < 1.5;
        if (f.freed.replace(t), f.joined.replace(joined)) != (t, joined) {
            self.card.child().into_iter().for_each(|body| body.queue_draw());
        }
        f.shadow_slot.set_visible(t > 0.0);
        if t <= 0.0 {
            return;
        }
        let s = f.s.get();
        let (w, h) = self.size();
        // The body: the card less its flares and what covers the bar's edge.
        let (left, top) = (x + flare(), y + self.seam.get());
        let (right, bottom) = (x + w - flare(), y + h);
        let spread = SPREAD * s;
        f.shadow_slot.set_margin_start((left - spread).max(0.0).round() as i32);
        f.shadow_slot.set_margin_top((top - spread).max(0.0).round() as i32);
        f.shadow_slot.set_size_request((right - left + 2.0 * spread).round() as i32, (bottom - top + 2.0 * spread).round() as i32);
        f.shadow_slot.set_opacity(t);
        let badge = (right - (BADGE_IN + BADGE / 2.0) * s, top + (BADGE_IN - BADGE / 2.0) * s);
        f.close.set_margin_start(badge.0.max(0.0).round() as i32);
        f.close.set_margin_top(badge.1.max(0.0).round() as i32);
        if f.free() && f.dragging.get().is_none() {
            self.take_input();
        }
    }

    /// Floating, the surface takes the pointer only on the card and its X,
    /// and no keys; docked, everything, for a click off the card to close it.
    /// A drag under way keeps what it began with.
    fn take_input(&self) {
        let Some(f) = self.float.as_ref().filter(|f| f.dragging.get().is_none()) else { return };
        let keys = if f.free() { KeyboardMode::None } else { KeyboardMode::Exclusive };
        if self.window.keyboard_mode() != keys {
            self.window.set_keyboard_mode(keys);
        }
        let Some(surface) = self.window.surface() else { return };
        if !f.free() {
            return surface.set_input_region(None);
        }
        // Where it's going, not where it is on the way.
        let (x, y) = self.within(f.at.get());
        let (w, h) = self.size();
        let out = (BADGE / 2.0 - BADGE_IN) * f.s.get();
        let rect = |x: f64, y: f64, w: f64, h: f64| cairo::RectangleInt::new(x.floor() as i32, y.floor() as i32, w.ceil() as i32, h.ceil() as i32);
        let region = cairo::Region::create_rectangle(&rect(x + flare(), y + self.seam.get(), w - 2.0 * flare(), h - self.seam.get()));
        let badge = BADGE * f.s.get();
        let _ = region.union_rectangle(&rect(x + w - flare() + out - badge, y + self.seam.get() - out, badge, badge));
        surface.set_input_region(Some(&region));
    }
}

/// `at` moved so a `size` card there keeps `side` from the screen's sides,
/// `top` from its top and `bottom` from its bottom. One too big for that
/// keeps to the top left.
fn keep_in(at: (f64, f64), size: (f64, f64), screen: (f64, f64), side: f64, top: f64, bottom: f64) -> (f64, f64) {
    (at.0.min(screen.0 - size.0 - side).max(side), at.1.min(screen.1 - size.1 - bottom).max(top))
}

/// Whether `drag` ended by letting go, not by being cancelled.
fn released(drag: &gtk::GestureDrag) -> bool {
    drag.current_event().is_some_and(|e| matches!(e.event_type(), gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd))
}

/// The X's round badge, edged like the card.
fn draw_badge(cr: &cairo::Context, w: f64, h: f64, hovered: bool) {
    let palette = theme::palette();
    let border = config::get().frame_border_width;
    cr.arc(w / 2.0, h / 2.0, (w - border) / 2.0 - 0.5, 0.0, std::f64::consts::TAU);
    theme::set_source(cr, if hovered { palette.accent } else { palette.raised });
    let _ = cr.fill_preserve();
    cr.set_line_width(border);
    theme::set_source(cr, if hovered { palette.accent_lit } else { palette.edge });
    let _ = cr.stroke();
    let arm = w * 0.15;
    cr.set_line_width(w * 0.075);
    cr.set_line_cap(cairo::LineCap::Round);
    theme::set_source(cr, if hovered { CREAM } else { ICON_DIM });
    for side in [1.0, -1.0] {
        cr.move_to(w / 2.0 - arm, h / 2.0 - arm * side);
        cr.line_to(w / 2.0 + arm, h / 2.0 + arm * side);
    }
    let _ = cr.stroke();
}

/// The shadow round a body `spread` in from every side, as the frame's.
fn draw_shadow(cr: &cairo::Context, w: f64, h: f64, spread: f64) {
    let radius = config::get().launcher_radius;
    cr.set_line_width(1.0);
    for step in 0..spread as i32 {
        let out = f64::from(step) + 0.5;
        let falloff = 1.0 - out / spread;
        let (x, y) = (spread - out, spread - out);
        theme::rounded_rect(cr, x, y, w - 2.0 * x, h - 2.0 * y, radius + out);
        cr.set_source_rgba(0.0, 0.0, 0.0, config::get().shadow_strength * 0.5 * falloff * falloff);
        let _ = cr.stroke();
    }
}

#[cfg(test)]
mod tests {
    use super::keep_in;

    #[test]
    fn a_free_card_stays_on_the_screen() {
        let kept = |at, size| keep_in(at, size, (1920.0, 1200.0), 10.0, 50.0, 20.0);
        assert_eq!(kept((400.0, 300.0), (500.0, 400.0)), (400.0, 300.0));
        assert_eq!(kept((-80.0, 0.0), (500.0, 400.0)), (10.0, 50.0));
        assert_eq!(kept((1900.0, 1190.0), (500.0, 400.0)), (1410.0, 780.0));
        // Taller than there's room for: its handle stays in reach.
        assert_eq!(kept((400.0, 300.0), (500.0, 1300.0)), (400.0, 50.0));
    }
}
