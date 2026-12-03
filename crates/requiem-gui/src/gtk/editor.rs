//! Home's Customize editor, shown in place of its shelves: a row per shelf, dragged into
//! order, moved by the keyboard, or hidden. Rows are kept by shelf across changes, so a move
//! slides the same rows to their new places rather than drawing new ones.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib};

use super::art::Cover;
use super::icons::{self, Icon};
use super::theme;
use super::ui;
use super::widgets;
use crate::vm::{EditorRow, ShelfKey};

const PAD: i32 = 24;
const TOP: i32 = 28;
const ROW_H: f64 = 64.0;
const ROW_GAP: f64 = 8.0;
/// From one row's top to the next one's.
const PITCH: f64 = ROW_H + ROW_GAP;
/// The rows' widest; the header lines up with them.
const MAX_W: i32 = 720;
const COVER: i32 = 40;
/// How far each cover of a fan sits right of the one in front of it.
const FAN_STEP: i32 = 14;
const FAN: usize = 3;
/// How long a row takes to slide to a new place.
const SLIDE: Duration = Duration::from_millis(150);
/// How far a press moves before the row lifts.
const LIFT_AT: f64 = 4.0;
/// How near the scrolled area's top or bottom a dragged row scrolls it.
const EDGE: f64 = 48.0;
/// Pixels a second, with the pointer at the edge or past it.
const MAX_SCROLL: f64 = 900.0;
/// A hidden shelf's row content, beside its full-strength eye button.
const DIM: f64 = 0.45;

/// The slot a dragged row whose top is at `top` lands in, among `n` rows: the index
/// `MoveShelf` takes, which counts the rows without the dragged one.
fn slot_at(top: f64, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    ((top / PITCH).round().max(0.0) as usize).min(n - 1)
}

/// Where row `i` shows while row `from` is held over slot `to`: the rest close up around the
/// gap it would land in.
fn shown_slot(i: usize, from: usize, to: usize) -> usize {
    if i == from {
        return to;
    }
    let j = if i > from { i - 1 } else { i };
    if j >= to { j + 1 } else { j }
}

/// The scroll, in pixels a second, for a dragged row's pointer `y` from the top of a scrolled
/// area `page` tall: up (negative) near its top, down near its bottom, faster the nearer, and
/// none in between.
fn autoscroll_speed(y: f64, page: f64) -> f64 {
    let edge = EDGE.min(page / 4.0);
    if edge <= 0.0 {
        return 0.0;
    }
    if y < edge {
        -MAX_SCROLL * ((edge - y) / edge).min(1.0)
    } else if y > page - edge {
        MAX_SCROLL * ((y - (page - edge)) / edge).min(1.0)
    } else {
        0.0
    }
}

/// A row's subtitle: "12 items", or "Hidden · 12 items".
fn count_text(count: usize, hidden: bool) -> String {
    let items = if count == 1 {
        "1 item".to_owned()
    } else {
        format!("{count} items")
    };
    if hidden {
        format!("Hidden · {items}")
    } else {
        items
    }
}

/// What a screen reader says for a row: "Mixes, 12 items, hidden, 3 of 6".
fn row_label(title: &str, count: usize, hidden: bool, pos: usize, total: usize) -> String {
    let items = count_text(count, false);
    let hidden = if hidden { ", hidden" } else { "" };
    format!("{title}, {items}{hidden}, {} of {total}", pos + 1)
}

fn ease(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}

fn animations() -> bool {
    gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations())
}

/// A shelf's row: grip, covers, title and count, and its eye.
struct Row {
    key: ShelfKey,
    root: gtk::Box,
    /// All but the eye, which a hidden shelf dims.
    content: gtk::Box,
    fan: gtk::Fixed,
    covers: RefCell<Vec<Cover>>,
    art: RefCell<Option<Vec<String>>>,
    title: gtk::Label,
    sub: gtk::Label,
    eye: gtk::Button,
    eye_icon: gtk::DrawingArea,
    /// The accessible label last set.
    label: RefCell<String>,
    /// Where it shows, where it is going, and where and when it set off.
    y: Cell<f64>,
    target: Cell<f64>,
    from: Cell<f64>,
    start: Cell<Option<Instant>>,
}

impl Row {
    fn new(key: ShelfKey) -> Rc<Row> {
        let root = glib::Object::builder::<gtk::Box>()
            .property("orientation", gtk::Orientation::Horizontal)
            .property("spacing", 12)
            .property("accessible-role", gtk::AccessibleRole::ListItem)
            .build();
        root.add_css_class("editor-row");
        root.set_cursor_from_name(Some("grab"));
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        content.set_hexpand(true);
        content.set_valign(gtk::Align::Center);
        let grip = icons::icon(Icon::Grip, 16);
        grip.add_css_class("grip");
        let fan = gtk::Fixed::new();
        fan.set_size_request(COVER + (FAN as i32 - 1) * FAN_STEP, COVER);
        fan.set_valign(gtk::Align::Center);
        fan.set_can_target(false);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_valign(gtk::Align::Center);
        text.set_hexpand(true);
        let title = theme::label("", &["editor-title"]);
        title.set_max_width_chars(1);
        let sub = theme::label("", &["subtitle"]);
        sub.set_max_width_chars(1);
        text.append(&title);
        text.append(&sub);
        content.append(&grip);
        content.append(&fan);
        content.append(&text);
        let eye = icons::icon_button(Icon::Eye, 16, "Hide", &["icon-btn"]);
        eye.set_valign(gtk::Align::Center);
        eye.set_focusable(false);
        eye.set_cursor_from_name(Some("default"));
        let eye_icon = eye
            .child()
            .and_downcast::<gtk::DrawingArea>()
            .expect("an icon button's child is its icon");
        root.append(&content);
        root.append(&eye);
        let k = key.clone();
        eye.connect_clicked(move |_| {
            ui::with(|ui| ui.toggle_shelf_hidden(k.clone()));
        });
        Rc::new(Row {
            key,
            root,
            content,
            fan,
            covers: RefCell::new(Vec::new()),
            art: RefCell::new(None),
            title,
            sub,
            eye,
            eye_icon,
            label: RefCell::new(String::new()),
            y: Cell::new(0.0),
            target: Cell::new(0.0),
            from: Cell::new(0.0),
            start: Cell::new(None),
        })
    }

    fn update(&self, r: &EditorRow, pos: usize, total: usize) {
        theme::set_text(&self.title, &r.title);
        theme::set_text(&self.sub, &count_text(r.count, r.hidden));
        self.title.set_tooltip_text(Some(&r.title));
        self.content.set_opacity(if r.hidden { DIM } else { 1.0 });
        icons::swap(
            &self.eye_icon,
            if r.hidden { Icon::EyeOff } else { Icon::Eye },
        );
        let tip = if r.hidden { "Show" } else { "Hide" };
        self.eye.set_tooltip_text(Some(tip));
        self.eye
            .update_property(&[gtk::accessible::Property::Label(&format!(
                "{tip} {}",
                r.title
            ))]);
        self.set_art(&r.art, r.key == ShelfKey::Pinned);
        let label = row_label(&r.title, r.count, r.hidden, pos, total);
        if *self.label.borrow() != label {
            self.root
                .update_property(&[gtk::accessible::Property::Label(&label)]);
            *self.label.borrow_mut() = label;
        }
    }

    /// Up to three covers fanned out, the first in front; a placeholder without any, or the
    /// pin for the pinned shelf.
    fn set_art(&self, art: &[String], pinned: bool) {
        if self.art.borrow().as_deref() == Some(art) {
            return;
        }
        *self.art.borrow_mut() = Some(art.to_vec());
        while let Some(c) = self.fan.first_child() {
            self.fan.remove(&c);
        }
        let mut covers = Vec::new();
        if art.is_empty() && pinned {
            let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
            theme::classes(&frame, &["cover", "fan"]);
            frame.set_size_request(COVER, COVER);
            let pin = icons::icon(Icon::Pin, 18);
            pin.set_vexpand(true);
            frame.append(&pin);
            self.fan.put(&frame, 0.0, 0.0);
        } else if art.is_empty() {
            let c = Cover::new(COVER, &["fan"], false);
            self.fan.put(&c.root, 0.0, 0.0);
            covers.push(c);
        } else {
            // Behind first: a later child of a fixed draws over an earlier one.
            for (i, url) in art.iter().take(FAN).enumerate().rev() {
                let c = Cover::new(COVER, &["fan"], false);
                c.set_url(Some(url));
                self.fan.put(&c.root, f64::from(i as i32 * FAN_STEP), 0.0);
                covers.push(c);
            }
        }
        *self.covers.borrow_mut() = covers;
    }

    /// Sends the row toward `to`, eased from where it shows now.
    fn retarget(&self, to: f64) {
        if self.target.replace(to) == to && (self.start.get().is_some() || self.y.get() == to) {
            return;
        }
        if animations() {
            self.from.set(self.y.get());
            self.start.set(Some(Instant::now()));
        } else {
            self.y.set(to);
            self.start.set(None);
        }
    }

    /// Moves the row along its slide; true while it has further to go.
    fn advance(&self, now: Instant) -> bool {
        let Some(start) = self.start.get() else {
            return false;
        };
        let t = (now.saturating_duration_since(start).as_secs_f64() / SLIDE.as_secs_f64()).min(1.0);
        let (from, to) = (self.from.get(), self.target.get());
        self.y.set(from + (to - from) * ease(t));
        if t >= 1.0 {
            self.start.set(None);
            false
        } else {
            true
        }
    }
}

/// A row held by the pointer.
#[derive(Clone, Debug)]
struct Drag {
    from: usize,
    /// The pointer's y in the list when pressed, and how far below the row's top that was.
    start: f64,
    grab: f64,
    /// The pointer's y in the list at the last motion, the scroll then, and its y from the
    /// scrolled area's top, which stays while the pointer does.
    at: f64,
    scroll_at: f64,
    view_y: f64,
    /// Past `LIFT_AT`: the row follows the pointer and the rest make room.
    lifted: bool,
    slot: usize,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct RowList {
        pub(super) rows: RefCell<Vec<Rc<Row>>>,
        pub(super) drag: RefCell<Option<Drag>>,
        pub(super) selected: RefCell<Option<ShelfKey>>,
        pub(super) ticking: Cell<bool>,
        pub(super) last_frame: Cell<Option<i64>>,
        pub(super) scroll: glib::WeakRef<gtk::ScrolledWindow>,
        pub(super) gesture: RefCell<Option<gtk::GestureDrag>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RowList {
        const NAME: &'static str = "RequiemShelfRows";
        type Type = super::RowList;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_accessible_role(gtk::AccessibleRole::List);
        }
    }

    impl ObjectImpl for RowList {
        fn dispose(&self) {
            for row in self.rows.borrow_mut().drain(..) {
                row.root.unparent();
            }
        }
    }

    impl WidgetImpl for RowList {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, orientation: gtk::Orientation, _for: i32) -> (i32, i32, i32, i32) {
            let rows = self.rows.borrow();
            if orientation == gtk::Orientation::Horizontal {
                let min = rows
                    .iter()
                    .map(|r| r.root.measure(orientation, -1).0)
                    .max()
                    .unwrap_or(0);
                return (min, MAX_W.max(min), -1, -1);
            }
            let n = rows.len() as f64;
            let h = if rows.is_empty() {
                0
            } else {
                (n * PITCH - ROW_GAP) as i32
            };
            (h, h, -1, -1)
        }

        fn size_allocate(&self, width: i32, _height: i32, _baseline: i32) {
            let w = width.min(MAX_W);
            for row in self.rows.borrow().iter() {
                row.root.size_allocate(
                    &gtk::Allocation::new(0, row.y.get().round() as i32, w, ROW_H as i32),
                    -1,
                );
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let held = self
                .drag
                .borrow()
                .as_ref()
                .filter(|d| d.lifted)
                .map(|d| d.from);
            let rows = self.rows.borrow();
            for (i, row) in rows.iter().enumerate() {
                if Some(i) != held {
                    obj.snapshot_child(&row.root, snapshot);
                }
            }
            // The held row over the rest.
            if let Some(row) = held.and_then(|i| rows.get(i)) {
                obj.snapshot_child(&row.root, snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub struct RowList(ObjectSubclass<imp::RowList>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl RowList {
    fn new(scroll: &gtk::ScrolledWindow) -> RowList {
        let list: RowList = glib::Object::new();
        list.imp().scroll.set(Some(scroll));
        let g = gtk::GestureDrag::new();
        g.set_button(gdk::BUTTON_PRIMARY);
        let weak = list.downgrade();
        g.connect_drag_begin(move |g, x, y| {
            if let Some(l) = weak.upgrade()
                && !l.drag_begin(x, y)
            {
                g.set_state(gtk::EventSequenceState::Denied);
            }
        });
        let weak = list.downgrade();
        g.connect_drag_update(move |g, _, dy| {
            if let Some(l) = weak.upgrade()
                && l.drag_motion(dy)
            {
                g.set_state(gtk::EventSequenceState::Claimed);
            }
        });
        let weak = list.downgrade();
        g.connect_drag_end(move |_, _, _| {
            if let Some(l) = weak.upgrade() {
                l.drag_end();
            }
        });
        let weak = list.downgrade();
        g.connect_cancel(move |_, _| {
            if let Some(l) = weak.upgrade() {
                l.cancel_drag();
            }
        });
        list.add_controller(g.clone());
        *list.imp().gesture.borrow_mut() = Some(g);
        list
    }

    fn adjustment(&self) -> Option<gtk::Adjustment> {
        self.imp().scroll.upgrade().map(|s| s.vadjustment())
    }

    fn scroll_value(&self) -> f64 {
        self.adjustment().map_or(0.0, |a| a.value())
    }

    /// Shows `rows`, keeping the row of each shelf it already shows where it is and sliding it
    /// to its new place.
    fn set_rows(&self, rows: &[EditorRow]) {
        let imp = self.imp();
        let old = imp.rows.take();
        let mut next: Vec<Rc<Row>> = Vec::with_capacity(rows.len());
        for (i, r) in rows.iter().enumerate() {
            let row = match old.iter().find(|o| o.key == r.key) {
                Some(o) => o.clone(),
                None => {
                    let row = Row::new(r.key.clone());
                    let y = i as f64 * PITCH;
                    row.y.set(y);
                    row.target.set(y);
                    row
                }
            };
            row.update(r, i, rows.len());
            next.push(row);
        }
        for o in &old {
            if !next.iter().any(|n| Rc::ptr_eq(n, o)) {
                o.root.unparent();
            }
        }
        // GTK exposes the widget sibling order to assistive technology.
        let mut previous = None;
        for row in &next {
            row.root.insert_after(self, previous);
            previous = Some(&row.root);
        }
        let keys = |v: &[Rc<Row>]| v.iter().map(|r| r.key.clone()).collect::<Vec<_>>();
        let changed = keys(&old) != keys(&next);
        *imp.rows.borrow_mut() = next;
        // A drag over rows that moved under it would drop somewhere else than shown.
        if changed && imp.drag.borrow().is_some() {
            self.cancel_drag();
        }
        let gone = imp
            .selected
            .borrow()
            .as_ref()
            .is_some_and(|k| !rows.iter().any(|r| r.key == *k));
        if gone {
            *imp.selected.borrow_mut() = None;
        }
        self.show_selected();
        self.layout_targets();
        self.queue_resize();
    }

    #[cfg(test)]
    fn keys(&self) -> Vec<ShelfKey> {
        self.imp()
            .rows
            .borrow()
            .iter()
            .map(|r| r.key.clone())
            .collect()
    }

    /// Sends every row but a held one toward its place.
    fn layout_targets(&self) {
        let drag = self.imp().drag.borrow().clone().filter(|d| d.lifted);
        for (i, row) in self.imp().rows.borrow().iter().enumerate() {
            match &drag {
                Some(d) if i == d.from => {}
                Some(d) => row.retarget(shown_slot(i, d.from, d.slot) as f64 * PITCH),
                None => row.retarget(i as f64 * PITCH),
            }
        }
        self.ensure_ticking();
        self.queue_allocate();
    }

    fn ensure_ticking(&self) {
        let imp = self.imp();
        let moving = imp.rows.borrow().iter().any(|r| r.start.get().is_some());
        let held = imp.drag.borrow().as_ref().is_some_and(|d| d.lifted);
        if !(moving || held) || imp.ticking.replace(true) {
            return;
        }
        imp.last_frame.set(None);
        self.add_tick_callback(|list, clock| list.tick(clock));
    }

    fn tick(&self, clock: &gdk::FrameClock) -> glib::ControlFlow {
        let imp = self.imp();
        let now_us = clock.frame_time();
        let dt = imp
            .last_frame
            .replace(Some(now_us))
            .map_or(0.0, |t| (now_us - t) as f64 / 1e6)
            .clamp(0.0, 0.1);
        let held = imp.drag.borrow().clone().filter(|d| d.lifted);
        if let (Some(d), Some(adj)) = (&held, self.adjustment()) {
            let speed = autoscroll_speed(d.view_y, adj.page_size());
            if speed != 0.0 && dt > 0.0 {
                let max = (adj.upper() - adj.page_size()).max(adj.lower());
                let to = (adj.value() + speed * dt).clamp(adj.lower(), max);
                if to != adj.value() {
                    adj.set_value(to);
                    self.follow_pointer();
                }
            }
        }
        let now = Instant::now();
        let mut moving = false;
        for row in imp.rows.borrow().iter() {
            moving |= row.advance(now);
        }
        self.queue_allocate();
        if moving || held.is_some() {
            glib::ControlFlow::Continue
        } else {
            imp.ticking.set(false);
            imp.last_frame.set(None);
            glib::ControlFlow::Break
        }
    }

    /// Puts the held row under the pointer, clamped to the list, and opens the gap below it.
    fn follow_pointer(&self) {
        let imp = self.imp();
        let Some(mut d) = imp.drag.borrow().clone().filter(|d| d.lifted) else {
            return;
        };
        let n = imp.rows.borrow().len();
        let pointer = d.at + (self.scroll_value() - d.scroll_at);
        let top = (pointer - d.grab).clamp(0.0, n.saturating_sub(1) as f64 * PITCH);
        if let Some(row) = imp.rows.borrow().get(d.from) {
            row.y.set(top);
            row.start.set(None);
        }
        let slot = slot_at(top, n);
        let moved = slot != d.slot;
        d.slot = slot;
        *imp.drag.borrow_mut() = Some(d);
        if moved {
            self.layout_targets();
        }
        self.queue_allocate();
    }

    /// A press at (`x`, `y`): on a row, and not on its eye, it may become a drag.
    fn drag_begin(&self, x: f64, y: f64) -> bool {
        let imp = self.imp();
        if imp.drag.borrow().is_some() || x < 0.0 || x > f64::from(self.width().min(MAX_W)) {
            return false;
        }
        let on_button = self.pick(x, y, gtk::PickFlags::DEFAULT).is_some_and(|w| {
            w.is::<gtk::Button>() || w.ancestor(gtk::Button::static_type()).is_some()
        });
        if on_button {
            return false;
        }
        let rows = imp.rows.borrow();
        let Some(from) = rows
            .iter()
            .position(|r| y >= r.y.get() && y < r.y.get() + ROW_H)
        else {
            return false;
        };
        let grab = y - rows[from].y.get();
        drop(rows);
        *imp.drag.borrow_mut() = Some(Drag {
            from,
            start: y,
            grab,
            at: y,
            scroll_at: self.scroll_value(),
            view_y: 0.0,
            lifted: false,
            slot: from,
        });
        true
    }

    /// The pointer `dy` below where it was pressed; true once the row is lifted.
    fn drag_motion(&self, dy: f64) -> bool {
        let imp = self.imp();
        let Some(mut d) = imp.drag.borrow().clone() else {
            return false;
        };
        if !d.lifted {
            if dy.abs() <= LIFT_AT {
                return false;
            }
            d.lifted = true;
            if let Some(row) = imp.rows.borrow().get(d.from) {
                row.root.add_css_class("lifted");
                row.root.set_cursor_from_name(Some("grabbing"));
            }
            self.set_cursor_from_name(Some("grabbing"));
        }
        d.at = d.start + dy;
        d.scroll_at = self.scroll_value();
        d.view_y = imp
            .scroll
            .upgrade()
            .and_then(|s| self.compute_point(&s, &gtk::graphene::Point::new(0.0, d.at as f32)))
            .map_or(d.at, |p| f64::from(p.y()));
        *imp.drag.borrow_mut() = Some(d);
        self.follow_pointer();
        self.ensure_ticking();
        true
    }

    /// The press let go: a lifted row settles into its slot, and the shelf moves there.
    fn drag_end(&self) {
        let imp = self.imp();
        let Some(d) = imp.drag.take() else { return };
        self.set_cursor_from_name(None);
        if !d.lifted {
            return;
        }
        let key = {
            let mut rows = imp.rows.borrow_mut();
            let row = rows.remove(d.from);
            row.root.remove_css_class("lifted");
            row.root.set_cursor_from_name(Some("grab"));
            let key = row.key.clone();
            let at = d.slot.min(rows.len());
            rows.insert(at, row);
            key
        };
        self.layout_targets();
        if d.slot != d.from {
            ui::with(|ui| ui.move_shelf(key, d.slot));
        }
    }

    /// Lets go of a drag where it started, its row sliding back; false when there is none.
    fn cancel_drag(&self) -> bool {
        let imp = self.imp();
        let Some(d) = imp.drag.take() else {
            return false;
        };
        self.set_cursor_from_name(None);
        if let Some(row) = imp.rows.borrow().get(d.from) {
            row.root.remove_css_class("lifted");
            row.root.set_cursor_from_name(Some("grab"));
        }
        let g = imp.gesture.borrow().clone();
        if let Some(g) = g {
            g.reset();
        }
        self.layout_targets();
        true
    }

    fn selected_index(&self) -> Option<usize> {
        let key = self.imp().selected.borrow().clone()?;
        self.imp().rows.borrow().iter().position(|r| r.key == key)
    }

    /// Moves the keyboard's ring `delta` rows, onto the first row when none has it.
    fn step(&self, delta: isize) {
        let n = self.imp().rows.borrow().len();
        if n == 0 {
            return;
        }
        let i = match self.selected_index() {
            Some(i) => (i as isize + delta).clamp(0, n as isize - 1) as usize,
            None if delta < 0 => n - 1,
            None => 0,
        };
        let key = self.imp().rows.borrow()[i].key.clone();
        *self.imp().selected.borrow_mut() = Some(key);
        self.show_selected();
    }

    fn show_selected(&self) {
        let key = self.imp().selected.borrow().clone();
        for row in self.imp().rows.borrow().iter() {
            theme::toggle_class(&row.root, "selected", key.as_ref() == Some(&row.key));
        }
    }

    fn covers_loading(&self) -> bool {
        self.imp()
            .rows
            .borrow()
            .iter()
            .any(|r| r.covers.borrow().iter().any(Cover::is_loading))
    }
}

/// The editor's page: its header and its rows, scrolled.
pub struct Editor {
    pub root: gtk::ScrolledWindow,
    column: gtk::Box,
    list: RowList,
    reset: gtk::Button,
    #[cfg_attr(not(test), allow(dead_code))]
    done: gtk::Button,
}

impl Editor {
    pub fn new() -> Editor {
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // As wide as the rows, which ask for `MAX_W`, or the page if narrower.
        column.set_halign(gtk::Align::Start);
        column.set_margin_start(PAD);
        column.set_margin_end(PAD);
        column.set_margin_top(TOP);
        column.set_margin_bottom(PAD);
        let root = widgets::vscroll(&column);
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let words = gtk::Box::new(gtk::Orientation::Vertical, 4);
        words.set_hexpand(true);
        words.append(&widgets::page_title("Customize Home"));
        let sub = theme::label(
            "Drag shelves into the order you like. Hidden shelves stay off Home.",
            &["muted"],
        );
        theme::two_lines(&sub);
        words.append(&sub);
        let reset = icons::button(None, "Reset", &["btn"]);
        let done = icons::button(None, "Done", &["btn", "primary"]);
        for b in [&reset, &done] {
            b.set_valign(gtk::Align::Center);
            b.set_focus_on_click(false);
        }
        reset.connect_clicked(|_| {
            ui::with(|ui| ui.reset_home_layout());
        });
        done.connect_clicked(|_| {
            ui::with(|ui| ui.customize_home(false));
        });
        head.append(&words);
        head.append(&reset);
        head.append(&done);
        let list = RowList::new(&root);
        list.set_margin_top(20);
        column.append(&head);
        column.append(&list);
        Editor {
            root,
            column,
            list,
            reset,
            done,
        }
    }

    /// Shows `rows`; Reset is live when `can_reset`.
    pub fn set(&self, rows: &[EditorRow], can_reset: bool) {
        self.reset.set_sensitive(can_reset);
        self.list.set_rows(rows);
        self.reveal_selected();
    }

    /// The ↑ and ↓ keys: the ring to the next row up or down.
    pub fn step(&self, delta: isize) {
        self.list.step(delta);
        self.reveal_selected();
    }

    /// The shelf the keyboard's ring is on.
    pub fn selected(&self) -> Option<ShelfKey> {
        self.list.imp().selected.borrow().clone()
    }

    /// Esc in a drag; false when there is none.
    pub fn cancel_drag(&self) -> bool {
        self.list.cancel_drag()
    }

    /// Scrolls the ring's row into view, at the place it is sliding to.
    fn reveal_selected(&self) {
        let Some(i) = self.list.selected_index() else {
            return;
        };
        let Some((top, _)) = widgets::span_in(&self.list, &self.column) else {
            return;
        };
        widgets::reveal(&self.root, top + i as f64 * PITCH, ROW_H);
    }

    pub fn covers_loading(&self) -> bool {
        self.list.covers_loading()
    }
}

#[cfg(test)]
impl Editor {
    pub fn keys(&self) -> Vec<ShelfKey> {
        self.list.keys()
    }

    pub fn assert_accessible_order(&self) {
        let mut child = self.list.first_child();
        for row in self.list.imp().rows.borrow().iter() {
            assert_eq!(child.as_ref(), Some(row.root.upcast_ref()));
            child = child.and_then(|widget| widget.next_sibling());
        }
        assert!(child.is_none());
    }

    pub fn labels(&self) -> Vec<String> {
        self.list
            .imp()
            .rows
            .borrow()
            .iter()
            .map(|r| r.label.borrow().clone())
            .collect()
    }

    pub fn done(&self) -> &gtk::Button {
        &self.done
    }

    /// Presses row `i` at its middle and drags it `dy` down, as the gesture would; true when
    /// the row lifted.
    pub fn press_and_drag(&self, i: usize, dy: f64) -> bool {
        let y = i as f64 * PITCH + ROW_H / 2.0;
        self.list.drag_begin(24.0, y) && self.list.drag_motion(dy)
    }

    /// Moves the held row to `dy` below its press.
    pub fn drag_to(&self, dy: f64) {
        self.list.drag_motion(dy);
    }

    pub fn release(&self) {
        self.list.drag_end();
    }

    /// Where each row shows now.
    pub fn shown_ys(&self) -> Vec<f64> {
        self.list
            .imp()
            .rows
            .borrow()
            .iter()
            .map(|r| r.y.get())
            .collect()
    }

    pub const PITCH: f64 = PITCH;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_row_lands_in_the_slot_nearest_its_top() {
        assert_eq!(slot_at(0.0, 5), 0);
        assert_eq!(slot_at(PITCH * 0.49, 5), 0);
        assert_eq!(slot_at(PITCH * 0.51, 5), 1);
        assert_eq!(slot_at(PITCH * 2.0, 5), 2);
        // Clamped to the list both ways.
        assert_eq!(slot_at(-200.0, 5), 0);
        assert_eq!(slot_at(PITCH * 40.0, 5), 4);
        assert_eq!(slot_at(10.0, 0), 0);
    }

    /// The rows' order once row `from` is dropped at `to`, as `MoveShelf` moves it.
    fn moved(n: usize, from: usize, to: usize) -> Vec<usize> {
        let mut order: Vec<usize> = (0..n).collect();
        let r = order.remove(from);
        order.insert(to, r);
        order
    }

    #[test]
    fn the_gap_opens_where_move_shelf_puts_the_row_dragging_up_or_down() {
        for n in 1..6 {
            for from in 0..n {
                for to in 0..n {
                    let mut shown = vec![usize::MAX; n];
                    for i in 0..n {
                        shown[shown_slot(i, from, to)] = i;
                    }
                    assert_eq!(shown, moved(n, from, to), "{n} rows, {from} to {to}");
                }
            }
        }
        // Down: the rows between slide up; up: they slide down.
        assert_eq!(
            (0..4).map(|i| shown_slot(i, 0, 2)).collect::<Vec<_>>(),
            [2, 0, 1, 3]
        );
        assert_eq!(
            (0..4).map(|i| shown_slot(i, 3, 1)).collect::<Vec<_>>(),
            [0, 2, 3, 1]
        );
    }

    #[test]
    fn autoscroll_runs_only_near_the_edges_and_faster_nearer() {
        let page = 600.0;
        assert_eq!(autoscroll_speed(300.0, page), 0.0);
        assert_eq!(autoscroll_speed(EDGE, page), 0.0);
        assert_eq!(autoscroll_speed(page - EDGE, page), 0.0);
        let near_top = autoscroll_speed(EDGE / 2.0, page);
        assert!(near_top < 0.0 && near_top > -MAX_SCROLL);
        assert!(autoscroll_speed(2.0, page) < near_top);
        assert_eq!(autoscroll_speed(-50.0, page), -MAX_SCROLL);
        let near_bottom = autoscroll_speed(page - EDGE / 2.0, page);
        assert!(near_bottom > 0.0 && near_bottom < MAX_SCROLL);
        assert_eq!(autoscroll_speed(page + 30.0, page), MAX_SCROLL);
        // A short page keeps a middle where nothing scrolls.
        assert_eq!(autoscroll_speed(50.0, 100.0), 0.0);
        assert_eq!(autoscroll_speed(10.0, 0.0), 0.0);
    }

    #[test]
    fn rows_say_their_count_whether_hidden_and_their_place() {
        assert_eq!(count_text(12, false), "12 items");
        assert_eq!(count_text(1, false), "1 item");
        assert_eq!(count_text(3, true), "Hidden · 3 items");
        assert_eq!(
            row_label("Mixes", 12, false, 0, 6),
            "Mixes, 12 items, 1 of 6"
        );
        assert_eq!(
            row_label("Mixes", 12, true, 2, 6),
            "Mixes, 12 items, hidden, 3 of 6"
        );
    }
}
