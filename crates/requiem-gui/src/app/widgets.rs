//! Small views. Backgrounds, borders and radii are layer properties rather than `drawRect:`
//! so they cost no backing store; only the seek bar draws.

use std::cell::{Cell, OnceCell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::{Duration, Instant};

use block2::{RcBlock, StackBlock};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadOnly, Message, define_class, extern_class,
    msg_send,
};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityAnnouncementKey,
    NSAccessibilityAnnouncementRequestedNotification, NSAccessibilityButtonRole,
    NSAccessibilityLinkRole, NSAccessibilityPostNotificationWithUserInfo,
    NSAccessibilityPriorityKey, NSAccessibilityPriorityLevel, NSAccessibilitySliderRole,
    NSAnimatablePropertyContainer, NSAnimationContext, NSApplication,
    NSAttributedStringNSStringDrawing, NSAutoresizingMaskOptions, NSBezierPath, NSButton, NSCell,
    NSCellImagePosition, NSColor, NSControl, NSCursor, NSEvent, NSEventMask,
    NSEventTrackingRunLoopMode, NSEventType, NSFocusRingType, NSFont, NSImage, NSImageScaling,
    NSImageView, NSLineBreakMode, NSResponder, NSTextAlignment, NSTextField, NSTrackingArea,
    NSTrackingAreaOptions, NSUnderlineStyle, NSUnderlineStyleAttributeName, NSView, NSWindow,
    NSWindowOcclusionState, NSWorkspace,
};
use objc2_core_foundation::CGFloat;
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSDate, NSDictionary, NSMutableCopying,
    NSNotification, NSNumber, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, ns_string,
};
use objc2_quartz_core::{
    CAMediaTiming, CAMediaTimingFunction, CATransaction, CATransition, kCATransitionFade,
};
use requiem_macos::artwork::{Cover, Placeholder};

use super::appearance;
use super::buffering::Shimmer;
use super::theme::{self, Icon, Weight};
use super::ui::{self, AppView};
use crate::vm::{Intent, SEEK_STEP_SECS, VOLUME_STEP};

/// The opacity of a disabled control.
pub const DIMMED: CGFloat = 0.4;
/// The keyboard focus ring's width.
const RING_W: CGFloat = 2.0;
/// The side of an icon before a text button's title.
pub const LABEL_ICON: CGFloat = 14.0;
/// Between a text button's icon and its title.
const LABEL_GAP: CGFloat = 6.0;
/// About what NSButtonCell leaves between an image and a title, as measured.
const CELL_GAP: CGFloat = 2.0;

/// Cubic Bézier control points of a timing curve.
pub type Curve = [f32; 4];
pub const EASE_OUT: Curve = [0.23, 1.0, 0.32, 1.0];
/// Clearing the way: old text fading out before the new text fades in.
pub const QUICK: Duration = Duration::from_millis(80);
/// Small swaps: a toast's text, an icon.
pub const MICRO: Duration = Duration::from_millis(120);
/// Things entering, leaving or moving.
pub const STANDARD: Duration = Duration::from_millis(200);

/// The user's Reduce Motion setting; read per animation, as it can change at any time.
pub fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

/// How long after a key asked for something its changes still apply at once, so results
/// that arrive later, such as the next title after Cmd+Right, count too.
const KEY_QUIET: Duration = Duration::from_secs(1);

thread_local! {
    static LAST_KEY: Cell<Option<Instant>> = const { Cell::new(None) };
    static STILL: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f` with every change it makes applied at once: catching up on what happened while
/// the window could not be seen shows where things are, not how they got there.
pub fn still(f: impl FnOnce()) {
    let was = STILL.with(|s| s.replace(true));
    f();
    STILL.with(|s| s.set(was));
}

/// Marks the change about to be made as asked for from the keyboard.
pub fn note_key_intent() {
    LAST_KEY.with(|k| k.set(Some(Instant::now())));
}

/// Marks it so if the event being handled is a key press: a key the window's monitor
/// handles, a menu key equivalent, or a field's Return.
pub fn note_key_event(mtm: MainThreadMarker) {
    let event = NSApplication::sharedApplication(mtm).currentEvent();
    if event.is_some_and(|e| e.r#type() == NSEventType::KeyDown) {
        note_key_intent();
    }
}

/// `duration`, or none for a change the keyboard asked for: who drives by keys wants the
/// result, not the motion.
pub fn motion(duration: Duration) -> Duration {
    if key_quiet() {
        Duration::ZERO
    } else {
        duration
    }
}

/// A key the app noted was pressed a moment ago.
pub fn key_quiet() -> bool {
    keyboard_quiet(LAST_KEY.with(Cell::get), Instant::now())
}

fn keyboard_quiet(last_key: Option<Instant>, now: Instant) -> bool {
    last_key.is_some_and(|k| now.saturating_duration_since(k) < KEY_QUIET)
}

/// Has VoiceOver read `text` out now, ahead of other speech.
pub fn announce(mtm: MainThreadMarker, text: &str) {
    post_announcement(mtm, text, NSAccessibilityPriorityLevel::High);
}

/// Has VoiceOver read `text` out once current speech ends, instead of interrupting it.
pub fn announce_after_speech(mtm: MainThreadMarker, text: &str) {
    post_announcement(mtm, text, NSAccessibilityPriorityLevel::Medium);
}

fn post_announcement(mtm: MainThreadMarker, text: &str, level: NSAccessibilityPriorityLevel) {
    let app = NSApplication::sharedApplication(mtm);
    let text = NSString::from_str(text);
    let priority = NSNumber::new_isize(level.0);
    // SAFETY: the key statics are immutable framework constants.
    let keys = unsafe { [NSAccessibilityAnnouncementKey, NSAccessibilityPriorityKey] };
    let info = NSDictionary::<NSString, AnyObject>::from_slices(&keys, &[&text, &priority]);
    // SAFETY: the element is the app; the info dictionary holds the announcement as a string
    // and the priority as a number, as the notification requires.
    unsafe {
        NSAccessibilityPostNotificationWithUserInfo(
            &app,
            NSAccessibilityAnnouncementRequestedNotification,
            Some(&info),
        );
    }
}

/// Whether changes to `view` would be seen animating. A snapshot's window is never shown.
pub fn on_screen(view: &NSView) -> bool {
    !STILL.with(Cell::get) && view.window().is_some_and(|w| window_on_screen(&w))
}

/// Not hidden, minimized, fully covered, or in a hidden app.
pub fn window_on_screen(w: &NSWindow) -> bool {
    w.isVisible()
        && !w.isMiniaturized()
        && !NSApplication::sharedApplication(w.mtm()).isHidden()
        && w.occlusionState().contains(NSWindowOcclusionState::Visible)
}

fn timing(curve: Curve) -> Retained<CAMediaTimingFunction> {
    let [x1, y1, x2, y2] = curve;
    CAMediaTimingFunction::functionWithControlPoints(x1, y1, x2, y2)
}

/// Animates the changes `changes` makes through views' `animator()` proxies over `duration`,
/// then runs `done`. With a zero duration, or off screen, both take effect at once, before
/// this returns.
pub fn animate(
    view: &NSView,
    duration: Duration,
    curve: Curve,
    changes: impl Fn(),
    done: impl Fn() + 'static,
) {
    if duration.is_zero() || !on_screen(view) {
        NSAnimationContext::beginGrouping();
        NSAnimationContext::currentContext().setDuration(0.0);
        changes();
        NSAnimationContext::endGrouping();
        done();
        return;
    }
    // Animator proxies start from the presentation layer, which shows the last committed
    // state, not the start state a caller set just before (an entering toast's lowered,
    // transparent frame): uncommitted, the toast slides in from where it last was.
    CATransaction::flush();
    let timing = timing(curve);
    let group = StackBlock::new(|ctx: NonNull<NSAnimationContext>| {
        // SAFETY: AppKit passes the live context of the group it is running.
        let ctx = unsafe { ctx.as_ref() };
        ctx.setDuration(duration.as_secs_f64());
        ctx.setTimingFunction(Some(&timing));
        ctx.setAllowsImplicitAnimation(true);
        changes();
    });
    let done = RcBlock::new(done);
    NSAnimationContext::runAnimationGroup_completionHandler(&group, Some(&done));
}

/// Orders `parent`'s subviews as `order`, then the rest as they were. VoiceOver reads
/// subviews in this order, so views moved on screen must move here too. Views stay in their
/// window; nothing changes when the order already holds.
pub fn restack(parent: &NSView, order: &[Retained<NSView>]) {
    let now = parent.subviews();
    let mut want: Vec<Retained<NSView>> = order
        .iter()
        .filter(|v| now.containsObject(v))
        .cloned()
        .collect();
    want.extend(now.iter().filter(|v| !order.contains(v)));
    if now.iter().eq(want.iter().cloned()) {
        return;
    }
    parent.setSubviews(&NSArray::from_retained_slice(&want));
}

/// Cross-fades `view` from how it looks now to how the changes made next leave it.
pub fn crossfade(view: &NSView, duration: Duration) {
    // A zero duration would be Core Animation's default 0.25 s.
    if duration.is_zero() || !on_screen(view) {
        return;
    }
    let Some(layer) = view.layer() else { return };
    let fade = CATransition::animation();
    // SAFETY: the transition-type static is an immutable framework constant.
    fade.setType(unsafe { kCATransitionFade });
    fade.setDuration(duration.as_secs_f64());
    fade.setTimingFunction(Some(&timing(EASE_OUT)));
    layer.addAnimation_forKey(&fade, Some(ns_string!("crossfade")));
}

pub fn rect(x: CGFloat, y: CGFloat, w: CGFloat, h: CGFloat) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

pub type Mask = NSAutoresizingMaskOptions;
pub const FLEX_W: Mask = NSAutoresizingMaskOptions::ViewWidthSizable;
pub const FLEX_H: Mask = NSAutoresizingMaskOptions::ViewHeightSizable;
/// Keeps the distance to the superview's top edge.
pub const PIN_TOP: Mask = NSAutoresizingMaskOptions::ViewMinYMargin;
/// Keeps the distance to the superview's right edge.
pub const PIN_RIGHT: Mask = NSAutoresizingMaskOptions::ViewMinXMargin;
/// Keeps the distance to the superview's bottom edge.
pub const PIN_BOTTOM: Mask = NSAutoresizingMaskOptions::ViewMaxYMargin;
/// Keeps the distance to the superview's left edge.
pub const PIN_LEFT: Mask = NSAutoresizingMaskOptions::ViewMaxXMargin;

pub fn view(mtm: MainThreadMarker, frame: NSRect, mask: Mask) -> Retained<NSView> {
    let v = NSView::initWithFrame(NSView::alloc(mtm), frame);
    v.setAutoresizingMask(mask);
    v.setWantsLayer(true);
    v
}

/// A view filled with `color`.
pub fn panel(
    mtm: MainThreadMarker,
    frame: NSRect,
    mask: Mask,
    color: &NSColor,
) -> Retained<NSView> {
    let v = view(mtm, frame, mask);
    fill(&v, Some(color));
    v
}

/// Fills `v`'s layer with `color`, or clears it; the fill follows the app's appearance.
pub fn fill(v: &NSView, color: Option<&NSColor>) {
    appearance::set_background(v, color);
}

pub fn round(v: &NSView, radius: CGFloat) {
    v.setWantsLayer(true);
    if let Some(layer) = v.layer() {
        layer.setCornerRadius(radius);
        layer.setMasksToBounds(true);
    }
}

/// A border on `v`'s layer whose colour follows the app's appearance.
pub fn border(v: &NSView, color: &NSColor, width: CGFloat) {
    appearance::set_border(v, color, width);
}

pub fn label(
    mtm: MainThreadMarker,
    text: &str,
    font: &NSFont,
    color: &NSColor,
) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    l.setFont(Some(font));
    l.setTextColor(Some(color));
    l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    // One line without single-line mode, which lays the line out with the default 13 pt
    // font's metrics: larger type then draws above its frame's baseline.
    l.setMaximumNumberOfLines(1);
    l
}

/// A label of `size` pt type, `width` wide, placed with its text box vertically centred on
/// `mid_y`.
#[allow(clippy::too_many_arguments)]
pub fn placed_label(
    mtm: MainThreadMarker,
    text: &str,
    font: &NSFont,
    color: &NSColor,
    x: CGFloat,
    mid_y: CGFloat,
    width: CGFloat,
    mask: Mask,
) -> Retained<NSTextField> {
    let l = label(mtm, text, font, color);
    let h = line_height(font);
    l.setFrame(rect(x, (mid_y - h / 2.0).round(), width, h));
    l.setAutoresizingMask(mask);
    l
}

/// The header band of a top-level page, below the content's top inset. Library, Queue and
/// Settings centre their titles in it, so the titles line up.
pub const PAGE_HEAD_H: CGFloat = Field::H + 8.0;

pub fn page_title_font() -> Retained<NSFont> {
    theme::font(20.0, Weight::SemiBold)
}

/// A top-level page's title at `x`, centred in a header `PAGE_HEAD_H` tall.
pub fn page_title(mtm: MainThreadMarker, text: &str, x: CGFloat) -> Retained<NSTextField> {
    placed_label(
        mtm,
        text,
        &page_title_font(),
        &theme::ink(),
        x,
        PAGE_HEAD_H / 2.0,
        200.0,
        PIN_TOP | PIN_LEFT,
    )
}

/// Height an `NSTextField` label needs for one line of `font`.
pub fn line_height(font: &NSFont) -> CGFloat {
    (font.ascender() - font.descender() + font.leading()).ceil() + 2.0
}

pub fn set_text(l: &NSTextField, text: &str) {
    if l.stringValue().to_string() != text {
        l.setStringValue(&NSString::from_str(text));
    }
}

/// How far a `FadeLabel`'s new text rises into place.
const TEXT_RISE: CGFloat = 4.0;

/// A label that changes its text in two steps: the old text fades out, then the new text
/// fades in as it rises into place, so the two never show at once.
pub struct FadeLabel {
    pub view: Retained<NSTextField>,
    /// Bumped on every change, so the swap of a change a newer one replaced does nothing.
    generation: Rc<Cell<u64>>,
    /// The text, colour and frame origin the label ends at.
    target: RefCell<(String, Retained<NSColor>, NSPoint)>,
}

impl FadeLabel {
    pub fn new(view: Retained<NSTextField>) -> FadeLabel {
        let target = (
            view.stringValue().to_string(),
            view.textColor().unwrap_or_else(theme::ink),
            view.frame().origin,
        );
        FadeLabel {
            view,
            generation: Rc::new(Cell::new(0)),
            target: RefCell::new(target),
        }
    }

    /// Changes the text and its colour, and moves the frame to `origin`, unless the label
    /// is already headed there. A change made before the last one has finished replaces it:
    /// mid-fade-in, the text fades out from where it got to; mid-fade-out, the alpha is already
    /// headed to 0, so the group ends at once and the newest text fades in from there.
    pub fn set(&self, text: &str, color: &NSColor, origin: NSPoint) {
        {
            let t = self.target.borrow();
            if t.0 == text && t.1.isEqual(Some(color)) && t.2 == origin {
                return;
            }
        }
        *self.target.borrow_mut() = (text.to_owned(), color.retain(), origin);
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let (out, fade_in, rise) = swap_steps(key_quiet(), reduce_motion());
        let latest = Rc::clone(&self.generation);
        let label = self.view.retain();
        let (text, color) = (NSString::from_str(text), color.retain());
        animate(
            &self.view,
            out,
            EASE_OUT,
            || self.view.animator().setAlphaValue(0.0),
            move || {
                if latest.get() == generation {
                    rise_in(&label, &text, &color, origin, fade_in, rise);
                }
            },
        );
    }
}

/// Puts `text` in `l`, transparent and `rise` below `origin`, and fades it in rising there.
fn rise_in(
    l: &NSTextField,
    text: &NSString,
    color: &NSColor,
    origin: NSPoint,
    duration: Duration,
    rise: CGFloat,
) {
    // What an interrupted change left running would carry on from where it got to, not
    // from the start set here.
    if let Some(layer) = l.layer() {
        layer.removeAllAnimations();
    }
    l.setStringValue(text);
    l.setTextColor(Some(color));
    // SAFETY: a superview holds its subviews, so it is alive while `l` is in it.
    let flipped = unsafe { l.superview() }.is_some_and(|s| s.isFlipped());
    let below = if flipped { rise } else { -rise };
    l.setAlphaValue(0.0);
    l.setFrameOrigin(NSPoint::new(origin.x, origin.y + below));
    animate(
        l,
        duration,
        EASE_OUT,
        || {
            l.animator().setAlphaValue(1.0);
            l.animator().setFrameOrigin(origin);
        },
        || {},
    );
}

/// A text change's fade-out, fade-in and rise. None for a change the keyboard asked for;
/// with Reduce Motion, the fades without the rise.
fn swap_steps(quiet: bool, reduce: bool) -> (Duration, Duration, CGFloat) {
    if quiet {
        (Duration::ZERO, Duration::ZERO, 0.0)
    } else if reduce {
        (QUICK, MICRO, 0.0)
    } else {
        (QUICK, MICRO, TEXT_RISE)
    }
}

pub fn icon_view(
    mtm: MainThreadMarker,
    icon: Icon,
    size: CGFloat,
    tint: &NSColor,
    frame: NSRect,
) -> Retained<NSImageView> {
    let v = NSImageView::initWithFrame(NSImageView::alloc(mtm), frame);
    v.setImage(icon.image(size).as_deref());
    v.setImageScaling(NSImageScaling::ScaleNone);
    v.setContentTintColor(Some(tint));
    v
}

/// Artwork in `frame` with the theme's placeholder: a `glyph`-point music note on the surface
/// colour.
pub fn cover(
    mtm: MainThreadMarker,
    frame: NSRect,
    radius: CGFloat,
    glyph: CGFloat,
) -> Retained<Cover> {
    let placeholder = Placeholder {
        fill: theme::bg_3(),
        glyph: Icon::Music.image(glyph),
        tint: theme::muted_2(),
    };
    Cover::new(mtm, frame, radius, &placeholder)
}

/// The tooltip, and the accessibility label (`label`, or the tooltip when `None`).
pub fn describe(v: &NSView, tip: &str, label: Option<&str>) {
    v.setToolTip(Some(&NSString::from_str(tip)));
    accessibility_label(v, label.unwrap_or(tip));
}

/// A control's accessibility element is its cell, which does not take the control's label,
/// so the cell gets it too.
pub fn accessibility_label(v: &NSView, label: &str) {
    let label = NSString::from_str(label);
    v.setAccessibilityLabel(Some(&label));
    if let Some(cell) = v.downcast_ref::<NSControl>().and_then(|c| c.cell()) {
        cell.setAccessibilityLabel(Some(&label));
    }
}

/// Keeps `v` out of the accessibility tree, and its cell, which stands in for a control.
pub fn hide_from_accessibility(v: &NSView) {
    v.setAccessibilityElement(false);
    if let Some(cell) = v.downcast_ref::<NSControl>().and_then(|c| c.cell()) {
        cell.setAccessibilityElement(false);
    }
}

/// Makes `v` one accessibility button named `label`; its subviews stay out of the tree.
pub fn as_button(v: &NSView, label: &str) {
    v.setAccessibilityElement(true);
    // SAFETY: the role static is an immutable framework constant.
    v.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
    v.setAccessibilityLabel(Some(&NSString::from_str(label)));
    for sub in v.subviews().iter() {
        hide_from_accessibility(&sub);
    }
}

/// Attributes for drawn or attributed text.
pub fn attrs(
    font: &NSFont,
    color: &NSColor,
    kern: Option<CGFloat>,
) -> Retained<NSDictionary<NSString, AnyObject>> {
    use objc2_app_kit::{NSFontAttributeName, NSForegroundColorAttributeName, NSKernAttributeName};
    use objc2_foundation::NSNumber;
    let mut keys: Vec<&NSString> = Vec::with_capacity(3);
    let mut vals: Vec<Retained<AnyObject>> = Vec::with_capacity(3);
    // SAFETY: the attribute-name statics are immutable framework constants.
    unsafe {
        keys.push(NSFontAttributeName);
        vals.push(Retained::into_super(Retained::into_super(font.retain())));
        keys.push(NSForegroundColorAttributeName);
        vals.push(Retained::into_super(Retained::into_super(color.retain())));
        if let Some(k) = kern {
            keys.push(NSKernAttributeName);
            vals.push(Retained::into_super(Retained::into_super(
                Retained::into_super(NSNumber::new_f64(k)),
            )));
        }
    }
    NSDictionary::from_retained_objects(&keys, &vals)
}

pub fn attributed(text: &str, font: &NSFont, color: &NSColor) -> Retained<NSAttributedString> {
    // SAFETY: `attrs` holds a font and a colour under their matching keys.
    unsafe {
        NSAttributedString::new_with_attributes(
            &NSString::from_str(text),
            &attrs(font, color, None),
        )
    }
}

pub fn track_hover(v: &NSView, extra: NSTrackingAreaOptions) {
    let opts = NSTrackingAreaOptions::MouseEnteredAndExited
        | NSTrackingAreaOptions::ActiveInActiveApp
        | NSTrackingAreaOptions::InVisibleRect
        | extra;
    // SAFETY: the owner is the view itself, which outlives its own tracking area.
    let area = unsafe {
        NSTrackingArea::initWithRect_options_owner_userInfo(
            NSTrackingArea::alloc(),
            NSRect::ZERO,
            opts,
            Some(v),
            None,
        )
    };
    v.addTrackingArea(&area);
}

// The crate's objc2-app-kit features leave these two out; a cell subclass needs them.
extern_class!(
    // SAFETY: NSActionCell's superclass is NSCell, used on the main thread only.
    #[unsafe(super(NSCell, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NSActionCell"]
    struct ActionCell;
);

extern_class!(
    // SAFETY: NSButtonCell's superclass is NSActionCell, used on the main thread only.
    #[unsafe(super(ActionCell, NSCell, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NSButtonCell"]
    struct ButtonCell;
);

define_class!(
    /// A `HoverButton`'s cell, which is its accessibility element.
    // SAFETY: NSButtonCell has no subclassing requirements; no Drop impl.
    #[unsafe(super(ButtonCell, ActionCell, NSCell, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    struct HoverCell;

    impl HoverCell {
        /// NSButtonCell's own sends the action but answers NO, which VoiceOver reads as a
        /// failed press.
        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            // SAFETY: the control view is the button that owns the cell, alive while it is.
            let button = unsafe { self.controlView() };
            button
                .and_then(|v| v.downcast::<HoverButton>().ok())
                .is_some_and(|b| b.press())
        }
    }
);

pub struct ButtonIvars {
    normal: Option<Retained<NSColor>>,
    hover: Retained<NSColor>,
    /// A secondary button's resting 1 px border.
    line: Option<Retained<NSColor>>,
    /// Text-button titles.
    title_color: Retained<NSColor>,
    /// Keyboard focus, drawn as a 2 px border in `ring`.
    ring: Retained<NSColor>,
    hovered: Cell<bool>,
    focused: Cell<bool>,
}

define_class!(
    /// A borderless icon or text button with a hover background and its own focus ring.
    // SAFETY: NSButton has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ButtonIvars]
    pub struct HoverButton;

    impl HoverButton {
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().hovered.set(true);
            self.paint();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            self.paint();
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(cellClass))]
        fn cell_class() -> &'static AnyClass {
            HoverCell::class()
        }

        /// Also called when an ancestor is hidden. A hidden view gets no `mouseExited:`, so
        /// without this the hover background would come back with the view.
        #[unsafe(method(viewDidHide))]
        fn view_did_hide(&self) {
            // SAFETY: forwards to the superclass implementation.
            let _: () = unsafe { msg_send![super(self), viewDidHide] };
            self.clear_hover();
        }

        /// Buttons take focus only with keyboard navigation turned on in System Settings.
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            // SAFETY: forwards to the superclass implementation.
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                self.ivars().focused.set(true);
                self.paint();
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            // SAFETY: forwards to the superclass implementation.
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                self.ivars().focused.set(false);
                self.paint();
            }
            ok
        }
    }
);

impl HoverButton {
    /// `normal` is the resting background (none for ghost buttons).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        icon: Icon,
        icon_size: CGFloat,
        tint: &NSColor,
        normal: Option<&NSColor>,
        hover: &NSColor,
        radius: CGFloat,
    ) -> Retained<Self> {
        let this = Self::filled(mtm, frame, normal, hover, radius);
        this.setTitle(&NSString::new());
        this.setImagePosition(NSCellImagePosition::ImageOnly);
        this.set_icon(icon, icon_size);
        this.setContentTintColor(Some(tint));
        this
    }

    /// A primary text button: primary fill, white title. `set_label` sizes its width.
    pub fn primary(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ButtonIvars {
            title_color: theme::white(),
            ring: theme::ink(),
            ..Self::ivars_for(Some(&theme::primary()), &theme::accent_deep())
        });
        let this = Self::init(this, frame, theme::RADIUS);
        this.setImagePosition(NSCellImagePosition::NoImage);
        this
    }

    /// A secondary text button: transparent with a 1 px line. `set_label` sizes its width.
    pub fn secondary(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ButtonIvars {
            line: Some(theme::line_2()),
            ..Self::ivars_for(None, &theme::line_2())
        });
        let this = Self::init(this, frame, theme::RADIUS);
        this.setImagePosition(NSCellImagePosition::NoImage);
        this
    }

    /// A borderless text button, filled only on hover. `set_label` sizes its width.
    pub fn plain(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::filled(mtm, frame, None, &theme::bg_3(), theme::RADIUS);
        this.setImagePosition(NSCellImagePosition::NoImage);
        this
    }

    fn filled(
        mtm: MainThreadMarker,
        frame: NSRect,
        normal: Option<&NSColor>,
        hover: &NSColor,
        radius: CGFloat,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Self::ivars_for(normal, hover));
        Self::init(this, frame, radius)
    }

    fn ivars_for(normal: Option<&NSColor>, hover: &NSColor) -> ButtonIvars {
        // An accent ring would vanish into an accent fill.
        let on_accent = normal.is_some_and(|c| c.isEqual(Some(&theme::accent())));
        ButtonIvars {
            normal: normal.map(|c| c.retain()),
            hover: hover.retain(),
            line: None,
            title_color: if on_accent {
                theme::white()
            } else {
                theme::ink()
            },
            ring: if on_accent {
                theme::ink()
            } else {
                theme::accent()
            },
            hovered: Cell::new(false),
            focused: Cell::new(false),
        }
    }

    fn init(this: objc2::rc::PartialInit<Self>, frame: NSRect, radius: CGFloat) -> Retained<Self> {
        // SAFETY: `initWithFrame:` is NSButton's designated initializer.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setBordered(false);
        this.setFocusRingType(NSFocusRingType::None);
        round(&this, radius);
        this.paint();
        track_hover(&this, NSTrackingAreaOptions::empty());
        this
    }

    /// Sets a text button's title and returns the width it needs: the text plus 12 px a side.
    pub fn set_label(&self, title: &str) -> CGFloat {
        let s = attributed(
            title,
            &theme::font(14.0, Weight::Medium),
            &self.ivars().title_color,
        );
        self.setAttributedTitle(&s);
        s.size().width.ceil() + 24.0
    }

    /// As `set_label`, with `image`, if any, before the title. A template image takes the
    /// title's colour.
    pub fn set_label_image(&self, title: &str, image: Option<&NSImage>) -> CGFloat {
        let w = self.set_label(title);
        let Some(image) = image else {
            self.setImage(None);
            self.setImagePosition(NSCellImagePosition::NoImage);
            return w;
        };
        // The cell's own gap is tighter than ours; the image carries the rest.
        self.setImage(Some(&padded(image, LABEL_GAP - CELL_GAP)));
        self.setImagePosition(NSCellImagePosition::ImageLeading);
        self.setImageHugsTitle(true);
        self.setContentTintColor(Some(&self.ivars().title_color));
        w + image.size().width + LABEL_GAP
    }

    pub fn set_icon(&self, icon: Icon, size: CGFloat) {
        self.setImage(icon.image(size).as_deref());
    }

    /// Dims a disabled button, which takes no clicks and shows no hover.
    pub fn set_enabled(&self, enabled: bool) {
        if self.isEnabled() == enabled {
            return;
        }
        self.setEnabled(enabled);
        self.setAlphaValue(if enabled { 1.0 } else { DIMMED });
        self.paint();
    }

    /// Shows or hides the button; hiding also drops its hover state.
    pub fn set_shown(&self, shown: bool) {
        if !shown {
            self.clear_hover();
        }
        self.setHidden(!shown);
    }

    /// Sends the action, as a click would; says whether it went.
    fn press(&self) -> bool {
        if !self.isEnabled() || self.isHiddenOrHasHiddenAncestor() {
            return false;
        }
        // SAFETY: the action and target are the ones `set_action` gave the button.
        unsafe { self.sendAction_to(self.action(), self.target().as_deref()) }
    }

    fn clear_hover(&self) {
        if self.ivars().hovered.replace(false) {
            self.paint();
        }
    }

    pub fn set_action(&self, target: &AnyObject, action: Sel) {
        // SAFETY: the target implements `action` and outlives the button: it is either the
        // app delegate, which `app::run` holds until `app.run()`, which never returns, or a
        // table controller or Home's scroll watcher, which its `Table` or `Shelves` holds for
        // as long as the installed `Ui` lives: until exit.
        unsafe {
            self.setTarget(Some(target));
            self.setAction(Some(action));
        }
    }

    fn paint(&self) {
        let iv = self.ivars();
        let c = if iv.hovered.get() && self.isEnabled() {
            Some(&*iv.hover)
        } else {
            iv.normal.as_deref()
        };
        fill(self, c);
        if iv.focused.get() {
            border(self, &iv.ring, RING_W);
        } else if let Some(line) = &iv.line {
            border(self, line, 1.0);
        } else if let Some(layer) = self.layer() {
            layer.setBorderWidth(0.0);
        }
    }
}

/// `image` with `right` points of clear space after it; a template if `image` is one.
fn padded(image: &NSImage, right: CGFloat) -> Retained<NSImage> {
    let size = image.size();
    let src = image.retain();
    let draw = RcBlock::new(move |r: NSRect| -> Bool {
        src.drawInRect(rect(r.origin.x, r.origin.y, size.width, size.height));
        Bool::YES
    });
    let out = NSImage::imageWithSize_flipped_drawingHandler(
        NSSize::new(size.width + right, size.height),
        false,
        &draw,
    );
    out.setTemplate(image.isTemplate());
    out
}

pub struct LinkIvars {
    /// The label whose text the link lies over.
    label: Retained<NSTextField>,
    press: fn(),
    hovered: Cell<bool>,
}

define_class!(
    /// A link over a label's text: the pointing hand, the text underlined while the pointer
    /// is on it, and `press` on a click. An accessibility link of its own.
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = LinkIvars]
    pub struct TextLink;

    impl TextLink {
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.set_hovered(true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.set_hovered(false);
        }

        /// Takes the press, so the click lands here on release rather than on a view below.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {}

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let at = self.convertPoint_fromView(event.locationInWindow(), None);
            let b = self.bounds();
            if at.x >= 0.0 && at.x < b.size.width && at.y >= 0.0 && at.y < b.size.height {
                (self.ivars().press)();
            }
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            self.addCursorRect_cursor(self.bounds(), &NSCursor::pointingHandCursor());
        }

        /// A hidden view gets no `mouseExited:`, so its text would stay underlined.
        #[unsafe(method(viewDidHide))]
        fn view_did_hide(&self) {
            // SAFETY: forwards to the superclass implementation.
            let _: () = unsafe { msg_send![super(self), viewDidHide] };
            self.set_hovered(false);
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            (self.ivars().press)();
            true
        }

        /// A plain view reports itself disabled, which VoiceOver reads as dimmed.
        #[unsafe(method(isAccessibilityEnabled))]
        fn accessibility_enabled(&self) -> bool {
            true
        }
    }
);

impl TextLink {
    /// A link over `label`, which it is added after, so clicks find it first.
    pub fn new(mtm: MainThreadMarker, label: &NSTextField, press: fn()) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(LinkIvars {
            label: label.retain(),
            press,
            hovered: Cell::new(false),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: label.frame()] };
        this.setAutoresizingMask(label.autoresizingMask() & !FLEX_W);
        this.setAccessibilityElement(true);
        // SAFETY: the role static is an immutable framework constant.
        this.setAccessibilityRole(Some(unsafe { NSAccessibilityLinkRole }));
        this.setHidden(true);
        track_hover(&this, NSTrackingAreaOptions::empty());
        this
    }

    /// Links `text`, the label's text at its resting `frame`, to artist `name`'s page; hidden
    /// for `None`.
    pub fn set(&self, name: Option<&str>, text: &str, frame: NSRect) {
        let Some(name) = name else {
            self.setHidden(true);
            return;
        };
        let label = &self.ivars().label;
        let ink = label.textColor().unwrap_or_else(theme::ink);
        let w = label.font().map_or(frame.size.width, |f| {
            // The text field's cell insets its text 2 pt a side.
            (attributed(text, &f, &ink).size().width.ceil() + 4.0).min(frame.size.width)
        });
        self.setFrame(rect(frame.origin.x, frame.origin.y, w, frame.size.height));
        self.setAccessibilityLabel(Some(&NSString::from_str(&format!("Go to {name}"))));
        self.setHidden(false);
        if self.ivars().hovered.get() {
            underline(label, true);
        }
    }

    fn set_hovered(&self, hovered: bool) {
        if self.ivars().hovered.replace(hovered) != hovered {
            underline(&self.ivars().label, hovered);
        }
    }
}

/// Underlines `label`'s text, or takes the underline off, keeping its other attributes.
fn underline(label: &NSTextField, on: bool) {
    let text = label.attributedStringValue().mutableCopy();
    let all = objc2_foundation::NSRange::new(0, text.length());
    // SAFETY: the key is an immutable framework constant, paired with the NSNumber of an
    // `NSUnderlineStyle` it takes.
    unsafe {
        if on {
            let single = NSNumber::new_isize(NSUnderlineStyle::Single.0);
            text.addAttribute_value_range(NSUnderlineStyleAttributeName, &single, all);
        } else {
            text.removeAttribute_range(NSUnderlineStyleAttributeName, all);
        }
    }
    label.setAttributedStringValue(&text);
}

pub struct NavIvars {
    target: AppView,
    active: Cell<bool>,
    hovered: Cell<bool>,
    icon: OnceCell<Retained<NSImageView>>,
    label: OnceCell<Retained<NSTextField>>,
    count: OnceCell<Retained<NSTextField>>,
}

define_class!(
    /// A sidebar entry: icon, label and an optional count, accent-soft when active.
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = NavIvars]
    pub struct NavItem;

    impl NavItem {
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().hovered.set(true);
            self.paint();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            self.paint();
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            let target = self.ivars().target;
            ui::with(|ui| ui.show(target));
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            let target = self.ivars().target;
            ui::with(|ui| ui.show(target));
            true
        }

        /// A plain view reports itself disabled, which VoiceOver reads as dimmed.
        #[unsafe(method(isAccessibilityEnabled))]
        fn accessibility_enabled(&self) -> bool {
            true
        }

        /// Clicks on the icon or label land on the item itself.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            let f = self.frame();
            let inside = point.x >= f.origin.x
                && point.x < f.origin.x + f.size.width
                && point.y >= f.origin.y
                && point.y < f.origin.y + f.size.height;
            inside.then(|| Retained::into_super(self.retain()))
        }
    }
);

impl NavItem {
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        target: AppView,
        icon: Icon,
        text: &str,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(NavIvars {
            target,
            active: Cell::new(false),
            hovered: Cell::new(false),
            icon: OnceCell::new(),
            label: OnceCell::new(),
            count: OnceCell::new(),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setAutoresizingMask(PIN_TOP);
        round(&this, theme::RADIUS);
        let h = frame.size.height;
        let icon = icon_view(
            mtm,
            icon,
            20.0,
            &theme::chrome_muted(),
            rect(12.0, (h - 20.0) / 2.0, 20.0, 20.0),
        );
        let font = theme::font(14.0, Weight::Medium);
        let label = placed_label(
            mtm,
            text,
            &font,
            &theme::chrome_ink(),
            40.0,
            h / 2.0,
            frame.size.width - 52.0,
            FLEX_W,
        );
        let count_w = 48.0;
        let count = placed_label(
            mtm,
            "",
            &theme::tabular(12.0, Weight::Regular),
            &theme::muted(),
            frame.size.width - 12.0 - count_w,
            h / 2.0,
            count_w,
            PIN_RIGHT,
        );
        count.setAlignment(NSTextAlignment::Right);
        count.setHidden(true);
        this.addSubview(&icon);
        this.addSubview(&label);
        this.addSubview(&count);
        let _ = this.ivars().icon.set(icon);
        let _ = this.ivars().label.set(label);
        let _ = this.ivars().count.set(count);
        as_button(&this, text);
        this.setAccessibilitySelected(false);
        track_hover(&this, NSTrackingAreaOptions::empty());
        this.paint();
        this
    }

    /// The active item is the selected one, for VoiceOver too.
    pub fn set_active(&self, active: bool) {
        self.setAccessibilitySelected(active);
        if self.ivars().active.replace(active) != active {
            self.paint();
        }
    }

    /// `None` hides the count.
    pub fn set_count(&self, count: Option<&str>) {
        let iv = self.ivars();
        if let (Some(l), Some(name)) = (iv.count.get(), iv.label.get()) {
            set_text(l, count.unwrap_or_default());
            l.setHidden(count.is_none());
            let name = name.stringValue().to_string();
            let label = match count {
                Some(n) => format!("{name}, {n}"),
                None => name,
            };
            self.setAccessibilityLabel(Some(&NSString::from_str(&label)));
        }
    }

    fn paint(&self) {
        let iv = self.ivars();
        let active = iv.active.get();
        let bg = if active {
            Some(theme::accent_soft())
        } else if iv.hovered.get() {
            Some(theme::chrome_bg_hover())
        } else {
            None
        };
        fill(self, bg.as_deref());
        if let Some(l) = iv.label.get() {
            let (weight, color) = if active {
                (Weight::SemiBold, theme::ink())
            } else {
                (Weight::Medium, theme::chrome_ink())
            };
            l.setFont(Some(&theme::font(14.0, weight)));
            l.setTextColor(Some(&color));
        }
        if let Some(i) = iv.icon.get() {
            let tint = if active {
                theme::accent()
            } else {
                theme::chrome_muted()
            };
            i.setContentTintColor(Some(&tint));
        }
    }
}

#[derive(Default)]
pub struct FieldIvars {
    ring: OnceCell<Weak<NSView>>,
    boxv: OnceCell<Weak<NSView>>,
    focused: Cell<bool>,
}

define_class!(
    /// The editable part of a `Field`; it repaints the field's border and ring on focus
    /// changes.
    // SAFETY: NSTextField has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSTextField, NSControl, NSView, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = FieldIvars]
    pub struct FieldText;

    impl FieldText {
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            // SAFETY: forwards to the superclass implementation.
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                set_focused(self.ivars(), true);
            }
            ok
        }

        #[unsafe(method(textDidEndEditing:))]
        fn text_did_end_editing(&self, notification: &NSNotification) {
            // SAFETY: forwards to the superclass implementation.
            let _: () = unsafe { msg_send![super(self), textDidEndEditing: notification] };
            set_focused(self.ivars(), false);
        }
    }
);

fn set_focused(iv: &FieldIvars, focused: bool) {
    if iv.focused.replace(focused) == focused {
        return;
    }
    if let Some(ring) = iv.ring.get().and_then(Weak::load) {
        let c = focused.then(theme::accent_ring);
        fill(&ring, c.as_deref());
    }
    if let Some(b) = iv.boxv.get().and_then(Weak::load) {
        let line = if focused {
            theme::accent()
        } else {
            theme::line()
        };
        border(&b, &line, 1.0);
    }
}

/// A text input: bg-4 fill, 1 px line, radius 6; on focus an accent border and a 2 px
/// accent ring at 25%.
pub struct Field {
    /// The outer view, 2 pt larger than the box on every side.
    pub ring: Retained<NSView>,
    pub text: Retained<FieldText>,
}

impl Field {
    pub const H: CGFloat = 36.0;
    pub const RING: CGFloat = 2.0;

    /// `frame` is the box's frame in the superview.
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        mask: Mask,
        placeholder: &str,
        icon: Option<Icon>,
    ) -> Field {
        let (ring, boxv, tframe) = Self::parts(mtm, frame, mask, icon);
        let text = FieldText::alloc(mtm).set_ivars(FieldIvars::default());
        // SAFETY: `initWithFrame:` is NSTextField's designated initializer.
        let text: Retained<FieldText> = unsafe { msg_send![super(text), initWithFrame: tframe] };
        Self::fit(&text, text.ivars(), &ring, &boxv, placeholder);
        Field { ring, text }
    }

    /// A field's ring and box for `frame`, and the frame its text takes in the box.
    fn parts(
        mtm: MainThreadMarker,
        frame: NSRect,
        mask: Mask,
        icon: Option<Icon>,
    ) -> (Retained<NSView>, Retained<NSView>, NSRect) {
        let r = Self::RING;
        let ring = view(
            mtm,
            rect(
                frame.origin.x - r,
                frame.origin.y - r,
                frame.size.width + 2.0 * r,
                frame.size.height + 2.0 * r,
            ),
            mask,
        );
        if let Some(l) = ring.layer() {
            l.setCornerRadius(theme::RADIUS + r);
        }
        let (w, h) = (frame.size.width, frame.size.height);
        let boxv = view(mtm, rect(r, r, w, h), FLEX_W | FLEX_H);
        fill(&boxv, Some(&theme::bg_4()));
        if let Some(l) = boxv.layer() {
            l.setCornerRadius(theme::RADIUS);
        }
        border(&boxv, &theme::line(), 1.0);
        ring.addSubview(&boxv);

        let mut x = 12.0;
        if let Some(icon) = icon {
            let iv = icon_view(
                mtm,
                icon,
                16.0,
                &theme::muted(),
                rect(12.0, (h - 16.0) / 2.0, 16.0, 16.0),
            );
            hide_from_accessibility(&iv);
            boxv.addSubview(&iv);
            x = 36.0;
        }
        let th = line_height(&Self::font());
        // The text draws at the top of its frame, above the 2 pt `line_height` adds, so the
        // frame sits 1 pt low to centre it.
        let tframe = rect(x, ((h - th) / 2.0).round() - 1.0, w - x - 12.0, th);
        (ring, boxv, tframe)
    }

    fn font() -> Retained<NSFont> {
        theme::font(14.0, Weight::Regular)
    }

    /// Makes `text`, made at the frame `parts` gave, the editable part of `boxv`.
    fn fit(
        text: &NSTextField,
        iv: &FieldIvars,
        ring: &Retained<NSView>,
        boxv: &Retained<NSView>,
        placeholder: &str,
    ) {
        let _ = iv.ring.set(Weak::from_retained(ring));
        let _ = iv.boxv.set(Weak::from_retained(boxv));
        let font = Self::font();
        text.setBezeled(false);
        text.setBordered(false);
        text.setDrawsBackground(false);
        text.setEditable(true);
        text.setSelectable(true);
        text.setFocusRingType(NSFocusRingType::None);
        text.setFont(Some(&font));
        text.setTextColor(Some(&theme::ink()));
        text.setUsesSingleLineMode(true);
        text.setLineBreakMode(NSLineBreakMode::ByClipping);
        if let Some(cell) = text.cell() {
            cell.setScrollable(true);
            cell.setWraps(false);
        }
        text.setPlaceholderAttributedString(Some(&attributed(placeholder, &font, &theme::muted())));
        text.setAutoresizingMask(FLEX_W);
        boxv.addSubview(text);
    }

    pub fn is(&self, control: &NSControl) -> bool {
        std::ptr::eq::<NSControl>(control, &***self.text)
    }

    pub fn value(&self) -> String {
        self.text.stringValue().to_string()
    }

    pub fn set_value(&self, v: &str) {
        self.text.setStringValue(&NSString::from_str(v));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliderKind {
    /// Previews the target time while dragging; seeks on mouse-up.
    Seek,
    /// Sets the volume while dragging.
    Volume,
}

impl SliderKind {
    fn label(self) -> &'static str {
        match self {
            SliderKind::Seek => "Seek",
            SliderKind::Volume => "Volume",
        }
    }
}

/// A slider's value, and the value its fill was last drawn at.
#[derive(Debug, Clone, Copy, Default)]
struct Fill {
    value: f64,
    drawn: f64,
}

impl Fill {
    /// Takes `v`; true when the fill on screen, `w` points long at 1, is now off by half a
    /// point or more, or should appear or vanish. Measured from the drawn value, not the
    /// last one set: on a long track no single tick moves half a point.
    fn set(&mut self, v: f64, w: CGFloat) -> bool {
        self.value = v;
        ((self.drawn - v) * w).abs() >= 0.5 || (v == 0.0) != (self.drawn == 0.0)
    }

    /// The value to draw, which is then the one on screen.
    fn draw(&mut self) -> f64 {
        self.drawn = self.value;
        self.value
    }
}

pub struct SliderIvars {
    kind: SliderKind,
    fill: Cell<Fill>,
    /// The value VoiceOver reads, when not a percent.
    spoken: RefCell<String>,
    dragging: Cell<bool>,
    hovered: Cell<bool>,
    enabled: Cell<bool>,
    /// The track is loading: no fill or knob, and the shimmer sweeps it.
    buffering: Cell<bool>,
    shimmer: Shimmer,
}

define_class!(
    /// A thin custom-drawn slider: line-2 track, accent fill, knob on hover or drag.
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SliderIvars]
    pub struct Slider;

    impl Slider {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let (x0, w, mid) = self.track();
            let mut fill = self.ivars().fill.get();
            let v = fill.draw();
            self.ivars().fill.set(fill);
            theme::line_2().setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(x0, mid - 2.0, w, 4.0), 2.0, 2.0)
                .fill();
            if self.ivars().buffering.get() {
                return;
            }
            let heat = self.ivars().kind == SliderKind::Volume;
            let fill = if heat { theme::heat(v) } else { theme::accent() };
            if heat && v > 0.0 {
                // The gradient is pinned to the track, so turning up reveals the warmer end.
                // Rounded end caps, 1 pt strips between them.
                let fw = (w * v).max(4.0);
                let cap = |x: CGFloat, t: CGFloat| {
                    theme::heat(t).setFill();
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(x, mid - 2.0, 4.0, 4.0), 2.0, 2.0)
                        .fill();
                };
                cap(x0, 0.0);
                cap(x0 + fw - 4.0, v);
                let mut x = 2.0;
                while x < fw - 2.0 {
                    theme::heat(x / w).setFill();
                    NSBezierPath::fillRect(rect(x0 + x, mid - 2.0, (fw - 2.0 - x).min(1.5), 4.0));
                    x += 1.0;
                }
            } else if v > 0.0 {
                fill.setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    rect(x0, mid - 2.0, (w * v).max(4.0), 4.0),
                    2.0,
                    2.0,
                )
                .fill();
            }
            let iv = self.ivars();
            if iv.enabled.get() && (iv.hovered.get() || iv.dragging.get()) {
                fill.setFill();
                NSBezierPath::bezierPathWithOvalInRect(rect(x0 + w * v - 6.0, mid - 6.0, 12.0, 12.0))
                    .fill();
            }
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            // SAFETY: NSView's own `layout`.
            let _: () = unsafe { msg_send![super(self), layout] };
            self.ivars().shimmer.place(self.track_rect());
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if self.ivars().enabled.get() {
                self.drag(event);
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().hovered.set(true);
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        /// The spoken value if there is one, as the seek bar's time, else a percent.
        #[unsafe(method_id(accessibilityValue))]
        fn accessibility_value(&self) -> Option<Retained<AnyObject>> {
            let spoken = self.ivars().spoken.borrow();
            if spoken.is_empty() {
                let pct = (self.ivars().fill.get().value * 100.0).round();
                Some(Retained::into_super(Retained::into_super(Retained::into_super(
                    NSNumber::new_f64(pct),
                ))))
            } else {
                Some(Retained::into_super(Retained::into_super(NSString::from_str(&spoken))))
            }
        }

        #[unsafe(method(isAccessibilityEnabled))]
        fn accessibility_enabled(&self) -> bool {
            self.ivars().enabled.get()
        }

        #[unsafe(method(accessibilityPerformIncrement))]
        fn accessibility_increment(&self) -> bool {
            self.step(1)
        }

        #[unsafe(method(accessibilityPerformDecrement))]
        fn accessibility_decrement(&self) -> bool {
            self.step(-1)
        }
    }
);

impl Slider {
    const KNOB_R: CGFloat = 6.0;

    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        mask: Mask,
        kind: SliderKind,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SliderIvars {
            kind,
            fill: Cell::new(Fill::default()),
            spoken: RefCell::new(String::new()),
            dragging: Cell::new(false),
            hovered: Cell::new(false),
            enabled: Cell::new(true),
            buffering: Cell::new(false),
            shimmer: Shimmer::new(),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setAutoresizingMask(mask);
        if kind == SliderKind::Seek {
            this.setWantsLayer(true);
            if let Some(layer) = this.layer() {
                this.ivars().shimmer.attach(&layer);
            }
            this.ivars().shimmer.place(this.track_rect());
        }
        track_hover(&this, NSTrackingAreaOptions::EnabledDuringMouseDrag);
        this.setAccessibilityElement(true);
        // SAFETY: the role static is an immutable framework constant.
        this.setAccessibilityRole(Some(unsafe { NSAccessibilitySliderRole }));
        describe(&this, kind.label(), None);
        this
    }

    /// One keyboard-sized step, as the Left/Right and Cmd+Up/Down keys take.
    fn step(&self, dir: i8) -> bool {
        if !self.ivars().enabled.get() {
            return false;
        }
        let intent = match self.ivars().kind {
            SliderKind::Seek => Intent::SeekBy(i64::from(dir) * SEEK_STEP_SECS),
            SliderKind::Volume => Intent::VolumeBy(i16::from(dir) * VOLUME_STEP),
        };
        ui::with(|ui| ui.intent(intent));
        true
    }

    /// Ignored mid-drag. Redraws only when the fill would move by at least half a point.
    pub fn set_value(&self, v: f64) {
        let iv = self.ivars();
        if iv.dragging.get() {
            return;
        }
        let (_, w, _) = self.track();
        let mut fill = iv.fill.get();
        let redraw = fill.set(v.clamp(0.0, 1.0), w);
        iv.fill.set(fill);
        if redraw {
            self.setNeedsDisplay(true);
        }
    }

    /// What VoiceOver reads as the value instead of a percent; empty for the percent.
    pub fn set_spoken(&self, text: &str) {
        let mut spoken = self.ivars().spoken.borrow_mut();
        if *spoken != text {
            text.clone_into(&mut spoken);
        }
    }

    pub fn is_dragging(&self) -> bool {
        self.ivars().dragging.get()
    }

    /// Dims a disabled slider, which takes no input and shows no knob.
    pub fn set_enabled(&self, enabled: bool) {
        if self.ivars().enabled.replace(enabled) != enabled {
            self.setAlphaValue(if enabled { 1.0 } else { DIMMED });
            self.setNeedsDisplay(true);
        }
    }

    /// Hides the fill and knob and sweeps a light band along the track, or stops.
    pub fn set_buffering(&self, on: bool) {
        let iv = self.ivars();
        if iv.buffering.replace(on) != on {
            iv.shimmer.set(on, self);
            self.setNeedsDisplay(true);
        }
    }

    /// The 4 pt track.
    fn track_rect(&self) -> NSRect {
        let (x0, w, mid) = self.track();
        rect(x0, mid - 2.0, w, 4.0)
    }

    /// Track start x, width and centre y.
    fn track(&self) -> (CGFloat, CGFloat, CGFloat) {
        let b = self.bounds();
        let r = Self::KNOB_R;
        (
            b.origin.x + r,
            (b.size.width - 2.0 * r).max(1.0),
            (b.origin.y + b.size.height / 2.0).round(),
        )
    }

    /// Follows the drag to its mouse-up in a local event loop, as AppKit's own controls do, so
    /// `dragging` cannot outlive the gesture even if the window loses focus mid-drag.
    fn drag(&self, down: &NSEvent) {
        self.ivars().dragging.set(true);
        self.track_mouse(down, false);
        if let Some(window) = self.window() {
            let mask = NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
            let forever = NSDate::distantFuture();
            // SAFETY: the run-loop-mode static is an immutable framework constant.
            let mode = unsafe { NSEventTrackingRunLoopMode };
            while let Some(ev) = window.nextEventMatchingMask_untilDate_inMode_dequeue(
                mask,
                Some(&forever),
                mode,
                true,
            ) {
                let up = ev.r#type() == NSEventType::LeftMouseUp;
                if up {
                    // The seek's own update replaces the preview.
                    self.ivars().dragging.set(false);
                }
                self.track_mouse(&ev, up);
                if up {
                    break;
                }
            }
        }
        self.ivars().dragging.set(false);
        self.setNeedsDisplay(true);
    }

    fn track_mouse(&self, event: &NSEvent, done: bool) {
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        let (x0, w, _) = self.track();
        let v = ((p.x - x0) / w).clamp(0.0, 1.0);
        let mut fill = self.ivars().fill.get();
        fill.value = v;
        self.ivars().fill.set(fill);
        self.setNeedsDisplay(true);
        let kind = self.ivars().kind;
        match kind {
            SliderKind::Seek if done => {
                ui::with(|ui| ui.seek_fraction(v));
            }
            SliderKind::Seek => {
                ui::with(|ui| ui.preview_seek(v));
            }
            SliderKind::Volume => {
                ui::with(|ui| ui.set_volume((v * 100.0).round() as u8));
            }
        }
    }
}

/// Centred icon, heading, subtext and primary actions for an empty list.
pub struct EmptyState {
    pub view: Retained<NSView>,
    /// Fixed height, so resizing moves the block without squeezing its rows together.
    group: Retained<NSView>,
    icon: Retained<NSImageView>,
    heading: Retained<NSTextField>,
    sub: Retained<NSTextField>,
    /// Side by side, tagged with their index.
    actions: Vec<Retained<HoverButton>>,
    /// How much taller than one line the detail is now, which lifts the heading and icon.
    extra: Cell<CGFloat>,
}

impl EmptyState {
    const BUTTON_H: CGFloat = 36.0;
    const GROUP_H: CGFloat = 136.0;
    /// The detail wraps within this, centred.
    const SUB_MAX_W: CGFloat = 560.0;
    const MAX_ACTIONS: usize = 3;
    const ACTION_GAP: CGFloat = 8.0;

    /// The action buttons send `action` to `target`.
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        icon: Icon,
        target: &AnyObject,
        action: Sel,
    ) -> EmptyState {
        let view = view(mtm, frame, FLEX_W | FLEX_H);
        let (w, h) = (frame.size.width, frame.size.height);
        let gh = Self::GROUP_H;
        // Slightly above centre, which reads as centred.
        let group = self::view(
            mtm,
            rect(0.0, ((h - gh) / 2.0 + 8.0).round(), w, gh),
            FLEX_W | PIN_TOP | PIN_BOTTOM,
        );
        let centred = PIN_LEFT | PIN_RIGHT;
        let (sub_y, heading_y) = (62.0, 86.0);
        let iconv = icon_view(
            mtm,
            icon,
            32.0,
            &theme::muted(),
            rect(((w - 32.0) / 2.0).round(), heading_y + 18.0, 32.0, 32.0),
        );
        iconv.setAutoresizingMask(centred);
        hide_from_accessibility(&iconv);
        let heading = placed_label(
            mtm,
            "",
            &theme::font(16.0, Weight::SemiBold),
            &theme::ink(),
            0.0,
            heading_y,
            w,
            FLEX_W,
        );
        heading.setAlignment(NSTextAlignment::Center);
        let sub = placed_label(
            mtm,
            "",
            &theme::font(14.0, Weight::Regular),
            &theme::muted(),
            0.0,
            sub_y,
            w,
            FLEX_W,
        );
        sub.setAlignment(NSTextAlignment::Center);
        sub.setUsesSingleLineMode(false);
        sub.setMaximumNumberOfLines(0);
        sub.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        // So a path in the detail can be copied.
        sub.setSelectable(true);
        sub.setAutoresizingMask(centred);
        let action_sel = action;
        let actions: Vec<_> = (0..Self::MAX_ACTIONS)
            .map(|i| {
                let b = HoverButton::primary(mtm, rect(0.0, 0.0, 0.0, Self::BUTTON_H));
                b.setAutoresizingMask(centred);
                b.set_action(target, action_sel);
                b.setTag(i as isize);
                b
            })
            .collect();
        group.addSubview(&iconv);
        group.addSubview(&heading);
        group.addSubview(&sub);
        for b in &actions {
            group.addSubview(b);
        }
        view.addSubview(&group);
        EmptyState {
            view,
            group,
            icon: iconv,
            heading,
            sub,
            actions,
            extra: Cell::new(0.0),
        }
    }

    /// Wraps the detail within `SUB_MAX_W`, centred, and makes room for the lines it needs.
    fn fit_sub(&self) {
        let w = self.view.bounds().size.width;
        let sw = Self::SUB_MAX_W.min(w - 48.0).max(0.0);
        let font = self
            .sub
            .font()
            .unwrap_or_else(|| theme::font(14.0, Weight::Regular));
        let line = line_height(&font);
        let need = self.sub.cell().map_or(line, |c| {
            c.cellSizeForBounds(rect(0.0, 0.0, sw, 10_000.0))
                .height
                .ceil()
        });
        let extra = (need - line).max(0.0);
        let f = self.sub.frame();
        self.sub
            .setFrame(rect(((w - sw) / 2.0).round(), f.origin.y, sw, line + extra));
        let delta = extra - self.extra.replace(extra);
        for v in [&*self.heading, &*self.icon as &NSView] {
            let o = v.frame().origin;
            v.setFrameOrigin(NSPoint::new(o.x, o.y + delta));
        }
        let gh = Self::GROUP_H + extra;
        let h = self.view.bounds().size.height;
        self.group
            .setFrame(rect(0.0, ((h - gh) / 2.0 + 8.0).round(), w, gh));
    }

    /// With no `action`, the button hides.
    pub fn set(&self, icon: Icon, heading: &str, sub: &str, action: Option<&str>) {
        let action = action.map(|a| (a, None));
        self.set_actions(icon, heading, sub, action.as_slice());
    }

    /// One button per label, each with its image if any, up to `MAX_ACTIONS`, centred side by
    /// side; none hides them all.
    pub fn set_actions(
        &self,
        icon: Icon,
        heading: &str,
        sub: &str,
        labels: &[(&str, Option<&NSImage>)],
    ) {
        self.icon.setImage(icon.image(32.0).as_deref());
        set_text(&self.heading, heading);
        set_text(&self.sub, sub);
        self.fit_sub();
        let labels = &labels[..labels.len().min(Self::MAX_ACTIONS)];
        for (i, b) in self.actions.iter().enumerate() {
            b.setHidden(i >= labels.len());
        }
        // Lowers the rows by half the space a missing button leaves, so the block stays
        // centred.
        let drop = if labels.is_empty() {
            (self.sub.frame().origin.y / 2.0).round()
        } else {
            0.0
        };
        self.group.setBoundsOrigin(NSPoint::new(0.0, drop));
        let widths: Vec<CGFloat> = labels
            .iter()
            .zip(&self.actions)
            .map(|((l, image), b)| b.set_label_image(l, *image))
            .collect();
        let total = widths.iter().sum::<CGFloat>()
            + Self::ACTION_GAP * widths.len().saturating_sub(1) as CGFloat;
        let mut x = ((self.group.bounds().size.width - total) / 2.0).round();
        for (b, w) in self.actions.iter().zip(widths) {
            b.setFrame(rect(x, 0.0, w, Self::BUTTON_H));
            x += w + Self::ACTION_GAP;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_changes_apply_at_once_for_a_second() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        assert!(!keyboard_quiet(None, t0));
        assert!(keyboard_quiet(Some(t0), t0));
        assert!(keyboard_quiet(Some(t0), ms(999)));
        assert!(!keyboard_quiet(Some(t0), ms(1000)));
        // A key noted after `now` was read still counts.
        assert!(keyboard_quiet(Some(ms(5)), t0));
    }

    #[test]
    fn a_text_change_fades_out_then_in_within_the_standard_time() {
        let (out, fade_in, rise) = swap_steps(false, false);
        assert_eq!(out + fade_in, STANDARD);
        assert!(out < fade_in && rise > 0.0);
        // Reduce Motion keeps the fades and drops the rise.
        assert_eq!(swap_steps(false, true), (out, fade_in, 0.0));
        assert_eq!(
            swap_steps(true, false),
            (Duration::ZERO, Duration::ZERO, 0.0)
        );
    }

    #[test]
    fn catching_up_holds_still_until_it_ends() {
        let still_now = || STILL.with(Cell::get);
        assert!(!still_now());
        still(|| {
            assert!(still_now());
            still(|| assert!(still_now()));
            assert!(still_now());
        });
        assert!(!still_now());
    }

    /// Draws as AppKit would after `set` asks for it; returns how many draws `ticks` took.
    fn draws(fill: &mut Fill, ticks: impl IntoIterator<Item = f64>, w: CGFloat) -> usize {
        let mut n = 0;
        for v in ticks {
            if fill.set(v, w) {
                fill.draw();
                n += 1;
            }
        }
        n
    }

    #[test]
    fn a_long_track_still_moves_the_fill() {
        // A track of about 10 minutes on a 300 pt bar moves 0.12 pt per 250 ms tick, so the
        // fill moves every fifth tick.
        let mut fill = Fill::default();
        fill.set(0.1, 300.0);
        fill.draw();
        let ticks = (1..=40).map(|i| 0.1 + f64::from(i) * 0.0004);
        assert_eq!(draws(&mut fill, ticks, 300.0), 8);
        // Under half a point from what is drawn: no draw.
        assert!(!fill.set(fill.drawn + 0.001, 300.0));
    }

    #[test]
    fn the_fill_appears_and_vanishes_at_once() {
        let mut fill = Fill::default();
        assert!(fill.set(0.0001, 300.0));
        fill.draw();
        assert!(fill.set(0.0, 300.0));
    }
}
