//! The box of an app's logs (Ctrl+K), opened inside the card right under the
//! app: one row per launch that is running or failed. While it's open the
//! arrows and Enter are its own. As in the result list, the pointer's hover
//! stays separate from the keyboard selection.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::pango;
use gtk::prelude::*;
use gtk4 as gtk;

use super::launches::{self, Log};
use crate::popout::{on_click, on_hover};
use crate::theme::{self, TextStyle, BRIGHT, CHIP_FILL, CREAM, FAINT, ROW_HOVER};

/// More than these scroll as the selection moves.
const VISIBLE_ROWS: usize = 5;
/// Where the result rows' text starts, before scaling; the box lines up.
const INDENT: f64 = 43.0;

struct Row {
    widget: gtk::Overlay,
    background: gtk::DrawingArea,
    title: gtk::Label,
    verb: gtk::Label,
}

pub struct LogBox {
    widget: gtk::Overlay,
    s: f64,
    logs: RefCell<Vec<Log>>,
    rows: Vec<Row>,
    offset: Cell<usize>,
    selected: Cell<usize>,
    /// The hovered row's slot.
    hovered: Cell<Option<usize>>,
    run: Box<dyn Fn(Rc<dyn Fn()>)>,
}

impl LogBox {
    /// `run` gets what a picked row does, to run it.
    pub fn new(s: f64, run: impl Fn(Rc<dyn Fn()>) + 'static) -> Rc<Self> {
        let px = |v: f64| (v * s).round() as i32;
        let frame = gtk::DrawingArea::new();
        frame.set_draw_func(move |_, cr, w, h| {
            theme::rounded_rect(cr, 0.5, 0.5, f64::from(w) - 1.0, f64::from(h) - 1.0, 9.0 * s);
            cr.set_line_width(1.0);
            theme::set_source(cr, theme::palette().outline);
            let _ = cr.stroke();
        });
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(px(1.0))
            .margin_start(px(5.0))
            .margin_end(px(5.0))
            .margin_top(px(6.0))
            .margin_bottom(px(5.0))
            .build();
        let header = TextStyle::new(9.0 * s, pango::Weight::Normal, FAINT).tracking(1.0).label("LOGS");
        header.set_xalign(0.0);
        header.set_margin_start(px(9.0));
        header.set_margin_bottom(px(2.0));
        column.append(&header);
        let rows: Vec<Row> = (0..VISIBLE_ROWS).map(|_| Row::new(s)).collect();
        for row in &rows {
            column.append(&row.widget);
        }
        let widget = gtk::Overlay::builder().margin_top(px(2.0)).margin_bottom(px(6.0)).build();
        widget.set_child(Some(&frame));
        widget.add_overlay(&column);
        widget.set_measure_overlay(&column, true);

        let logs = Rc::new(Self {
            widget,
            s,
            logs: RefCell::default(),
            rows,
            offset: Cell::new(0),
            selected: Cell::new(0),
            hovered: Cell::new(None),
            run: Box::new(run),
        });
        for (slot, row) in logs.rows.iter().enumerate() {
            logs.connect_row(slot, row);
        }
        logs
    }

    /// Whether it's in the card.
    pub fn is_open(&self) -> bool {
        self.widget.parent().is_some()
    }

    /// Shows `logs` in `parent`, right after `sibling`: a result row, whose
    /// text it lines up with, or else the grid.
    pub fn open(&self, logs: Vec<Log>, parent: &gtk::Box, sibling: &gtk::Widget, under_row: bool) {
        self.close();
        let px = |v: f64| (v * self.s).round() as i32;
        self.widget.set_margin_start(px(if under_row { INDENT - 14.0 } else { 16.0 }));
        self.widget.set_margin_end(px(if under_row { 10.0 } else { 16.0 }));
        *self.logs.borrow_mut() = logs;
        self.offset.set(0);
        self.selected.set(0);
        self.hovered.set(None);
        self.render();
        parent.insert_child_after(&self.widget, Some(sibling));
    }

    /// Takes it out of the card; false if it wasn't there.
    pub fn close(&self) -> bool {
        let Some(parent) = self.widget.parent().and_downcast::<gtk::Box>() else { return false };
        parent.remove(&self.widget);
        true
    }

    pub fn selected(&self) -> usize {
        self.selected.get()
    }

    /// Moves the selection, scrolling just enough to keep it in view.
    pub fn step(&self, delta: isize) {
        let last = self.logs.borrow().len().saturating_sub(1);
        let selected = self.selected.get().saturating_add_signed(delta).min(last);
        self.selected.set(selected);
        self.offset.set(self.offset.get().clamp((selected + 1).saturating_sub(VISIBLE_ROWS), selected));
        self.render();
    }

    pub fn activate_selected(&self) {
        self.activate(self.selected.get());
    }

    fn activate(&self, index: usize) {
        let Some(path) = self.logs.borrow().get(index).map(|l| l.path.clone()) else { return };
        (self.run)(Rc::new(move || launches::view(&path)));
    }

    fn connect_row(self: &Rc<Self>, slot: usize, row: &Row) {
        on_hover(&row.widget, {
            let logs = Rc::downgrade(self);
            move |inside| {
                let Some(l) = logs.upgrade() else { return };
                if inside {
                    l.hovered.set(Some(slot));
                } else if l.hovered.get() == Some(slot) {
                    l.hovered.set(None);
                }
                l.rows[slot].background.queue_draw();
            }
        });
        on_click(&row.widget, {
            let logs = Rc::downgrade(self);
            move || logs.upgrade().into_iter().for_each(|l| l.activate(l.offset.get() + slot))
        });
        row.background.set_draw_func({
            let logs = Rc::downgrade(self);
            move |_, cr, w, h| {
                let Some(l) = logs.upgrade() else { return };
                let selected = l.offset.get() + slot == l.selected.get();
                if selected || l.hovered.get() == Some(slot) {
                    theme::rounded_rect(cr, 0.0, 0.0, f64::from(w), f64::from(h), 6.0 * l.s);
                    theme::set_source(cr, if selected { CHIP_FILL } else { ROW_HOVER });
                    let _ = cr.fill();
                }
            }
        });
    }

    fn render(&self) {
        let logs = self.logs.borrow();
        for (slot, row) in self.rows.iter().enumerate() {
            let index = self.offset.get() + slot;
            let log = logs.get(index);
            row.widget.set_visible(log.is_some());
            let Some(log) = log else { continue };
            let selected = index == self.selected.get();
            row.title.set_text(&log.title);
            TextStyle::new(11.0 * self.s, pango::Weight::Normal, if selected { BRIGHT } else { CREAM }).apply(&row.title);
            row.verb.set_visible(selected);
            row.background.queue_draw();
        }
    }
}

impl Row {
    fn new(s: f64) -> Self {
        let px = |v: f64| (v * s).round() as i32;
        let background = gtk::DrawingArea::builder().content_height(px(28.0)).build();
        let title = TextStyle::new(11.0 * s, pango::Weight::Normal, CREAM).label("");
        title.set_xalign(0.0);
        title.set_hexpand(true);
        title.set_ellipsize(pango::EllipsizeMode::End);
        let verb = TextStyle::new(10.0 * s, pango::Weight::Normal, theme::palette().accent_lit).label("View log");
        let content = gtk::Box::builder().spacing(px(8.0)).margin_start(px(9.0)).margin_end(px(9.0)).build();
        content.append(&title);
        content.append(&verb);
        let widget = gtk::Overlay::new();
        widget.set_child(Some(&background));
        widget.add_overlay(&content);
        Self { widget, background, title, verb }
    }
}
