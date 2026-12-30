//! Drawing areas that are cheap to show again.
//!
//! GTK keeps what a plain `DrawingArea` drew as a cairo recording, and plays
//! it back on the CPU for every frame that touches it, whether or not the
//! area changed: a card dragged across the screen has all its parts drawn
//! anew each frame. An area from here is drawn once, into a texture, which
//! the GPU then moves, fades and clips until the area is next redrawn.
//!
//! They're ordinary `DrawingArea`s to everything else. An area that draws
//! something new on every frame gains nothing; make that a plain one.

use std::cell::OnceCell;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{cairo, gdk, glib, graphene};
use gtk4 as gtk;

use crate::theme::Rgba;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Canvas {
        /// For one that's a single colour all over: which.
        pub fill: OnceCell<Box<dyn Fn() -> Rgba>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Canvas {
        const NAME: &'static str = "EclipseShellCanvas";
        type Type = super::Canvas;
        type ParentType = gtk::DrawingArea;
    }

    impl ObjectImpl for Canvas {}
    impl DrawingAreaImpl for Canvas {}

    impl WidgetImpl for Canvas {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let area = self.obj();
            let (w, h) = (area.width(), area.height());
            if w <= 0 || h <= 0 {
                return;
            }
            let bounds = graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
            if let Some(fill) = self.fill.get() {
                let c = fill();
                return snapshot.append_color(&gdk::RGBA::new(c.r as f32, c.g as f32, c.b as f32, c.a as f32), &bounds);
            }
            // At a fractional scale an area may start inside a device pixel,
            // where a texture would blur; GTK's own way stays sharp there.
            let scale = area.native().and_then(|n| n.surface()).map_or(1.0, |s| s.scale());
            if scale.fract() != 0.0 {
                return self.parent_snapshot(snapshot);
            }
            let drawing = gtk::Snapshot::new();
            self.parent_snapshot(&drawing);
            let Some(node) = drawing.to_node() else { return };
            match texture(&node, w, h, scale) {
                Ok(Some(texture)) => snapshot.append_texture(&texture, &bounds),
                Ok(None) => {}
                Err(_) => snapshot.append_node(&node),
            }
        }
    }
}

glib::wrapper! {
    pub struct Canvas(ObjectSubclass<imp::Canvas>)
        @extends gtk::DrawingArea, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

/// `node`, `w` by `h` logical px, drawn at `scale`; None if it's blank, as a
/// row's highlight mostly is.
fn texture(node: &gtk::gsk::RenderNode, w: i32, h: i32, scale: f64) -> Result<Option<gdk::Texture>, Box<dyn std::error::Error>> {
    let (pw, ph) = (w * scale as i32, h * scale as i32);
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, pw, ph)?;
    {
        let cr = cairo::Context::new(&surface)?;
        cr.scale(scale, scale);
        node.draw(&cr);
        cr.status()?;
    }
    let stride = surface.stride() as usize;
    let pixels = surface.take_data()?;
    if pixels.iter().all(|b| *b == 0) {
        return Ok(None);
    }
    // Cairo's ARGB32 is a native-endian word: BGRA bytes on little-endian.
    let format = if cfg!(target_endian = "little") { gdk::MemoryFormat::B8g8r8a8Premultiplied } else { gdk::MemoryFormat::A8r8g8b8Premultiplied };
    Ok(Some(gdk::MemoryTexture::new(pw, ph, format, &glib::Bytes::from_owned(pixels), stride).upcast()))
}

pub fn new() -> gtk::DrawingArea {
    glib::Object::new::<Canvas>().upcast()
}

/// Like `gtk::DrawingArea::builder()`, with what the shell sets on one.
pub fn builder() -> Builder {
    Builder(new())
}

pub struct Builder(gtk::DrawingArea);

macro_rules! setters {
    ($($name:ident($type:ty) => $set:ident),* $(,)?) => {
        $(pub fn $name(self, value: $type) -> Self {
            self.0.$set(value);
            self
        })*
    };
}

impl Builder {
    setters! {
        content_width(i32) => set_content_width,
        content_height(i32) => set_content_height,
        width_request(i32) => set_width_request,
        height_request(i32) => set_height_request,
        halign(gtk::Align) => set_halign,
        valign(gtk::Align) => set_valign,
        hexpand(bool) => set_hexpand,
        margin_top(i32) => set_margin_top,
        margin_bottom(i32) => set_margin_bottom,
        margin_start(i32) => set_margin_start,
        margin_end(i32) => set_margin_end,
        can_target(bool) => set_can_target,
        visible(bool) => set_visible,
    }

    pub fn build(self) -> gtk::DrawingArea {
        self.0
    }
}

/// An area of one colour, which the GPU fills by itself: for a dim over the
/// whole screen. `colour` is asked on each redraw; to fade it, set the
/// widget's opacity.
pub fn flat(colour: impl Fn() -> Rgba + 'static) -> gtk::DrawingArea {
    let canvas = glib::Object::new::<Canvas>();
    let _ = canvas.imp().fill.set(Box::new(colour));
    canvas.upcast()
}
