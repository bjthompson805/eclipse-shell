//! Weather: the condition glyph and the temperature, from the shared weather
//! feed. A dash stands in for the temperature until the first reading arrives.

use gtk::pango;
use gtk::prelude::*;
use gtk4 as gtk;

use crate::theme::{self, TextStyle, SUBTLE};
use crate::weather;

pub fn weather(s: f64) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, (4.0 * s).round() as i32);
    let glyph = theme::filled_icon_glyph("cloud", 14.0 * s, SUBTLE);
    glyph.set_size_request((16.0 * s).round() as i32, (16.0 * s).round() as i32);
    let temp = TextStyle::new(10.5 * s, pango::Weight::Medium, SUBTLE).label("\u{2013}");
    row.append(&glyph);
    row.append(&temp);

    let paint = move || {
        let Some(now) = weather::current() else { return };
        glyph.set_text(now.glyph.symbol());
        temp.set_text(&now.temp);
    };
    paint();
    weather::on_change(paint);
    row
}
