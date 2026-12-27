//! Vertical scrolling that keeps the scrollbar off the content.
//!
//! GTK4 draws its overlay scrollbar over the right edge of what it scrolls,
//! so anything reaching that edge (a slider, a tile, a row's trailing
//! button) ends up under it. Every scroller in the shell comes from here:
//! while the content is taller than the view, the content gives up a gutter
//! on its right for the scrollbar to sit in; while it fits, there's no
//! scrollbar and no gutter. An end margin the content already has is room
//! under the scrollbar too, so the gutter only tops it up.

use gtk::glib;
use gtk::prelude::*;
use gtk4 as gtk;

/// Room for the scrollbar, wide enough for it when hovered.
const GUTTER: f64 = 12.0;

/// A vertical scroller around `child`. Set the child's own end margin
/// before this; while scrolling, the child keeps at least the gutter.
pub fn vertical(s: f64, child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let child = child.as_ref();
    let scroller = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(child).build();
    let base = child.margin_end();
    let gutter = (GUTTER * s).round() as i32;
    let child = child.downgrade();
    scroller.vadjustment().connect_changed(move |adjustment| {
        // Changed mid-allocation; the margin waits for it to finish. The
        // content settles: a gutter only makes it taller, so it never comes
        // and goes in turn.
        let (child, adjustment) = (child.clone(), adjustment.downgrade());
        glib::idle_add_local_once(move || {
            let (Some(child), Some(adjustment)) = (child.upgrade(), adjustment.upgrade()) else { return };
            let overflows = adjustment.upper() - adjustment.page_size() > 0.5;
            let margin = if overflows { base.max(gutter) } else { base };
            if child.margin_end() != margin {
                child.set_margin_end(margin);
            }
        });
    });
    scroller
}
