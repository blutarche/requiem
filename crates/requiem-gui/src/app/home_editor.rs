//! Home's Customize editor: a row per shelf, dragged into the order the user likes, each with
//! an eye that hides or shows it on Home.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityGroupRole, NSAnimatablePropertyContainer, NSBorderType,
    NSColor, NSControl, NSCursor, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType,
    NSFocusRingType, NSResponder, NSScrollView, NSTextField, NSView, NSWindowOrderingMode,
};
use objc2_core_foundation::{CGFloat, CGSize};
use objc2_foundation::{MainThreadMarker, NSEdgeInsets, NSPoint, NSRect, NSSize};
use requiem_macos::artwork::{Cover, Placeholder};

use super::cover_grid;
use super::shelves::FlippedView;
use super::theme::{self, Icon, Weight};
use super::widgets::{self, FLEX_H, FLEX_W, HoverButton, PIN_RIGHT, rect};
use crate::vm::{EditorRow, Intent, ShelfKey};

pub const ROW_H: CGFloat = 64.0;
const ROW_GAP: CGFloat = 8.0;
/// From one row's top to the next one's.
pub const PITCH: CGFloat = ROW_H + ROW_GAP;
/// The rows' widest, and their left edge: where Home's shelf titles start.
const MAX_W: CGFloat = 720.0;
const PAD: CGFloat = 24.0;
/// Above the first row, and below the last.
pub const LIST_TOP: CGFloat = 8.0;
const ROW_RADIUS: CGFloat = 10.0;
const COVER: CGFloat = 40.0;
const COVER_RADIUS: CGFloat = 6.0;
/// How far each cover of a row's fan sits right of the one in front of it.
const FAN: CGFloat = 14.0;
const FAN_COVERS: usize = 3;
const GRIP: CGFloat = 16.0;
const GRIP_X: CGFloat = 12.0;
const FAN_X: CGFloat = 36.0;
const TEXT_X: CGFloat = FAN_X + COVER + (FAN_COVERS - 1) as CGFloat * FAN + 14.0;
const EYE: CGFloat = 28.0;
const EYE_RIGHT: CGFloat = 14.0;
/// A hidden row's content, apart from its eye.
const HIDDEN_ALPHA: CGFloat = 0.45;
/// How far a press moves up or down before it lifts its row.
const DRAG_SLOP: CGFloat = 4.0;
/// The other rows sliding to open a gap, and a dropped row settling.
const SLIDE: Duration = Duration::from_millis(150);
/// Within this of the visible area's top or bottom, a drag scrolls the list.
const EDGE: CGFloat = 48.0;
/// The fastest a drag scrolls the list, in points a tick.
const MAX_SCROLL: CGFloat = 16.0;
const TICK: f64 = 1.0 / 60.0;
const HEAD_H: CGFloat = 76.0;
const BUTTON_H: CGFloat = 32.0;
const BUTTON_GAP: CGFloat = 8.0;

const KEY_TAB: u16 = 48;
const KEY_RETURN: u16 = 36;
const KEY_SPACE: u16 = 49;
const KEY_ESCAPE: u16 = 53;
const KEY_ENTER: u16 = 76;
const KEY_DOWN: u16 = 125;
const KEY_UP: u16 = 126;

/// The slot, of `n`, that a lifted row whose top is at `top` in the list lands in: the one
/// its middle is over.
pub fn target_slot(top: CGFloat, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let middle = top - LIST_TOP + ROW_H / 2.0 + ROW_GAP / 2.0;
    ((middle / PITCH).floor().max(0.0) as usize).min(n - 1)
}

/// The top of a row lifted from `start` and dragged `dy`, kept within a list of `n` rows.
pub fn lifted_top(start: CGFloat, dy: CGFloat, n: usize) -> CGFloat {
    let last = LIST_TOP + n.saturating_sub(1) as CGFloat * PITCH;
    (start + dy).clamp(LIST_TOP, last)
}

/// How far a drag with the pointer `y` below the top of a visible area `height` tall scrolls
/// the list each tick: up, negative, near its top, down near its bottom, faster the nearer
/// the edge; nothing in between.
pub fn scroll_speed(y: CGFloat, height: CGFloat) -> CGFloat {
    let depth = if y < EDGE {
        y - EDGE
    } else if y > height - EDGE {
        y - (height - EDGE)
    } else {
        return 0.0;
    };
    (depth / EDGE * MAX_SCROLL).clamp(-MAX_SCROLL, MAX_SCROLL)
}

/// Where row `i` shows while row `from` is held over slot `to`: the rows between slide over
/// to open a gap there.
fn slot_while_dragging(i: usize, from: usize, to: usize) -> usize {
    if from < to && i > from && i <= to {
        i - 1
    } else if to < from && i >= to && i < from {
        i + 1
    } else {
        i
    }
}

/// A row's width in a list `width` wide.
fn row_w(width: CGFloat) -> CGFloat {
    (width - 2.0 * PAD).clamp(0.0, MAX_W)
}

fn slot_frame(slot: usize, width: CGFloat) -> NSRect {
    rect(PAD, LIST_TOP + slot as CGFloat * PITCH, row_w(width), ROW_H)
}

fn items(n: usize) -> String {
    if n == 1 {
        "1 item".to_owned()
    } else {
        format!("{n} items")
    }
}

/// A row's muted line: its count, after "Hidden" when it is.
fn subtitle(row: &EditorRow) -> String {
    if row.hidden {
        format!("Hidden \u{B7} {}", items(row.count))
    } else {
        items(row.count)
    }
}

/// What VoiceOver reads for the row at `pos` (from 0) of `total`.
fn spoken(row: &EditorRow, pos: usize, total: usize) -> String {
    let mut parts = vec![row.title.clone(), items(row.count)];
    if row.hidden {
        parts.push("hidden".to_owned());
    }
    parts.push(format!("{} of {total}", pos + 1));
    parts.join(", ")
}

fn eye_tip(hidden: bool) -> &'static str {
    if hidden { "Show" } else { "Hide" }
}

pub struct ListIvars {
    editor: RefCell<Weak<Inner>>,
}

define_class!(
    /// The rows' document. It takes the keyboard, and is the target of the editor's buttons.
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ListIvars]
    pub struct EditorList;

    impl EditorList {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let handled = self
                .editor()
                .is_some_and(|e| e.key(event.keyCode(), event.modifierFlags()));
            if !handled {
                // SAFETY: `keyDown:` is NSResponder's, called on the superclass.
                let _: () = unsafe { msg_send![super(self), keyDown: event] };
            }
        }

        #[unsafe(method(toggleShelfHidden:))]
        fn toggle_shelf_hidden(&self, sender: Option<&NSControl>) {
            if let (Some(e), Some(b)) = (self.editor(), sender) {
                e.toggle_hidden(b.tag() as usize);
            }
        }

        #[unsafe(method(resetHomeLayout:))]
        fn reset_home_layout(&self, _sender: Option<&AnyObject>) {
            if let Some(e) = self.editor() {
                (e.on_intent)(Intent::ResetHomeLayout);
            }
        }

        #[unsafe(method(doneCustomizing:))]
        fn done_customizing(&self, _sender: Option<&AnyObject>) {
            if let Some(e) = self.editor() {
                (e.on_intent)(Intent::CustomizeHome(false));
            }
        }
    }
);

impl EditorList {
    fn editor(&self) -> Option<Rc<Inner>> {
        self.ivars().editor.borrow().upgrade()
    }
}

pub struct RowIvars {
    editor: Weak<Inner>,
}

define_class!(
    /// One shelf's row: a press on it, off its eye, drags it.
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RowIvars]
    pub struct EditorRowView;

    impl EditorRowView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        /// The eye takes its own clicks; the rest of the row is the row's.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            // SAFETY: `hitTest:` is NSView's, called on the superclass.
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: point] };
            match hit {
                Some(v) if v.downcast_ref::<HoverButton>().is_some() => Some(v),
                Some(_) => Some(Retained::into_super(objc2::Message::retain(self))),
                None => None,
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(editor) = self.ivars().editor.upgrade() {
                editor.track(self, event);
            }
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let grip = rect(0.0, 0.0, FAN_X, self.bounds().size.height);
            self.addCursorRect_cursor(grip, &NSCursor::openHandCursor());
        }
    }
);

impl EditorRowView {
    fn new(mtm: MainThreadMarker, frame: NSRect, editor: Weak<Inner>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RowIvars { editor });
        // SAFETY: `initWithFrame:` is NSView's designated initializer.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

/// A row's views, and the row they show.
struct RowParts {
    row: EditorRow,
    view: Retained<EditorRowView>,
    /// Everything but the eye, which a hidden row dims.
    content: Retained<FlippedView>,
    fan: Retained<FlippedView>,
    title: Retained<NSTextField>,
    sub: Retained<NSTextField>,
    eye: Retained<HoverButton>,
}

struct Inner {
    mtm: MainThreadMarker,
    reset: Retained<HoverButton>,
    scroll: Retained<NSScrollView>,
    list: Retained<EditorList>,
    rows: RefCell<Vec<RowParts>>,
    /// The row the keyboard is on, by its shelf.
    selected: RefCell<Option<ShelfKey>>,
    dragging: Cell<bool>,
    /// The rows a `set` during a drag brought, for once it ends.
    pending: RefCell<Option<(Vec<EditorRow>, bool)>>,
    on_intent: Box<dyn Fn(Intent)>,
}

pub struct HomeEditor {
    pub view: Retained<NSView>,
    inner: Rc<Inner>,
}

impl HomeEditor {
    /// An editor in `frame`, which sends what the user does as `on_intent`: `MoveShelf`,
    /// `MoveShelfBy`, `SetShelfHidden`, `ResetHomeLayout`, and `CustomizeHome(false)` for Done.
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        on_intent: impl Fn(Intent) + 'static,
    ) -> HomeEditor {
        let (w, h) = (frame.size.width, frame.size.height);
        // SAFETY: `initWithFrame:` is NSView's designated initializer.
        let view: Retained<FlippedView> =
            unsafe { msg_send![FlippedView::alloc(mtm), initWithFrame: frame] };
        view.setAutoresizingMask(FLEX_W | FLEX_H);

        let list = EditorList::alloc(mtm).set_ivars(ListIvars {
            editor: RefCell::new(Weak::new()),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer.
        let list: Retained<EditorList> =
            unsafe { msg_send![super(list), initWithFrame: rect(0.0, 0.0, w, 0.0)] };
        list.setAutoresizingMask(FLEX_W);
        list.setFocusRingType(NSFocusRingType::None);
        let target: &AnyObject = list.as_ref();

        let title = widgets::label(
            mtm,
            "Customize Home",
            &widgets::page_title_font(),
            &theme::ink(),
        );
        let title_h = widgets::line_height(&widgets::page_title_font());
        title.setFrame(rect(PAD, 12.0, w - 2.0 * PAD, title_h));
        title.setAutoresizingMask(FLEX_W);
        let sub_font = theme::font(13.0, Weight::Regular);
        let sub = widgets::label(
            mtm,
            "Drag shelves into the order you like. Hidden shelves stay off Home.",
            &sub_font,
            &theme::muted(),
        );
        sub.setFrame(rect(
            PAD,
            12.0 + title_h + 2.0,
            w - 2.0 * PAD,
            widgets::line_height(&sub_font),
        ));
        sub.setAutoresizingMask(FLEX_W);
        let done = HoverButton::primary(mtm, rect(0.0, 0.0, 0.0, BUTTON_H));
        let done_w = done.set_label("Done");
        let reset = HoverButton::secondary(mtm, rect(0.0, 0.0, 0.0, BUTTON_H));
        let reset_w = reset.set_label("Reset");
        let button_y = ((12.0 + title_h + 2.0 + widgets::line_height(&sub_font) + 12.0 - BUTTON_H)
            / 2.0)
            .round();
        let done_x = w - PAD - done_w;
        done.setFrame(rect(done_x, button_y, done_w, BUTTON_H));
        reset.setFrame(rect(
            done_x - BUTTON_GAP - reset_w,
            button_y,
            reset_w,
            BUTTON_H,
        ));
        for (b, action) in [
            (&done, sel!(doneCustomizing:)),
            (&reset, sel!(resetHomeLayout:)),
        ] {
            b.setAutoresizingMask(PIN_RIGHT);
            b.set_action(target, action);
        }
        // Title and buttons leave room for each other.
        let text_w = (done_x - BUTTON_GAP - reset_w - 16.0 - PAD).max(0.0);
        for l in [&title, &sub] {
            let f = l.frame();
            l.setFrame(rect(f.origin.x, f.origin.y, text_w, f.size.height));
        }
        view.addSubview(&title);
        view.addSubview(&sub);
        view.addSubview(&reset);
        view.addSubview(&done);

        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            rect(0.0, HEAD_H, w, (h - HEAD_H).max(0.0)),
        );
        scroll.setAutoresizingMask(FLEX_W | FLEX_H);
        scroll.setHasVerticalScroller(true);
        scroll.setDrawsBackground(false);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.contentView().setDrawsBackground(false);
        scroll.setFocusRingType(NSFocusRingType::None);
        scroll.setDocumentView(Some(&list));
        view.addSubview(&scroll);
        // Tab goes from the rows to Reset and Done, and back.
        // SAFETY: the key views are weak; the editor holds all three as long as it lives.
        unsafe {
            list.setNextKeyView(Some(&reset));
            reset.setNextKeyView(Some(&done));
            done.setNextKeyView(Some(&list));
        }

        let inner = Rc::new(Inner {
            mtm,
            reset,
            scroll,
            list,
            rows: RefCell::new(Vec::new()),
            selected: RefCell::new(None),
            dragging: Cell::new(false),
            pending: RefCell::new(None),
            on_intent: Box::new(on_intent),
        });
        *inner.list.ivars().editor.borrow_mut() = Rc::downgrade(&inner);
        HomeEditor {
            view: Retained::into_super(view),
            inner,
        }
    }

    /// Lists `rows`, in their order. A row of a shelf listed before keeps its views and slides
    /// to its new place. `can_reset` enables Reset.
    pub fn set(&self, rows: &[EditorRow], can_reset: bool) {
        self.inner.set(rows, can_reset);
    }

    /// Fits the rows to the editor's width, after the window resized.
    pub fn relayout(&self) {
        self.inner.layout(None, false);
    }

    /// The view that takes the keyboard.
    pub fn responder(&self) -> &NSView {
        &self.inner.list
    }

    /// Handles a key pressed while the editor has the keyboard; says whether it did.
    pub fn key(&self, code: u16, flags: NSEventModifierFlags) -> bool {
        self.inner.key(code, flags)
    }

    /// Each row's view, in order: what a test presses and drags.
    #[doc(hidden)]
    pub fn row_views(&self) -> Vec<Retained<NSView>> {
        self.inner
            .rows
            .borrow()
            .iter()
            .map(|p| Retained::into_super(p.view.clone()))
            .collect()
    }

    /// The shelves of the rows, in order.
    #[doc(hidden)]
    pub fn order(&self) -> Vec<ShelfKey> {
        self.inner
            .rows
            .borrow()
            .iter()
            .map(|p| p.row.key.clone())
            .collect()
    }

    /// The row the keyboard is on.
    #[doc(hidden)]
    pub fn selected(&self) -> Option<ShelfKey> {
        self.inner.selected.borrow().clone()
    }

    /// Leaves `inset` below the last row, so it can scroll clear of an overlay.
    pub fn set_bottom_inset(&self, inset: CGFloat) {
        let s = &self.inner.scroll;
        s.setAutomaticallyAdjustsContentInsets(false);
        s.setContentInsets(NSEdgeInsets {
            top: 0.0,
            left: 0.0,
            bottom: inset,
            right: 0.0,
        });
    }

    /// A row's cover has not arrived.
    pub fn covers_loading(&self) -> bool {
        self.inner.rows.borrow().iter().any(|p| {
            p.fan.subviews().iter().any(|holder| {
                holder
                    .subviews()
                    .iter()
                    .any(|v| v.downcast_ref::<Cover>().is_some_and(Cover::is_loading))
            })
        })
    }
}

impl Inner {
    fn width(&self) -> CGFloat {
        self.scroll.contentSize().width
    }

    fn set(self: &Rc<Self>, rows: &[EditorRow], can_reset: bool) {
        if self.dragging.get() {
            *self.pending.borrow_mut() = Some((rows.to_vec(), can_reset));
            return;
        }
        self.reset.set_enabled(can_reset);
        let width = self.width();
        let mut old = std::mem::take(&mut *self.rows.borrow_mut());
        let mut parts = Vec::with_capacity(rows.len());
        for (i, row) in rows.iter().enumerate() {
            let p = match old.iter().position(|p| p.row.key == row.key) {
                Some(j) => {
                    let mut p = old.swap_remove(j);
                    self.update(&mut p, row);
                    p
                }
                None => self.new_row(row, slot_frame(i, width)),
            };
            p.eye.setTag(i as isize);
            parts.push(p);
        }
        for p in old {
            p.view.removeFromSuperview();
        }
        let total = parts.len();
        for (i, p) in parts.iter().enumerate() {
            p.view
                .setAccessibilityLabel(Some(&objc2_foundation::NSString::from_str(&spoken(
                    &p.row, i, total,
                ))));
        }
        *self.rows.borrow_mut() = parts;
        let kept = self
            .selected
            .borrow()
            .clone()
            .filter(|k| rows.iter().any(|r| r.key == *k));
        self.select(kept);
        self.layout(None, true);
    }

    /// Puts every row in its slot, or, with `drag` as the held row and the slot it is over,
    /// every other row where it makes way; sliding there when `animated` and on screen.
    fn layout(&self, drag: Option<(usize, usize)>, animated: bool) {
        let width = self.width();
        let rows = self.rows.borrow();
        let n = rows.len();
        let height = if n == 0 {
            0.0
        } else {
            2.0 * LIST_TOP + n as CGFloat * PITCH - ROW_GAP
        };
        let size = NSSize::new(width, height);
        if self.list.frame().size != size {
            self.list.setFrameSize(size);
        }
        let moves: Vec<(Retained<EditorRowView>, NSRect)> = rows
            .iter()
            .enumerate()
            .filter(|(i, _)| drag.is_none_or(|(from, _)| *i != from))
            .map(|(i, p)| {
                let slot = drag.map_or(i, |(from, to)| slot_while_dragging(i, from, to));
                (p.view.clone(), slot_frame(slot, width))
            })
            .filter(|(v, f)| v.frame() != *f)
            .collect();
        drop(rows);
        let settle = drag.is_none();
        if moves.is_empty() {
            if settle {
                self.restack();
            }
            return;
        }
        let editor = self.list.ivars().editor.borrow().clone();
        let duration = if animated && !widgets::reduce_motion() {
            widgets::motion(SLIDE)
        } else {
            Duration::ZERO
        };
        widgets::animate(
            &self.list,
            duration,
            widgets::EASE_OUT,
            || {
                for (v, f) in &moves {
                    v.animator().setFrame(*f);
                }
            },
            // Once settled, so a dropped row slides in over its neighbours.
            move || {
                if let Some(editor) = settle.then(|| editor.upgrade()).flatten() {
                    editor.restack();
                }
            },
        );
    }

    /// Puts the rows' views in the rows' order, the order VoiceOver reads them in; a lifted
    /// row keeps its place on top.
    fn restack(&self) {
        if self.dragging.get() {
            return;
        }
        let order: Vec<Retained<NSView>> = self
            .rows
            .borrow()
            .iter()
            .map(|p| Retained::into_super(p.view.clone()))
            .collect();
        widgets::restack(&self.list, &order);
    }

    fn new_row(self: &Rc<Self>, row: &EditorRow, frame: NSRect) -> RowParts {
        let mtm = self.mtm;
        let view = EditorRowView::new(mtm, frame, Rc::downgrade(self));
        view.setWantsLayer(true);
        if let Some(layer) = view.layer() {
            layer.setCornerRadius(ROW_RADIUS);
        }
        widgets::fill(&view, Some(&theme::bg_2()));
        let w = frame.size.width;
        // SAFETY: `initWithFrame:` is NSView's designated initializer.
        let content: Retained<FlippedView> =
            unsafe { msg_send![FlippedView::alloc(mtm), initWithFrame: rect(0.0, 0.0, w, ROW_H)] };
        content.setAutoresizingMask(FLEX_W);
        content.setWantsLayer(true);
        let grip = widgets::icon_view(
            mtm,
            Icon::GripVertical,
            GRIP,
            &theme::muted(),
            rect(GRIP_X, ((ROW_H - GRIP) / 2.0).round(), GRIP, GRIP),
        );
        content.addSubview(&grip);
        let fan_w = COVER + (FAN_COVERS - 1) as CGFloat * FAN;
        // SAFETY: as above.
        let fan: Retained<FlippedView> = unsafe {
            msg_send![FlippedView::alloc(mtm), initWithFrame: rect(FAN_X, ((ROW_H - COVER) / 2.0).round(), fan_w, COVER)]
        };
        content.addSubview(&fan);
        let title_font = theme::font(14.0, Weight::Medium);
        let sub_font = theme::font(12.0, Weight::Regular);
        let (th, sh) = (
            widgets::line_height(&title_font),
            widgets::line_height(&sub_font),
        );
        let text_w = (w - TEXT_X - EYE - EYE_RIGHT - 12.0).max(0.0);
        let y = ((ROW_H - th - sh) / 2.0).round();
        let title = widgets::label(mtm, &row.title, &title_font, &theme::ink());
        title.setFrame(rect(TEXT_X, y, text_w, th));
        title.setAutoresizingMask(FLEX_W);
        content.addSubview(&title);
        let sub = widgets::label(mtm, &subtitle(row), &sub_font, &theme::muted());
        sub.setFrame(rect(TEXT_X, y + th, text_w, sh));
        sub.setAutoresizingMask(FLEX_W);
        content.addSubview(&sub);
        view.addSubview(&content);
        let eye = HoverButton::new(
            mtm,
            rect(w - EYE_RIGHT - EYE, ((ROW_H - EYE) / 2.0).round(), EYE, EYE),
            Icon::Eye,
            16.0,
            &theme::muted(),
            None,
            &theme::bg_3(),
            theme::RADIUS,
        );
        eye.setAutoresizingMask(PIN_RIGHT);
        eye.set_action(self.list.as_ref(), sel!(toggleShelfHidden:));
        view.addSubview(&eye);
        view.setAccessibilityElement(true);
        // SAFETY: the role static is an immutable framework constant.
        view.setAccessibilityRole(Some(unsafe { NSAccessibilityGroupRole }));
        for v in [&*grip as &NSView, &fan, &title, &sub] {
            widgets::hide_from_accessibility(v);
        }
        self.list.addSubview(&view);
        let parts = RowParts {
            row: row.clone(),
            view,
            content,
            fan,
            title,
            sub,
            eye,
        };
        fill_fan(mtm, &parts.fan, &row.art, row.key == ShelfKey::Pinned);
        show_hidden(&parts, row.hidden);
        parts
    }

    /// Shows `row` in a row that showed the same shelf.
    fn update(&self, p: &mut RowParts, row: &EditorRow) {
        widgets::set_text(&p.title, &row.title);
        widgets::set_text(&p.sub, &subtitle(row));
        if p.row.art != row.art {
            for v in p.fan.subviews().iter() {
                v.removeFromSuperview();
            }
            fill_fan(self.mtm, &p.fan, &row.art, row.key == ShelfKey::Pinned);
        }
        let turned = p.row.hidden != row.hidden || p.row.title != row.title;
        p.row = row.clone();
        if turned {
            show_hidden(p, row.hidden);
        }
    }

    fn index_of(&self, view: &EditorRowView) -> Option<usize> {
        self.rows
            .borrow()
            .iter()
            .position(|p| std::ptr::eq(&*p.view, view))
    }

    fn select(&self, key: Option<ShelfKey>) {
        for p in self.rows.borrow().iter() {
            cover_grid::show_selected(&p.view, key.as_ref() == Some(&p.row.key));
        }
        *self.selected.borrow_mut() = key;
    }

    fn selected_index(&self) -> Option<usize> {
        let key = self.selected.borrow().clone()?;
        self.rows.borrow().iter().position(|p| p.row.key == key)
    }

    fn toggle_hidden(&self, i: usize) {
        let Some((key, hidden)) = self
            .rows
            .borrow()
            .get(i)
            .map(|p| (p.row.key.clone(), p.row.hidden))
        else {
            return;
        };
        (self.on_intent)(Intent::SetShelfHidden {
            key,
            hidden: !hidden,
        });
    }

    /// Up and Down move the keyboard between rows; with Option they move the row, and with
    /// Shift too, to the top or bottom. Space hides or shows it; Return and Esc are Done.
    fn key(&self, code: u16, flags: NSEventModifierFlags) -> bool {
        let option = flags.contains(NSEventModifierFlags::Option);
        let shift = flags.contains(NSEventModifierFlags::Shift);
        let other = flags.intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control);
        if other {
            return false;
        }
        let n = self.rows.borrow().len();
        match code {
            KEY_UP | KEY_DOWN if option => {
                let Some(i) = self.selected_index() else {
                    return true;
                };
                let delta = match (code == KEY_UP, shift) {
                    (true, true) => isize::MIN,
                    (true, false) => -1,
                    (false, true) => isize::MAX,
                    (false, false) => 1,
                };
                let to = (i as isize).saturating_add(delta).clamp(0, n as isize - 1) as usize;
                if to == i {
                    return true;
                }
                let Some((key, title)) = self
                    .rows
                    .borrow()
                    .get(i)
                    .map(|p| (p.row.key.clone(), p.row.title.clone()))
                else {
                    return true;
                };
                (self.on_intent)(Intent::MoveShelfBy { key, delta });
                self.announce_move(&title, to, n);
            }
            KEY_UP | KEY_DOWN => {
                if n == 0 {
                    return true;
                }
                let to = match self.selected_index() {
                    None => 0,
                    Some(i) if code == KEY_UP => i.saturating_sub(1),
                    Some(i) => (i + 1).min(n - 1),
                };
                let key = self.rows.borrow().get(to).map(|p| p.row.key.clone());
                self.select(key);
                self.reveal(to);
            }
            KEY_SPACE => {
                if let Some(i) = self.selected_index() {
                    self.toggle_hidden(i);
                }
            }
            KEY_RETURN | KEY_ENTER | KEY_ESCAPE => {
                (self.on_intent)(Intent::CustomizeHome(false));
            }
            KEY_TAB => {
                if let Some(w) = self.list.window() {
                    if shift {
                        w.selectPreviousKeyView(None);
                    } else {
                        w.selectNextKeyView(None);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn reveal(&self, i: usize) {
        let f = slot_frame(i, self.width());
        self.list.scrollRectToVisible(rect(
            0.0,
            f.origin.y - LIST_TOP,
            f.size.width,
            ROW_H + 2.0 * LIST_TOP,
        ));
    }

    fn announce_move(&self, title: &str, to: usize, n: usize) {
        widgets::announce(
            self.mtm,
            &format!("Moved {title} to position {} of {n}", to + 1),
        );
    }

    /// Follows a press on `row` until it is let go. Moved up or down past `DRAG_SLOP`, it lifts
    /// the row, which follows the pointer while the others make way; let go, the row settles in
    /// the slot it is over and the move is sent. Esc puts it back. A press that does not move
    /// selects the row.
    fn track(self: &Rc<Self>, row: &EditorRowView, down: &NSEvent) {
        let (Some(window), Some(from)) = (row.window(), self.index_of(row)) else {
            return;
        };
        let (n, key, title) = {
            let rows = self.rows.borrow();
            let p = &rows[from];
            (rows.len(), p.row.key.clone(), p.row.title.clone())
        };
        let start = self
            .list
            .convertPoint_fromView(down.locationInWindow(), None);
        let home = row.frame().origin;
        let mut pointer = down.locationInWindow();
        let mut dragging = false;
        let mut cancelled = false;
        let mut to = from;
        // A loop of its own, as a button tracks its press. Nothing is borrowed across it: a
        // render may come in while it waits, even before the row lifts.
        self.dragging.set(true);
        loop {
            let mask = NSEventMask::LeftMouseDragged
                | NSEventMask::LeftMouseUp
                | NSEventMask::KeyDown
                | NSEventMask::Periodic;
            let Some(event) = window.nextEventMatchingMask(mask) else {
                continue;
            };
            let ty = event.r#type();
            if ty == NSEventType::LeftMouseUp {
                break;
            }
            if ty == NSEventType::KeyDown {
                if event.keyCode() == KEY_ESCAPE && dragging {
                    cancelled = true;
                    break;
                }
                continue;
            }
            if ty == NSEventType::LeftMouseDragged {
                pointer = event.locationInWindow();
            } else if ty == NSEventType::Periodic {
                if !dragging {
                    continue;
                }
                self.auto_scroll(pointer);
            }
            let at = self.list.convertPoint_fromView(pointer, None);
            let dy = at.y - start.y;
            if !dragging {
                if dy.abs() <= DRAG_SLOP {
                    continue;
                }
                dragging = true;
                self.lift(row, true);
                NSCursor::closedHandCursor().push();
                NSEvent::startPeriodicEventsAfterDelay_withPeriod(TICK, TICK);
            }
            let top = lifted_top(home.y, dy, n);
            row.setFrameOrigin(NSPoint::new(home.x, top));
            let over = target_slot(top, n);
            if over != to {
                to = over;
                self.layout(Some((from, to)), true);
            }
        }
        self.dragging.set(false);
        let pending = self.pending.take();
        if !dragging {
            if let Some((rows, can_reset)) = pending {
                self.set(&rows, can_reset);
            }
            if self.index_of(row).is_some() {
                self.select(Some(key));
                window.makeFirstResponder(Some(&self.list));
            }
            return;
        }
        NSEvent::stopPeriodicEvents();
        NSCursor::pop_class();
        let order_changed = pending.as_ref().is_some_and(|(rows, _)| {
            !rows
                .iter()
                .map(|r| &r.key)
                .eq(self.rows.borrow().iter().map(|p| &p.row.key))
        });
        if cancelled || order_changed {
            to = from;
        }
        {
            let mut rows = self.rows.borrow_mut();
            let p = rows.remove(from);
            rows.insert(to, p);
            for (i, p) in rows.iter().enumerate() {
                p.eye.setTag(i as isize);
            }
        }
        self.layout(None, true);
        self.lift(row, false);
        if to != from {
            // Its answer lists the rows anew, which supersedes any that came during the drag.
            (self.on_intent)(Intent::MoveShelf { key, to });
            self.announce_move(&title, to, n);
        } else if let Some((rows, can_reset)) = pending {
            self.set(&rows, can_reset);
        }
    }

    /// Scrolls the list when the pointer, at `pointer` in the window, is near the top or bottom
    /// of the visible area.
    fn auto_scroll(&self, pointer: NSPoint) {
        let at = self.list.convertPoint_fromView(pointer, None);
        let clip = self.scroll.contentView();
        let vis = clip.bounds();
        let speed = scroll_speed(at.y - vis.origin.y, vis.size.height);
        if speed == 0.0 {
            return;
        }
        let room = (self.list.frame().size.height - vis.size.height).max(0.0);
        let y = (vis.origin.y + speed).clamp(0.0, room);
        if y != vis.origin.y {
            clip.scrollToPoint(NSPoint::new(vis.origin.x, y));
            self.scroll.reflectScrolledClipView(&clip);
        }
    }

    /// Raises `row` over the others with a shadow, or lets it down.
    fn lift(&self, row: &EditorRowView, up: bool) {
        if up {
            self.list
                .addSubview_positioned_relativeTo(row, NSWindowOrderingMode::Above, None);
        }
        let Some(layer) = row.layer() else { return };
        if up {
            layer.setShadowColor(Some(&NSColor::shadowColor().CGColor()));
            layer.setShadowOpacity(0.3);
            layer.setShadowRadius(10.0);
            layer.setShadowOffset(CGSize::new(0.0, -3.0));
        } else {
            layer.setShadowOpacity(0.0);
        }
    }
}

/// Fills a row's fan with up to `FAN_COVERS` of `art`, the first in front; with none, one
/// placeholder, a pin's for the Pinned shelf.
fn fill_fan(mtm: MainThreadMarker, fan: &FlippedView, art: &[String], pinned: bool) {
    let urls: Vec<Option<&str>> = if art.is_empty() {
        vec![None]
    } else {
        art.iter()
            .take(FAN_COVERS)
            .map(|u| Some(u.as_str()))
            .collect()
    };
    for (i, url) in urls.iter().enumerate().rev() {
        let frame = rect(i as CGFloat * FAN, 0.0, COVER, COVER);
        let holder = widgets::view(mtm, frame, widgets::Mask::empty());
        if let Some(layer) = holder.layer() {
            layer.setShadowColor(Some(&NSColor::shadowColor().CGColor()));
            layer.setShadowOpacity(0.25);
            layer.setShadowRadius(2.0);
            layer.setShadowOffset(CGSize::new(0.0, -1.0));
        }
        let at = rect(0.0, 0.0, COVER, COVER);
        let cover = if pinned && url.is_none() {
            let placeholder = Placeholder {
                fill: theme::bg_3(),
                glyph: Icon::Pin.image(18.0),
                tint: theme::muted(),
            };
            Cover::new(mtm, at, COVER_RADIUS, &placeholder)
        } else {
            widgets::cover(mtm, at, COVER_RADIUS, 18.0)
        };
        cover.set_url(*url);
        holder.addSubview(&cover);
        fan.addSubview(&holder);
    }
}

/// Dims a hidden row's content and turns its eye: the eye itself stays clear.
fn show_hidden(p: &RowParts, hidden: bool) {
    p.content
        .setAlphaValue(if hidden { HIDDEN_ALPHA } else { 1.0 });
    p.eye
        .set_icon(if hidden { Icon::EyeOff } else { Icon::Eye }, 16.0);
    let label = format!("{} {}", eye_tip(hidden), p.row.title);
    widgets::describe(&p.eye, eye_tip(hidden), Some(&label));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn top(slot: usize) -> CGFloat {
        LIST_TOP + slot as CGFloat * PITCH
    }

    #[test]
    fn a_lifted_row_lands_in_the_slot_its_middle_is_over() {
        for slot in 0..4 {
            assert_eq!(target_slot(top(slot), 4), slot);
        }
        // Past halfway into the next slot, and a little short of it.
        assert_eq!(target_slot(top(1) + PITCH / 2.0 + 1.0, 4), 2);
        assert_eq!(target_slot(top(1) + PITCH / 2.0 - 1.0, 4), 1);
        // Beyond either end, the end.
        assert_eq!(target_slot(-500.0, 4), 0);
        assert_eq!(target_slot(top(9), 4), 3);
        assert_eq!(target_slot(top(1), 0), 0);
    }

    #[test]
    fn a_lifted_row_stays_within_the_list() {
        assert_eq!(lifted_top(top(1), 30.0, 4), top(1) + 30.0);
        assert_eq!(lifted_top(top(1), -500.0, 4), top(0));
        assert_eq!(lifted_top(top(1), 500.0, 4), top(3));
        assert_eq!(lifted_top(top(0), 40.0, 1), top(0));
    }

    #[test]
    fn a_drag_near_an_edge_scrolls_faster_the_nearer_it_is() {
        let h = 400.0;
        assert_eq!(scroll_speed(200.0, h), 0.0);
        assert_eq!(scroll_speed(EDGE, h), 0.0);
        assert_eq!(scroll_speed(h - EDGE, h), 0.0);
        let near_top = scroll_speed(EDGE / 2.0, h);
        assert!(near_top < 0.0 && near_top > scroll_speed(0.0, h));
        assert_eq!(scroll_speed(0.0, h), -MAX_SCROLL);
        assert!(scroll_speed(h - EDGE / 2.0, h) > 0.0);
        assert_eq!(scroll_speed(h, h), MAX_SCROLL);
        // Past the edges, no faster.
        assert_eq!(scroll_speed(-300.0, h), -MAX_SCROLL);
        assert_eq!(scroll_speed(h + 300.0, h), MAX_SCROLL);
    }

    #[test]
    fn the_rows_between_make_way_for_a_held_row() {
        let slots = |from, to| -> Vec<usize> {
            (0..5)
                .filter(|&i| i != from)
                .map(|i| slot_while_dragging(i, from, to))
                .collect()
        };
        // Row 1 held over slot 3: rows 2 and 3 move up.
        assert_eq!(slots(1, 3), [0, 1, 2, 4]);
        // Row 3 held over slot 0: rows 0 to 2 move down.
        assert_eq!(slots(3, 0), [1, 2, 3, 4]);
        assert_eq!(slots(2, 2), [0, 1, 3, 4]);
    }

    #[test]
    fn a_row_says_its_count_whether_hidden_and_its_place() {
        let row = EditorRow {
            key: ShelfKey::Pinned,
            title: "Pinned".into(),
            count: 1,
            art: Vec::new(),
            hidden: true,
        };
        assert_eq!(subtitle(&row), "Hidden \u{B7} 1 item");
        assert_eq!(spoken(&row, 2, 5), "Pinned, 1 item, hidden, 3 of 5");
        let shown = EditorRow {
            hidden: false,
            count: 12,
            ..row
        };
        assert_eq!(subtitle(&shown), "12 items");
        assert_eq!(spoken(&shown, 0, 1), "Pinned, 12 items, 1 of 1");
    }
}
