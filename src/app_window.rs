//! Shared pieces of the shell's own app windows (the wallpaper browser, the
//! hub and the recorder). They're undecorated, so they draw their own
//! background and close button.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4 as gtk;

use crate::{popout, theme};

/// Runs an app with the one window `open` makes; starting it again brings
/// that `window` forward.
pub fn run<T: 'static>(id: &str, open: impl Fn(&gtk::Application) -> Rc<T> + 'static, window: fn(&T) -> &gtk::ApplicationWindow) -> glib::ExitCode {
    let app = gtk::Application::builder().application_id(id).build();
    let shown: RefCell<Option<Rc<T>>> = RefCell::default();
    app.connect_activate(move |app| {
        if let Some(shown) = shown.borrow().as_ref() {
            window(shown).present();
            return;
        }
        let Some(display) = gdk::Display::default() else { return };
        let provider = gtk::CssProvider::new();
        provider.load_from_string(crate::TRANSPARENT_WINDOW);
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        theme::watch_palette();
        theme::style_selection(&display);
        theme::font_settings();
        *shown.borrow_mut() = Some(open(app));
    });
    app.run_with_args::<&str>(&[])
}

/// The window's background: the palette's base, following it as it changes.
pub fn background() -> gtk::DrawingArea {
    let back = gtk::DrawingArea::new();
    back.set_draw_func(|_, cr, _, _| {
        theme::set_source(cr, theme::palette().base);
        let _ = cr.paint();
    });
    theme::on_palette_change({
        let back = back.downgrade();
        move || back.upgrade().into_iter().for_each(|b| b.queue_draw())
    });
    back
}

/// An X that closes `window`, lit on hover; for a header's right end.
pub fn close_button(s: f64, window: &gtk::ApplicationWindow) -> gtk::DrawingArea {
    let size = (26.0 * s).round() as i32;
    let area = gtk::DrawingArea::builder().content_width(size).content_height(size).valign(gtk::Align::Center).build();
    let hovered = Rc::new(Cell::new(false));
    area.set_draw_func({
        let hovered = hovered.clone();
        move |_, cr, w, h| {
            let palette = theme::palette();
            let (w, h) = (f64::from(w), f64::from(h));
            if hovered.get() {
                cr.arc(w / 2.0, h / 2.0, w.min(h) / 2.0, 0.0, 2.0 * std::f64::consts::PI);
                theme::set_source(cr, palette.accent.alpha(0.22));
                let _ = cr.fill();
            }
            let arm = w.min(h) * 0.2;
            cr.set_line_width(1.6 * s);
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            theme::set_source(cr, if hovered.get() { palette.accent_lit } else { theme::ICON_DIM });
            cr.move_to(w / 2.0 - arm, h / 2.0 - arm);
            cr.line_to(w / 2.0 + arm, h / 2.0 + arm);
            cr.move_to(w / 2.0 + arm, h / 2.0 - arm);
            cr.line_to(w / 2.0 - arm, h / 2.0 + arm);
            let _ = cr.stroke();
        }
    });
    popout::on_hover(&area, {
        let area = area.downgrade();
        move |inside| {
            hovered.set(inside);
            area.upgrade().into_iter().for_each(|a| a.queue_draw());
        }
    });
    let window = window.downgrade();
    popout::on_click(&area, move || window.upgrade().into_iter().for_each(|w| w.close()));
    area
}
