//! Home's shelves as views. A refresh keeps the views of what did not change as the same
//! objects, so nothing on screen is torn down and made again; a mouse drags a shelf sideways;
//! a mouse drags a shelf's row in Customize Home into another place.
//! AppKit views need the main thread, which only a test without the harness runs on.

#[cfg(target_os = "macos")]
fn main() {
    use std::time::Duration;

    let mtm = objc2_foundation::MainThreadMarker::new()
        .expect("a test without the harness runs on the main thread");
    let _app = objc2_app_kit::NSApplication::sharedApplication(mtm);
    // A press waits on events; one that never comes would hang the test.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(20));
        eprintln!("shelves: timed out");
        std::process::exit(1);
    });
    mac::appearance_changes_repaint_existing_layers(mtm);
    mac::a_refresh_keeps_the_views_of_what_did_not_change(mtm);
    mac::a_reorder_keeps_rows_and_fills_the_visible_ones(mtm);
    mac::a_mouse_drags_a_shelf_sideways(mtm);
    // Last: Esc leaves no release waiting, but nothing after it presses.
    mac::a_mouse_drags_a_row_of_the_home_editor(mtm);
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{ClassType, MainThreadOnly, Message, define_class, msg_send};
    use objc2_app_kit::{
        NSApplication, NSBackingStoreType, NSButton, NSEvent, NSEventMask, NSEventModifierFlags,
        NSEventType, NSScreen, NSView, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{MainThreadMarker, NSObject, NSPoint, NSRect, NSSize, NSString};
    use requiem_core::{Collection, CollectionId, CollectionKind, Item, ProviderId, Shelf};
    use requiem_gui::app::home_editor::{HomeEditor, LIST_TOP, PITCH};
    use requiem_gui::app::shelves::{RowViews, Shelves};
    use requiem_gui::vm::{EditorRow, Intent, ShelfKey};
    use std::cell::RefCell;
    use std::rc::Rc;

    thread_local! {
        static BEFORE_TRACKED_EVENT: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    }

    define_class!(
        // SAFETY: NSWindow imposes no extra subclass requirements.
        #[unsafe(super(NSWindow, objc2_app_kit::NSResponder, NSObject))]
        #[thread_kind = MainThreadOnly]
        struct EditorTestWindow;

        impl EditorTestWindow {
            #[unsafe(method_id(nextEventMatchingMask:))]
            fn next_event(&self, mask: NSEventMask) -> Option<Retained<NSEvent>> {
                if let Some(before) = BEFORE_TRACKED_EVENT.take() {
                    before();
                }
                // SAFETY: forwards the same selector and mask to NSWindow.
                unsafe { msg_send![super(self), nextEventMatchingMask: mask] }
            }
        }
    );

    pub fn appearance_changes_repaint_existing_layers(mtm: MainThreadMarker) {
        use requiem_gui::app::{appearance, theme};
        use requiem_gui::vm::Appearance;
        appearance::apply(mtm, Appearance::Dark);
        appearance::observe(mtm);
        let view = NSView::initWithFrame(NSView::alloc(mtm), page_frame());
        appearance::set_background(&view, Some(&theme::bg()));
        let dark = view.layer().unwrap().backgroundColor().unwrap();
        appearance::apply(mtm, Appearance::Light);
        let light = view.layer().unwrap().backgroundColor().unwrap();
        assert_ne!(
            dark, light,
            "an existing layer must repaint after choosing Light"
        );
        appearance::apply(mtm, Appearance::Dark);
        assert_eq!(view.layer().unwrap().backgroundColor().unwrap(), dark);
        appearance::apply(mtm, Appearance::System);
        assert!(NSApplication::sharedApplication(mtm).appearance().is_none());
        println!("appearance: existing layers follow Light, Dark and System");
    }

    type Views = Vec<RowViews>;

    fn item(n: usize) -> Item {
        Item::Collection(Collection {
            id: CollectionId {
                provider: ProviderId("ytmusic".into()),
                id: n.to_string(),
            },
            kind: CollectionKind::Playlist,
            title: format!("Mix {n}"),
            subtitle: None,
            artwork_url: None,
        })
    }

    fn shelf(title: &str, items: impl IntoIterator<Item = usize>) -> Shelf {
        Shelf {
            title: title.into(),
            items: items.into_iter().map(item).collect(),
        }
    }

    fn ptr<T: Message>(v: &Retained<T>) -> *const T {
        Retained::as_ptr(v)
    }

    fn cards(views: &Views, row: usize) -> Vec<(usize, *const NSView)> {
        views[row].1.iter().map(|(i, c)| (*i, ptr(c))).collect()
    }

    /// `parent`'s subviews, checked to be in reading order: by their middles top to bottom,
    /// then left to right along a line, in a flipped view. VoiceOver reads them in this order.
    fn in_reading_order(parent: &NSView) -> Vec<*const NSView> {
        let subs: Vec<Retained<NSView>> = parent.subviews().iter().collect();
        let at = |v: &NSView| {
            let f = v.frame();
            ((f.origin.y + f.size.height / 2.0).round(), f.origin.x)
        };
        for pair in subs.windows(2) {
            assert!(
                at(&pair[0]) <= at(&pair[1]),
                "subviews out of reading order: {:?} before {:?}",
                at(&pair[0]),
                at(&pair[1])
            );
        }
        subs.iter().map(ptr).collect()
    }

    /// The accessibility children of `parent` among `of`, in the order VoiceOver reads them.
    fn read_order(parent: &NSView, of: &[*const NSView]) -> Vec<*const NSView> {
        // SAFETY: `accessibilityChildren` returns an array of objects, or nil.
        let kids: Option<Retained<objc2_foundation::NSArray>> =
            unsafe { msg_send![parent, accessibilityChildren] };
        kids.expect("accessibility children")
            .iter()
            .map(|k| Retained::as_ptr(&k).cast::<NSView>())
            .filter(|k| of.contains(k))
            .collect()
    }

    fn page_frame() -> NSRect {
        NSRect::new(NSPoint::ZERO, NSSize::new(1000.0, 2000.0))
    }

    /// A window's frame, its top at the top of the main screen. With a window server, a window
    /// never shown sits there for the server whatever its frame says, and a posted event's
    /// place in the window is reckoned from where the server has it: anywhere else, every
    /// posted move would land off by the difference.
    fn window_frame(mtm: MainThreadMarker) -> NSRect {
        let h = 600.0;
        let top = NSScreen::mainScreen(mtm).map_or(h, |s| {
            let f = s.frame();
            f.origin.y + f.size.height
        });
        NSRect::new(NSPoint::new(0.0, top - h), NSSize::new(1000.0, h))
    }

    pub fn a_refresh_keeps_the_views_of_what_did_not_change(mtm: MainThreadMarker) {
        let shelves = Shelves::new(mtm, page_frame());
        let page = vec![
            shelf("Mixes", 0..12),
            shelf("New", 100..112),
            shelf("Mixes", 200..212),
        ];
        shelves.set_shelves(&page, false);
        let before = shelves.views();
        assert_eq!(before.len(), 3);
        for (row, (_, c)) in before.iter().enumerate() {
            assert!(c.len() > 2, "row {row} made {} cards", c.len());
        }
        // The user scrolls the second row a little.
        let clip = before[1].0.contentView();
        clip.scrollToPoint(NSPoint::new(150.0, 0.0));
        before[1].0.reflectScrolledClipView(&clip);

        // A refresh changes the second row's second item, and adds a shelf before the rest.
        let mut fresh = page.clone();
        fresh[1].items[1] = item(999);
        fresh.insert(0, shelf("Hot", 300..305));
        shelves.set_shelves(&fresh, true);
        let after = shelves.views();
        assert_eq!(after.len(), 4);
        // The rows of unchanged shelves keep every view.
        for (old, new) in [(0, 1), (2, 3)] {
            assert_eq!(
                ptr(&before[old].0),
                ptr(&after[new].0),
                "row {old} was made again"
            );
            assert_eq!(
                cards(&before, old),
                cards(&after, new),
                "row {old}'s cards were made again"
            );
        }
        // The changed row keeps its scroll view, its place, and its other cards.
        assert_eq!(ptr(&before[1].0), ptr(&after[2].0));
        assert_eq!(after[2].0.contentView().bounds().origin.x, 150.0);
        let (old, new) = (cards(&before, 1), cards(&after, 2));
        let at = |cards: &[(usize, *const NSView)], i| cards.iter().find(|c| c.0 == i).map(|c| c.1);
        assert!(at(&new, 1).is_some(), "the changed item has no card");
        assert_ne!(
            at(&old, 1),
            at(&new, 1),
            "the changed item kept its old card"
        );
        for &(i, card) in &old {
            if i != 1 && at(&new, i).is_some() {
                assert_eq!(at(&new, i), Some(card), "card {i} was made again");
            }
        }

        // The same shelves again change nothing.
        shelves.set_shelves(&fresh, true);
        let again = shelves.views();
        for row in 0..4 {
            assert_eq!(ptr(&after[row].0), ptr(&again[row].0));
            assert_eq!(cards(&after, row), cards(&again, row));
        }

        // Another page, or another filter, starts over.
        shelves.set_shelves(&fresh, false);
        let other = shelves.views();
        assert_ne!(ptr(&again[1].0), ptr(&other[1].0));
        println!("shelves: unchanged rows and cards kept across a refresh");
    }

    pub fn a_reorder_keeps_rows_and_fills_the_visible_ones(mtm: MainThreadMarker) {
        // A page shorter than its shelves: the last ones start with no cards.
        let shelves = Shelves::new(mtm, NSRect::new(NSPoint::ZERO, NSSize::new(1000.0, 600.0)));
        let titles = ["S0", "S1", "S2", "S3", "S4", "S5"];
        let page: Vec<Shelf> = titles
            .iter()
            .enumerate()
            .map(|(n, t)| shelf(t, n * 100..n * 100 + 12))
            .collect();
        shelves.set_shelves(&page, false);
        let before = shelves.views();
        assert!(
            before[5].1.is_empty(),
            "the last shelf is far below the page"
        );
        // Customize Home moves the last shelf to the top, and the second to the bottom.
        let order = [5, 0, 2, 3, 4, 1];
        let moved: Vec<Shelf> = order.iter().map(|&i| page[i].clone()).collect();
        shelves.set_shelves(&moved, true);
        let after = shelves.views();
        assert_eq!(after.len(), 6);
        for (new, &old) in order.iter().enumerate() {
            assert_eq!(
                ptr(&before[old].0),
                ptr(&after[new].0),
                "shelf {old} was made again"
            );
        }
        // Every shelf the page shows has its cards; none is left blank.
        let vis = shelves.view.documentVisibleRect();
        let mut shown = 0;
        for (new, (scroll, cards)) in after.iter().enumerate() {
            let f = scroll.frame();
            let on_page = f.origin.y < vis.origin.y + vis.size.height
                && f.origin.y + f.size.height > vis.origin.y;
            if on_page {
                shown += 1;
                assert!(!cards.is_empty(), "shelf {} shows blank", order[new]);
            }
        }
        assert!(shown >= 2, "the page shows {shown} shelves");
        assert!(
            !after[0].1.is_empty(),
            "the shelf moved to the top is blank"
        );
        // VoiceOver reads the shelves in their new order.
        let doc = shelves.view.documentView().expect("the page's document");
        let subs = in_reading_order(&doc);
        let rows: Vec<*const NSView> = after
            .iter()
            .map(|(s, _)| Retained::as_ptr(s).cast::<NSView>())
            .collect();
        let at: Vec<usize> = rows
            .iter()
            .map(|r| subs.iter().position(|s| s == r).expect("a row's view"))
            .collect();
        assert!(at.is_sorted(), "rows listed out of order: {at:?}");
        assert_eq!(read_order(&doc, &rows), rows);
        println!("shelves: a reorder keeps every row and fills those on the page");
    }

    fn mouse(ty: NSEventType, at: NSPoint, t: f64, window: &NSWindow) -> Retained<NSEvent> {
        let none: *const AnyObject = std::ptr::null();
        // SAFETY: the arguments have the types of
        // `mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:`,
        // whose context may be nil.
        let event: Option<Retained<NSEvent>> = unsafe {
            msg_send![
                NSEvent::class(),
                mouseEventWithType: ty,
                location: at,
                modifierFlags: NSEventModifierFlags::empty(),
                timestamp: t,
                windowNumber: window.windowNumber(),
                context: none,
                eventNumber: 0isize,
                clickCount: 1isize,
                pressure: 1.0f32
            ]
        };
        event.expect("a mouse event")
    }

    /// Presses `card`, with the moves `path` from where it was pressed already waiting, the
    /// last of them where it is let go.
    fn press(card: &NSView, window: &NSWindow, path: &[(f64, f64)]) {
        let b = card.bounds();
        let centre = NSPoint::new(b.size.width / 2.0, b.size.height / 2.0);
        let start = card.convertPoint_toView(centre, None);
        let app = NSApplication::sharedApplication(card.mtm());
        let mut t = 100.0;
        for (i, &(dx, dy)) in path.iter().enumerate() {
            t += 0.01;
            let ty = if i + 1 == path.len() {
                NSEventType::LeftMouseUp
            } else {
                NSEventType::LeftMouseDragged
            };
            let to = NSPoint::new(start.x + dx, start.y + dy);
            app.postEvent_atStart(&mouse(ty, to, t, window), false);
        }
        card.mouseDown(&mouse(NSEventType::LeftMouseDown, start, 100.0, window));
    }

    pub fn a_mouse_drags_a_shelf_sideways(mtm: MainThreadMarker) {
        let shelves = Shelves::new(mtm, window_frame(mtm));
        // SAFETY: a window released only when the test drops it.
        let window = unsafe {
            let w = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                window_frame(mtm),
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            w.setReleasedWhenClosed(false);
            w
        };
        window.setContentView(Some(&shelves.view));
        shelves.set_shelves(&[shelf("Mixes", 0..20)], false);
        let views = shelves.views();
        let row = &views[0];
        let offset = || row.0.contentView().bounds().origin.x;
        let card = row.1[1].1.clone();
        let between = row.0.documentView().expect("the row's document");

        // A click, and a press that wanders less than the slop, do not move the row.
        press(&card, &window, &[(0.0, 0.0)]);
        press(&card, &window, &[(-3.0, 0.0), (-3.0, 0.0)]);
        assert_eq!(offset(), 0.0);
        // Up and down does nothing.
        press(
            &card,
            &window,
            &[(0.0, -60.0), (0.0, -120.0), (0.0, -120.0)],
        );
        assert_eq!(offset(), 0.0);
        // Dragged left, the row follows the pointer.
        press(
            &card,
            &window,
            &[(-60.0, 0.0), (-150.0, 5.0), (-150.0, 5.0)],
        );
        assert_eq!(offset(), 150.0);
        // And from between the cards too, within the row's start.
        press(
            &between,
            &window,
            &[(100.0, 0.0), (400.0, 0.0), (400.0, 0.0)],
        );
        assert_eq!(offset(), 0.0);
        // A drag in one move, past its slop at once.
        press(&card, &window, &[(-900.0, 0.0), (-900.0, 0.0)]);
        assert_eq!(offset(), 900.0);
        println!("shelves: a mouse drag scrolls a shelf sideways");
        window.close();
    }

    fn feed(title: &str) -> ShelfKey {
        ShelfKey::Feed {
            title: title.into(),
            nth: 0,
        }
    }

    fn key_down(code: u16, window: &NSWindow) -> Retained<NSEvent> {
        let none: *const AnyObject = std::ptr::null();
        let chars = NSString::from_str("\u{1b}");
        // SAFETY: the arguments have the types of
        // `keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:`,
        // whose context may be nil.
        let event: Option<Retained<NSEvent>> = unsafe {
            msg_send![
                NSEvent::class(),
                keyEventWithType: NSEventType::KeyDown,
                location: NSPoint::ZERO,
                modifierFlags: NSEventModifierFlags::empty(),
                timestamp: 200.0f64,
                windowNumber: window.windowNumber(),
                context: none,
                characters: &*chars,
                charactersIgnoringModifiers: &*chars,
                isARepeat: false,
                keyCode: code
            ]
        };
        event.expect("a key event")
    }

    pub fn a_mouse_drags_a_row_of_the_home_editor(mtm: MainThreadMarker) {
        let sent: Rc<RefCell<Vec<Intent>>> = Rc::default();
        let log = sent.clone();
        let editor = Rc::new(HomeEditor::new(mtm, window_frame(mtm), move |i| {
            log.borrow_mut().push(i)
        }));
        // SAFETY: a window released only when the test drops it.
        let window = unsafe {
            let w: Retained<EditorTestWindow> = msg_send![
                EditorTestWindow::alloc(mtm),
                initWithContentRect: window_frame(mtm),
                styleMask: NSWindowStyleMask::Borderless,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ];
            w.setReleasedWhenClosed(false);
            Retained::into_super(w)
        };
        window.setContentView(Some(&editor.view));
        let rows: Vec<EditorRow> = ["A", "B", "C", "D"]
            .iter()
            .map(|t| EditorRow {
                key: feed(t),
                title: (*t).into(),
                count: 4,
                art: Vec::new(),
                hidden: false,
            })
            .collect();
        editor.set(&rows, false);
        // SAFETY: a superview holds its subviews, so it is alive while the row is in it.
        let list = unsafe { editor.row_views()[0].superview() }.expect("the editor's list");
        // The rows' views, listed and read in the rows' order.
        let listed = |editor: &HomeEditor| {
            let rows: Vec<*const NSView> = editor.row_views().iter().map(ptr).collect();
            assert_eq!(in_reading_order(&list), rows, "rows listed out of order");
            assert_eq!(read_order(&list, &rows), rows, "rows read out of order");
        };
        let order = |keys: &[&str]| keys.iter().map(|t| feed(t)).collect::<Vec<_>>();
        let take = || std::mem::take(&mut *sent.borrow_mut());
        let at_slots = |editor: &HomeEditor| {
            for (i, v) in editor.row_views().iter().enumerate() {
                assert_eq!(
                    v.frame().origin.y,
                    LIST_TOP + i as f64 * PITCH,
                    "row {i} is out of its slot"
                );
            }
        };
        assert_eq!(editor.order(), order(&["A", "B", "C", "D"]));
        at_slots(&editor);

        // The window's y grows upward, the list's downward: down the list is a negative dy.
        // A down past two rows, and a little more, lands two places down.
        let down = -(2.0 * PITCH + 10.0);
        press(
            &editor.row_views()[0],
            &window,
            &[(0.0, -20.0), (0.0, down), (0.0, down)],
        );
        assert_eq!(
            take(),
            vec![Intent::MoveShelf {
                key: feed("A"),
                to: 2
            }]
        );
        assert_eq!(editor.order(), order(&["B", "C", "A", "D"]));
        at_slots(&editor);
        listed(&editor);

        // Up to the top.
        let up = 3.0 * PITCH;
        press(
            &editor.row_views()[3],
            &window,
            &[(0.0, 30.0), (0.0, up), (0.0, up)],
        );
        assert_eq!(
            take(),
            vec![Intent::MoveShelf {
                key: feed("D"),
                to: 0
            }]
        );
        assert_eq!(editor.order(), order(&["D", "B", "C", "A"]));
        listed(&editor);

        // Far past the end stops at the last place.
        press(
            &editor.row_views()[0],
            &window,
            &[(0.0, -1000.0), (0.0, -1000.0)],
        );
        assert_eq!(
            take(),
            vec![Intent::MoveShelf {
                key: feed("D"),
                to: 3
            }]
        );
        assert_eq!(editor.order(), order(&["B", "C", "A", "D"]));
        at_slots(&editor);

        // A press that wanders less than the slop selects the row and moves nothing.
        press(&editor.row_views()[1], &window, &[(0.0, -3.0), (0.0, -3.0)]);
        assert!(take().is_empty());
        assert_eq!(editor.selected(), Some(feed("C")));

        // A drop in its own slot sends nothing.
        press(
            &editor.row_views()[2],
            &window,
            &[(0.0, -20.0), (0.0, -10.0), (0.0, -10.0)],
        );
        assert!(take().is_empty());
        at_slots(&editor);
        listed(&editor);

        // Esc while dragging puts the row back.
        let app = NSApplication::sharedApplication(mtm);
        let row = editor.row_views()[0].clone();
        let b = row.bounds();
        let start =
            row.convertPoint_toView(NSPoint::new(b.size.width / 2.0, b.size.height / 2.0), None);
        app.postEvent_atStart(
            &mouse(
                NSEventType::LeftMouseDragged,
                NSPoint::new(start.x, start.y - 2.0 * PITCH),
                100.01,
                &window,
            ),
            false,
        );
        app.postEvent_atStart(&key_down(53, &window), false);
        row.mouseDown(&mouse(NSEventType::LeftMouseDown, start, 100.0, &window));
        assert!(take().is_empty());
        assert_eq!(editor.order(), order(&["B", "C", "A", "D"]));
        at_slots(&editor);
        listed(&editor);

        // VoiceOver's press acts, and says so; a disabled Reset neither.
        let press_ax = |label: &str| -> bool {
            let mut stack: Vec<Retained<NSView>> = vec![editor.view.clone()];
            while let Some(v) = stack.pop() {
                stack.extend(v.subviews().iter());
                let Some(b) = v.downcast_ref::<NSButton>() else {
                    continue;
                };
                let cell = b.cell().expect("a button's cell");
                // SAFETY: `accessibilityLabel` returns a string, or nil.
                let name: Option<Retained<NSString>> =
                    unsafe { msg_send![&*cell, accessibilityLabel] };
                let title = b.title().to_string();
                if name.map(|n| n.to_string()).as_deref() == Some(label) || title == label {
                    // SAFETY: `accessibilityPerformPress` takes nothing and returns a BOOL.
                    return unsafe { msg_send![&*cell, accessibilityPerformPress] };
                }
            }
            panic!("no button {label}");
        };
        assert!(press_ax("Hide A"));
        assert_eq!(
            take(),
            vec![Intent::SetShelfHidden {
                key: feed("A"),
                hidden: true
            }]
        );
        assert!(press_ax("Done"));
        assert_eq!(take(), vec![Intent::CustomizeHome(false)]);
        assert!(!press_ax("Reset"));
        assert!(take().is_empty());

        let refreshed = editor.clone();
        BEFORE_TRACKED_EVENT.set(Some(Box::new(move || refreshed.set(&rows, false))));
        press(&editor.row_views()[0], &window, &[(0.0, down), (0.0, down)]);
        assert!(take().is_empty(), "a refresh invalidated the drag");
        assert_eq!(editor.order(), order(&["A", "B", "C", "D"]));
        println!("home editor: a mouse drag moves a shelf, and Esc puts it back");
        window.close();
    }
}
