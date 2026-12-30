//! A popout: a card dropping from the bar on its own full-screen overlay
//! surface. A click off the card or Escape closes it. The card is
//! part of the frame: it hangs from the bar, flaring into it, with the
//! frame's edge line running round it, and opens by growing down out of the
//! bar on a springy curve. A clip grows over the content, which keeps its full
//! size, and the content fades in over the first quarter.
//!
//! The ones worth keeping open can be undocked (see [`float`]).

mod float;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4 as gtk;
use gtk4_layer_shell::{KeyboardMode, LayerShell};

use crate::anim::{self, Easing, Tween};
use crate::theme::{self, DIM, TextStyle};
use crate::{config, hint, hyprland, mark, notch, overlay};

const OPEN_MS: f64 = 500.0;
const CLOSE_MS: f64 = 420.0;
/// A springy curve; its overshoot is clipped to the content's height,
/// so it reads as a quick reveal that eases into place.
const SPATIAL: Easing = Easing::Bezier(0.38, 1.21, 0.22, 1.0);
const LINEAR: Easing = Easing::Bezier(0.0, 0.0, 1.0, 1.0);
/// How far a card's content keeps from its sides.
const INSET: f64 = 16.0;
/// Radius of the concave corners where the card flares into the bar.
fn flare() -> f64 {
    config::get().frame_radius
}

/// Where the card sits along the bar.
#[derive(Clone, Copy)]
pub enum Anchor {
    /// Against the right end of the bar.
    Right,
    /// Centred under this x (logical px from the monitor's left edge),
    /// kept on screen.
    Under(f64),
}

pub struct Popout {
    window: gtk::ApplicationWindow,
    card: gtk::Overlay,
    /// The card's distance below its own top to the bar's edge line, shared
    /// with its drawing.
    seam: Rc<Cell<f64>>,
    /// Clips the content during the reveal; holds it once open.
    curtain: gtk::ScrolledWindow,
    /// Hover hints float here, over the card.
    hints: gtk::Fixed,
    openness: Rc<RefCell<Tween>>,
    open: Cell<bool>,
    /// Which [`Popout::while_open`] timer is current; an older one stops.
    timer: Cell<u32>,
    monitor: RefCell<Option<gdk::Monitor>>,
    /// The monitor to open on next, set while floating on another.
    next_monitor: RefCell<Option<gdk::Monitor>>,
    /// For a popout that can be undocked.
    float: Option<float::Float>,
    /// The card's resting distance from the top of the screen.
    top: Cell<f64>,
    /// Pane mode: the content goes here instead, at this scale (see [`Popout::pane`]).
    pane: Option<(gtk::Box, Cell<f64>)>,
}

impl Popout {
    pub fn new(app: &gtk::Application, namespace: &str) -> Rc<Self> {
        Self::build(app, namespace, None)
    }

    /// A popout that can be pulled off the bar to stay open.
    pub fn undockable(app: &gtk::Application, namespace: &str) -> Rc<Self> {
        Self::build(app, namespace, Some(float::Float::new()))
    }

    fn build(app: &gtk::Application, namespace: &str, float: Option<float::Float>) -> Rc<Self> {
        let window = overlay::window(app, namespace, KeyboardMode::Exclusive);
        // The popout animates itself; Hyprland's own layer animations would
        // pop it open and leave a ghost fading out after it closes.
        let namespace = namespace.to_owned();
        hyprland::keep(move || hyprland::eval(&format!("hl.layer_rule({{ name = \"{namespace}-noanim\", match = {{ namespace = \"{namespace}\" }}, no_anim = true }})")));

        let catcher = crate::canvas::new();
        let seam = Rc::new(Cell::new(0.0));
        let card = gtk::Overlay::builder().valign(gtk::Align::Start).build();
        let (freed, joined) = float.as_ref().map(|f| (f.freed.clone(), f.joined.clone())).unwrap_or_default();
        let body = body(seam.clone(), freed, joined);
        card.set_child(Some(&body));
        let curtain = curtain();
        curtain.set_margin_start(flare() as i32);
        curtain.set_margin_end(flare() as i32);
        card.add_overlay(&curtain);
        card.set_measure_overlay(&curtain, true);
        let layers = gtk::Overlay::new();
        layers.set_child(Some(&catcher));
        if let Some(float) = &float {
            layers.add_overlay(float.shadow());
        }
        layers.add_overlay(&card);
        window.set_child(Some(&layers));

        let popout = Rc::new(Self {
            window,
            card,
            seam,
            curtain,
            hints: hint::layer(),
            openness: Tween::closed(OPEN_MS, LINEAR),
            open: Cell::new(false),
            timer: Cell::new(0),
            monitor: RefCell::default(),
            next_monitor: RefCell::default(),
            float,
            top: Cell::new(0.0),
            pane: None,
        });
        popout.wire_float(&layers, &body);
        layers.add_overlay(&popout.hints);

        let click = gtk::GestureClick::new();
        click.connect_released({
            let popout = Rc::downgrade(&popout);
            move |_, _, _, _| popout.upgrade().into_iter().for_each(|p| p.hide())
        });
        catcher.add_controller(click);

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let popout = Rc::downgrade(&popout);
            move |_, key, _, _| {
                if key != gdk::Key::Escape {
                    return glib::Propagation::Proceed;
                }
                popout.upgrade().into_iter().for_each(|p| p.hide());
                glib::Propagation::Stop
            }
        });
        popout.window.add_controller(keys);
        popout
    }

    /// A popout whose content shows in `holder`, somewhere else's surface
    /// (a sidebar pane), at `scale`. Showing it only marks it open; hiding it
    /// also empties the holder.
    /// Its hover hints float on `hints`, over the holder.
    pub fn pane(app: &gtk::Application, holder: &gtk::Box, hints: &gtk::Fixed, scale: f64) -> Rc<Self> {
        let window = gtk::ApplicationWindow::builder().application(app).build();
        Rc::new(Self {
            window,
            card: gtk::Overlay::new(),
            seam: Rc::default(),
            curtain: curtain(),
            hints: hints.clone(),
            openness: Tween::closed(OPEN_MS, LINEAR),
            open: Cell::new(false),
            timer: Cell::new(0),
            monitor: RefCell::default(),
            next_monitor: RefCell::default(),
            float: None,
            top: Cell::new(0.0),
            pane: Some((holder.clone(), Cell::new(scale))),
        })
    }

    /// A pane's scale, for its next build.
    pub fn set_pane_scale(&self, scale: f64) {
        if let Some((_, s)) = &self.pane {
            s.set(scale);
        }
    }

    pub fn set_monitor(&self, monitor: Option<gdk::Monitor>) {
        *self.next_monitor.borrow_mut() = monitor.clone();
        // One that can float may be open while the focus moves elsewhere; it
        // stays where it is, at that monitor's scale.
        if self.float.is_none() || !self.window.is_visible() {
            *self.monitor.borrow_mut() = monitor;
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.get()
    }

    /// Hands `owner` to `f` every `tick`, with a count from 1, until the
    /// popout closes. Call it on each open: it replaces the last one's timer.
    pub fn while_open<T: 'static>(self: &Rc<Self>, owner: &Rc<T>, tick: Duration, f: impl Fn(Rc<T>, u32) + 'static) {
        let timer = self.timer.get() + 1;
        self.timer.set(timer);
        let (popout, owner) = (Rc::downgrade(self), Rc::downgrade(owner));
        let ticks = Cell::new(0);
        glib::timeout_add_local(tick, move || match (popout.upgrade(), owner.upgrade()) {
            (Some(p), Some(o)) if p.open.get() && p.timer.get() == timer => {
                ticks.set(ticks.get() + 1);
                f(o, ticks.get());
                glib::ControlFlow::Continue
            }
            _ => glib::ControlFlow::Break,
        });
    }

    /// The connector of the monitor the popout opens on next, e.g. "eDP-1".
    pub fn connector(&self) -> Option<String> {
        self.monitor.borrow().as_ref().and_then(|m| m.connector()).map(String::from)
    }

    /// Logical width of the monitor the popout opens on next.
    pub fn monitor_width(&self) -> i32 {
        self.monitor.borrow().as_ref().map_or(1920, |m| m.geometry().width())
    }

    /// The content scale on the monitor the popout opens on next.
    pub fn scale(&self) -> f64 {
        if let Some((_, s)) = &self.pane {
            return s.get();
        }
        config::bar_scale(self.monitor.borrow().as_ref().map_or(1080, notch::height))
    }

    /// The layer for hover hints over the card; see [`hint::float_below`].
    pub fn hints(&self) -> &gtk::Fixed {
        &self.hints
    }

    pub fn set_content(&self, content: &impl IsA<gtk::Widget>) {
        match &self.pane {
            Some((holder, _)) => {
                while let Some(child) = holder.first_child() {
                    holder.remove(&child);
                }
                holder.append(content);
            }
            None => self.curtain.set_child(Some(content)),
        }
    }

    pub fn show(self: &Rc<Self>, anchor: Anchor) {
        if self.pane.is_some() {
            self.open.set(true);
            return;
        }
        let monitor = self.monitor.borrow().clone();
        let s = self.scale();
        self.window.set_monitor(monitor.as_ref());
        // The card starts a little above the bar's edge line so it covers it.
        let line = config::get().frame_edge + config::get().bar_height * s + monitor.as_ref().map_or(0.0, notch::strip);
        let top = (line - 2.0).floor();
        self.top.set(top);
        self.seam.set(line - top);
        self.curtain.set_margin_top((line - top).ceil() as i32);

        // The flares stick out past the body, which keeps this far in.
        let inset = config::get().frame_edge + 12.0 * s - flare();
        match anchor {
            Anchor::Right => {
                self.card.set_halign(gtk::Align::End);
                self.card.set_margin_start(0);
                self.card.set_margin_end(inset.round() as i32);
            }
            Anchor::Under(x) => {
                let screen = monitor.as_ref().map_or(1920, |m| m.geometry().width());
                // A measurement counts the widget's own margins, so clear the
                // last open's offset first.
                self.card.set_margin_start(0);
                self.card.set_margin_end(0);
                let width = self.card.measure(gtk::Orientation::Horizontal, -1).1;
                let left = (x - f64::from(width) / 2.0).clamp(inset, (f64::from(screen - width) - inset).max(inset));
                self.card.set_halign(gtk::Align::Start);
                self.card.set_margin_end(0);
                self.card.set_margin_start(left.round() as i32);
                self.hang(left.round(), s);
            }
        }

        self.open.set(true);
        if self.window.is_visible() {
            return self.animate(1.0);
        }
        // A window that's only now appearing takes a few frames to reach the
        // screen; start growing once it's there, or the start is lost.
        self.frame(0.0);
        self.window.present();
        let popout = Rc::downgrade(self);
        let frames = Cell::new(0);
        self.window.add_tick_callback(move |window, _| {
            if !window.is_mapped() || frames.replace(frames.get() + 1) < 2 {
                return glib::ControlFlow::Continue;
            }
            if let Some(p) = popout.upgrade().filter(|p| p.open.get()) {
                p.animate(1.0);
            }
            glib::ControlFlow::Break
        });
    }

    /// Closes it, or puts it back on the bar if it's floating.
    pub fn hide(self: &Rc<Self>) {
        if self.open.get() && self.floating() {
            return self.dock();
        }
        if let Some((holder, _)) = &self.pane {
            self.open.set(false);
            while let Some(child) = holder.first_child() {
                holder.remove(&child);
            }
            return;
        }
        if self.open.replace(false) {
            self.animate(0.0);
        }
    }

    fn animate(self: &Rc<Self>, target: f64) {
        self.openness.borrow_mut().set_duration(if target > 0.0 { OPEN_MS } else { CLOSE_MS });
        let popout = Rc::downgrade(self);
        anim::animate_to(&self.card, &self.openness, target, move |_, t| {
            if let Some(popout) = popout.upgrade() {
                popout.frame(t);
            }
        });
    }

    /// Draws the card `t` of the way open.
    fn frame(&self, t: f64) {
        if self.floating() && !self.open.get() {
            self.fade(t);
            return self.catch_up();
        }
        // Opening springs out; closing retracts on a plain ease-out.
        let opening = self.openness.borrow().target() > 0.0;
        let reveal = if opening { SPATIAL.apply(t) } else { 1.0 - Easing::OutCubic.apply(1.0 - t) };
        let curtain = &self.curtain;
        curtain.set_opacity((reveal / 0.25).clamp(0.0, 1.0));
        self.show_grip(((reveal - 0.5) / 0.5).clamp(0.0, 1.0));
        self.place();
        if t >= 1.0 {
            curtain.set_max_content_height(-1);
        } else {
            let width = curtain.width().max(curtain.measure(gtk::Orientation::Horizontal, -1).1);
            let full = curtain.child().map_or(0, |c| c.measure(gtk::Orientation::Vertical, width).1);
            curtain.set_max_content_height((f64::from(full) * reveal.min(1.0)).round().max(1.0) as i32);
            curtain.vadjustment().set_value(0.0);
        }
        if t <= 0.0 && !self.open.get() {
            self.window.set_visible(false);
            self.catch_up();
        }
    }

    /// Once closed, takes the monitor chosen while it was open.
    fn catch_up(&self) {
        if self.float.is_some() && !self.window.is_visible() {
            *self.monitor.borrow_mut() = self.next_monitor.borrow().clone();
        }
    }
}

/// The card's surface, joined to the bar: square where it meets the bar's
/// edge line `seam` down, flaring into it, rounded at the bottom, and edged
/// like the frame on every side but the top. As `freed` goes to 1 it comes
/// away: the flares draw in, then the top corners round like the bottom ones.
/// `joined`, it's open to the bar already, on the last of its way back.
fn body(seam: Rc<Cell<f64>>, freed: Rc<Cell<f64>>, joined: Rc<Cell<bool>>) -> gtk::DrawingArea {
    let area = crate::canvas::new();
    area.set_draw_func(move |_, cr, w, h| {
        use std::f64::consts::PI;
        let palette = theme::palette();
        // The edge line is stroked on its path. At a fractional scale the
        // widget's bottom falls inside a device pixel, cut off with what
        // reaches it, so the bottom sits a whole line width up: the line
        // ends half a width clear of it, as thick as on the sides.
        let border = config::get().frame_border_width;
        let (w, h, y0) = (f64::from(w), f64::from(h) - border, seam.get());
        let depth = (h - y0).max(0.0);
        // Both shrink while the card is barely open.
        let full = flare();
        let free = freed.get();
        let on_bar = free <= 0.0 || joined.get();
        let flare = full.min(depth / 2.0) * (1.0 - free / 0.4).max(0.0);
        let r =config::get().launcher_radius.min(depth / 2.0).min((w - 2.0 * full) / 2.0).max(0.0);
        let top_r = r * ((free - 0.4) / 0.6).max(0.0);
        let (left, right) = (full, w - full);
        // Arcs join on from the current point, if there is one.
        let outline = |cr: &gtk::cairo::Context| {
            if flare > 0.0 {
                cr.arc_negative(right + flare, y0 + flare, flare, -PI / 2.0, PI);
            } else {
                cr.arc(right - top_r, y0 + top_r, top_r, -PI / 2.0, 0.0);
            }
            cr.arc(right - r, h - r, r, 0.0, PI / 2.0);
            cr.arc(left + r, h - r, r, PI / 2.0, PI);
            if flare > 0.0 {
                cr.arc_negative(left - flare, y0 + flare, flare, 0.0, -PI / 2.0);
            } else {
                cr.arc(left + top_r, y0 + top_r, top_r, PI, 3.0 * PI / 2.0);
            }
        };
        // On the bar it reaches up over the bar's edge line.
        if on_bar {
            cr.move_to(left - flare, 0.0);
            cr.line_to(right + flare, 0.0);
        }
        outline(cr);
        cr.close_path();
        theme::set_source(cr, palette.base);
        let _ = cr.fill();
        cr.new_path();
        outline(cr);
        if !on_bar {
            cr.close_path();
        }
        cr.set_line_width(border);
        theme::set_source(cr, palette.edge);
        let _ = cr.stroke();
    });
    area
}

/// A clip that can be shorter than its content: no scrollbar, height 0 at
/// least, and its content's natural size when not held shorter.
fn curtain() -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::External)
        .propagate_natural_width(true)
        .propagate_natural_height(true)
        .css_classes(["curtain"])
        .build()
}

/// A section label: a short accent rule, the mark, and spaced-out caps.
pub fn eyebrow(s: f64, label: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, (9.0 * s).round() as i32);
    let rule = crate::canvas::builder().content_width((20.0 * s).round() as i32).content_height((1.5 * s).ceil() as i32).valign(gtk::Align::Center).build();
    rule.set_draw_func(|_, cr, w, h| {
        theme::set_source(cr, theme::palette().accent);
        cr.rectangle(0.0, 0.0, f64::from(w), f64::from(h));
        let _ = cr.fill();
    });
    row.append(&rule);
    let seal = mark::mark(13.0 * s);
    seal.set_opacity(0.9);
    row.append(&seal);
    row.append(&TextStyle::new(9.5 * s, gtk::pango::Weight::Semibold, DIM).mono().tracking(2.6 * s).label(&label.to_uppercase()));
    row
}

/// The card surface, rounded and outlined, behind `content`.
pub fn card(content: &impl IsA<gtk::Widget>) -> gtk::Overlay {
    tinted_card(content, Rc::default())
}

/// [`card`], washed from its top-left corner with `tint` while it has one.
pub fn tinted_card(content: &impl IsA<gtk::Widget>, tint: Rc<Cell<Option<theme::Rgba>>>) -> gtk::Overlay {
    let surface = crate::canvas::new();
    surface.set_draw_func(move |area, cr, w, h| {
        let palette = theme::palette();
        let (w, h) = (f64::from(w), f64::from(h));
        // In a popout, the popout's body is the card; only the wash is left.
        let hung = area.ancestor(gtk::ScrolledWindow::static_type()).is_some_and(|a| a.has_css_class("curtain"));
        if hung {
            cr.rectangle(0.0, 0.0, w, h);
        } else {
            theme::rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, config::get().launcher_radius);
            theme::set_source(cr, palette.base);
            let _ = cr.fill_preserve();
        }
        if let Some(c) = tint.get() {
            let wash = gtk::cairo::RadialGradient::new(0.0, 0.0, 0.0, 0.0, 0.0, w.max(h));
            wash.add_color_stop_rgba(0.0, c.r, c.g, c.b, 0.22);
            wash.add_color_stop_rgba(1.0, c.r, c.g, c.b, 0.0);
            let _ = cr.set_source(&wash);
            let _ = cr.fill_preserve();
        }
        if hung {
            cr.new_path();
            return;
        }
        cr.set_line_width(1.0);
        theme::set_source(cr, palette.outline);
        let _ = cr.stroke();
    });
    let card = gtk::Overlay::new();
    card.set_child(Some(&surface));
    card.add_overlay(content);
    card.set_measure_overlay(content, true);
    card
}

/// The column a card's content stacks in, inset from the card's edges.
pub fn inset_column(s: f64, spacing: f64) -> gtk::Box {
    let px = |v: f64| (v * s).round() as i32;
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(px(spacing))
        .margin_top(px(13.0))
        .margin_bottom(px(14.0))
        .margin_start(px(INSET))
        .margin_end(px(INSET))
        .build()
}

/// [`inset_column`] for a card `width` wide.
pub fn column(s: f64, width: f64, spacing: f64) -> gtk::Box {
    let px = |v: f64| (v * s).round() as i32;
    let column = inset_column(s, spacing);
    column.set_width_request(px(width) - 2 * px(INSET));
    column
}

/// A card's name, in small spaced-out caps.
pub fn title(s: f64, text: &str) -> gtk::Label {
    TextStyle::new(10.0 * s, gtk::pango::Weight::Semibold, theme::SUBTLE).tracking(1.6 * s).label(&text.to_uppercase())
}

/// A card's top row: its glyph and [`title`]. What's appended sits at the right.
pub fn header(s: f64, glyph: &str, text: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, (8.0 * s).round() as i32);
    row.append(&theme::filled_icon_glyph(glyph, 16.0 * s, theme::palette().accent));
    let title = title(s, text);
    title.set_hexpand(true);
    title.set_xalign(0.0);
    row.append(&title);
    row
}

/// A faint line saying why there's nothing (more) to show.
pub fn note(s: f64, text: &str) -> gtk::Label {
    wrapped(TextStyle::new(10.5 * s, gtk::pango::Weight::Normal, theme::FAINT).label(text))
}

/// Why something the user asked for didn't work.
pub fn failure(s: f64, text: &str) -> gtk::Label {
    wrapped(TextStyle::new(9.5 * s, gtk::pango::Weight::Medium, theme::palette().accent_lit).label(text))
}

fn wrapped(label: gtk::Label) -> gtk::Label {
    label.set_xalign(0.0);
    label.set_wrap(true);
    label
}

/// A row of a list: `content` over a rounded fill that shows while the row is
/// hovered, or all the time, in the accent, if it's `lit`.
pub fn row(s: f64, content: &impl IsA<gtk::Widget>, lit: bool) -> gtk::Overlay {
    let hovered = Rc::new(Cell::new(false));
    let background = crate::canvas::new();
    background.set_draw_func({
        let hovered = hovered.clone();
        move |_, cr, w, h| {
            let palette = theme::palette();
            let fill = if lit { palette.accent.alpha(0.14) } else if hovered.get() { palette.raised } else { return };
            theme::rounded_rect(cr, 0.0, 0.0, f64::from(w), f64::from(h), 8.0 * s);
            theme::set_source(cr, fill);
            let _ = cr.fill();
        }
    });
    let row = gtk::Overlay::new();
    row.set_child(Some(&background));
    row.add_overlay(content);
    row.set_measure_overlay(content, true);
    on_hover(&row, move |inside| {
        hovered.set(inside);
        background.queue_draw();
    });
    row
}

/// A small spaced-out caps label heading a section of a card.
pub fn micro_label(s: f64, text: &str) -> gtk::Label {
    let label = TextStyle::new(9.0 * s, gtk::pango::Weight::Semibold, theme::SUBTLE).mono().tracking(1.2 * s).label(&text.to_uppercase());
    label.set_xalign(0.0);
    label
}

/// A hairline between sections of a card.
pub fn divider() -> gtk::DrawingArea {
    let line = crate::canvas::builder().content_height(1).build();
    line.set_draw_func(|_, cr, w, h| {
        theme::set_source(cr, theme::HAIR);
        cr.rectangle(0.0, 0.0, f64::from(w), f64::from(h));
        let _ = cr.fill();
    });
    line
}

/// Calls `f` with true as the pointer enters `widget` and false as it leaves.
pub fn on_hover(widget: &impl IsA<gtk::Widget>, f: impl Fn(bool) + 'static) {
    let f = Rc::new(f);
    let motion = gtk::EventControllerMotion::new();
    motion.connect_enter({
        let f = f.clone();
        move |_, _, _| f(true)
    });
    motion.connect_leave(move |_| f(false));
    widget.add_controller(motion);
}

/// Brightens `icon`, the glyph `name` at `px`, from `rest` to cream while the
/// pointer is over `on`: the icon itself, or a button it sits in.
pub fn light_glyph(on: &impl IsA<gtk::Widget>, icon: &gtk::Label, name: &str, px: f64, rest: theme::Rgba) {
    let (icon, name) = (icon.downgrade(), name.to_owned());
    on_hover(on, move |inside| {
        if let Some(icon) = icon.upgrade() {
            icon.set_attributes(theme::icon_glyph(&name, px, if inside { theme::CREAM } else { rest }).attributes().as_ref());
        }
    });
}

/// Calls `f` when `widget` is clicked, and shows a pointer over it.
pub fn on_click(widget: &impl IsA<gtk::Widget>, f: impl Fn() + 'static) {
    widget.set_cursor_from_name(Some("pointer"));
    let click = gtk::GestureClick::new();
    click.connect_released(move |_, _, _, _| f());
    widget.add_controller(click);
}

/// Lets a label fill what its row leaves it, ellipsized, rather than
/// widening the card to fit its whole text.
pub fn fill(label: &gtk::Label) {
    label.set_hexpand(true);
    label.set_xalign(0.0);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_max_width_chars(1);
}

/// Wires hover redraws and a click onto a drawn control.
pub fn clickable(area: &gtk::DrawingArea, hovered: &Rc<Cell<bool>>, enabled: bool, pressed: impl Fn() + 'static) {
    if !enabled {
        return;
    }
    area.set_cursor_from_name(Some("pointer"));
    let motion = gtk::EventControllerMotion::new();
    for entering in [true, false] {
        let (area, hovered) = (area.downgrade(), hovered.clone());
        let update = move || {
            hovered.set(entering);
            area.upgrade().into_iter().for_each(|a| a.queue_draw());
        };
        if entering {
            motion.connect_enter(move |_, _, _| update());
        } else {
            motion.connect_leave(move |_| update());
        }
    }
    area.add_controller(motion);
    let click = gtk::GestureClick::new();
    click.connect_released(move |_, _, _, _| pressed());
    area.add_controller(click);
}

/// An on/off switch: a pill track with a knob that sits right when on.
pub fn switch(s: f64, on: bool, enabled: bool, pressed: impl Fn() + 'static) -> gtk::DrawingArea {
    let area = crate::canvas::builder().content_width((30.0 * s).round() as i32).content_height((16.0 * s).round() as i32).valign(gtk::Align::Center).build();
    let hovered = Rc::new(Cell::new(false));
    area.set_draw_func({
        let hovered = hovered.clone();
        move |_, cr, w, h| {
            let (w, h) = (f64::from(w), f64::from(h));
            let palette = theme::palette();
            theme::rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, (h - 1.0) / 2.0);
            theme::set_source(cr, if on { palette.accent.alpha(0.35) } else { theme::BRIGHT.alpha(0.06) });
            let _ = cr.fill_preserve();
            cr.set_line_width(1.0);
            theme::set_source(cr, if on { palette.accent_lit } else if hovered.get() { palette.edge } else { palette.outline });
            let _ = cr.stroke();
            let r = h / 2.0 - 3.0;
            let cx = if on { w - h / 2.0 } else { h / 2.0 };
            cr.arc(cx, h / 2.0, r, 0.0, std::f64::consts::TAU);
            theme::set_source(cr, if on { theme::CREAM } else { theme::ICON_DIM });
            let _ = cr.fill();
        }
    });
    if !enabled {
        area.set_opacity(0.5);
    }
    clickable(&area, &hovered, enabled, pressed);
    area
}
