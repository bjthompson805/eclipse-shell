//! Eased tweens driven by GTK's frame clock.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;
use gtk4 as gtk;

#[derive(Clone, Copy, Debug)]
pub enum Easing {
    OutCubic,
    InOutSine,
    /// CSS-style cubic-bezier(x1, y1, x2, y2).
    Bezier(f64, f64, f64, f64),
}

/// Fast settle with a long, soft tail; used for open/close and resizes.
pub const MORPH: Easing = Easing::Bezier(0.16, 1.0, 0.3, 1.0);
pub const EFFECTS_SLOW: Easing = Easing::Bezier(0.34, 0.88, 0.34, 1.0);

impl Easing {
    pub fn apply(self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Easing::OutCubic => 1.0 - (1.0 - t).powi(3),
            Easing::InOutSine => -((std::f64::consts::PI * t).cos() - 1.0) / 2.0,
            Easing::Bezier(x1, y1, x2, y2) => bezier(x1, y1, x2, y2, t),
        }
    }
}

/// Solves the curve for `x` by bisection, then returns its `y`.
fn bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    let coord = |a: f64, b: f64, t: f64| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..32 {
        let mid = (lo + hi) / 2.0;
        if coord(x1, x2, mid) < x { lo = mid } else { hi = mid }
    }
    coord(y1, y2, (lo + hi) / 2.0)
}

pub struct Tween {
    pub value: f64,
    from: f64,
    target: f64,
    duration_ms: f64,
    easing: Easing,
    started_at: Option<i64>,
    running: bool,
    initialised: bool,
}

impl Tween {
    pub fn new(duration_ms: f64, easing: Easing) -> Self {
        Self { value: 0.0, from: 0.0, target: 0.0, duration_ms, easing, started_at: None, running: false, initialised: false }
    }

    pub fn shared(duration_ms: f64, easing: Easing) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self::new(duration_ms, easing)))
    }

    /// A shared tween that starts at 0, for something that opens: unlike
    /// [`Tween::shared`], its first target animates rather than jumping.
    pub fn closed(duration_ms: f64, easing: Easing) -> Rc<RefCell<Self>> {
        let tween = Self::shared(duration_ms, easing);
        tween.borrow_mut().jump(0.0);
        tween
    }

    /// Sets the length of the next animation.
    pub fn set_duration(&mut self, duration_ms: f64) {
        self.duration_ms = duration_ms;
    }

    pub fn target(&self) -> f64 {
        self.target
    }

    /// Moves straight to `value` without animating, ending any animation.
    /// Its frame callback stops at its next frame; the next retarget starts a
    /// fresh one, so a callback lost with its widget (a surface torn down
    /// mid-animation) can't leave the tween stuck as running.
    pub fn jump(&mut self, value: f64) {
        self.initialised = true;
        self.value = value;
        self.from = value;
        self.target = value;
        self.started_at = None;
        self.running = false;
    }

    /// Retargets the tween. Returns true when a frame callback needs starting;
    /// the first value ever set is applied immediately.
    fn retarget(&mut self, target: f64) -> bool {
        if !self.initialised {
            self.jump(target);
            return false;
        }
        if target == self.target {
            return false;
        }
        self.from = self.value;
        self.target = target;
        self.started_at = None;
        let start = !self.running;
        self.running = true;
        start
    }

    /// Advances to `frame_time` (µs). Returns true while still moving.
    fn step(&mut self, frame_time: i64) -> bool {
        if !self.running {
            return false;
        }
        let started = *self.started_at.get_or_insert(frame_time);
        let t = if self.duration_ms <= 0.0 { 1.0 } else { (frame_time - started) as f64 / 1000.0 / self.duration_ms };
        self.value = self.from + (self.target - self.from) * self.easing.apply(t);
        self.running = t < 1.0;
        if !self.running {
            self.value = self.target;
        }
        self.running
    }
}

/// Animates `tween` towards `target` on `widget`'s frame clock, calling
/// `apply` with each new value.
pub fn animate_to<W, F>(widget: &W, tween: &Rc<RefCell<Tween>>, target: f64, apply: F)
where
    W: IsA<gtk::Widget>,
    F: Fn(&gtk::Widget, f64) + 'static,
{
    let start = tween.borrow_mut().retarget(target);
    apply(widget.upcast_ref(), tween.borrow().value);
    if !start {
        return;
    }
    let tween = tween.clone();
    widget.add_tick_callback(move |widget, clock| {
        let running = tween.borrow_mut().step(clock.frame_time());
        apply(widget.upcast_ref(), tween.borrow().value);
        if running { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
    });
}

/// How often [`while_mapped`] calls: about 15 times a second. Its effects move
/// slowly enough that more would only keep the CPU busy.
const DRIFT_EVERY: Duration = Duration::from_millis(66);

/// Calls `frame` some 15 times a second while `widget` is mapped, with the
/// time in milliseconds. For slow continuous effects (breathing, drifting)
/// only.
pub fn while_mapped<W, F>(widget: &W, frame: F)
where
    W: IsA<gtk::Widget>,
    F: Fn(&gtk::Widget, f64) + 'static,
{
    let frame = Rc::new(frame);
    // Unmapped and mapped again within a tick, the last timer carries on.
    let running = Rc::new(Cell::new(false));
    widget.connect_map(move |widget| {
        let widget = widget.upcast_ref::<gtk::Widget>();
        frame(widget, glib::monotonic_time() as f64 / 1000.0);
        if running.replace(true) {
            return;
        }
        let (widget, frame, running) = (widget.downgrade(), frame.clone(), running.clone());
        glib::timeout_add_local(DRIFT_EVERY, move || match widget.upgrade().filter(|w| w.is_mapped()) {
            Some(widget) => {
                frame(&widget, glib::monotonic_time() as f64 / 1000.0);
                glib::ControlFlow::Continue
            }
            None => {
                running.set(false);
                glib::ControlFlow::Break
            }
        });
    });
}
