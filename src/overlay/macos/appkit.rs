//! The application, three panels and their views stay on the main run loop.
use super::*;
use crate::desktop::macos::{
    HUD, Hud, capture_capabilities, marker,
    objc::{Id, class, msg, rgba_bitmap, sel_registerName},
    valid_hud,
};
use crate::overlay::layout::appkit_geometry;
use core_graphics::{
    display::{
        CGDisplayRegisterReconfigurationCallback, CGDisplayRemoveReconfigurationCallback, CGPoint,
        CGRect, CGSize,
    },
    event::EventField,
    sys::CGEventRef,
};
use std::{
    cell::RefCell,
    ffi::{c_char, c_void},
    ptr::{null, null_mut},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};
use viewport::{Pointer, Viewport, clamp_viewport};

use crate::desktop::macos::objc::{NO, ObjcBool, YES};
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    static NSDefaultRunLoopMode: Id;
}
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    static NSApp: Id;
    static NSApplicationDidChangeScreenParametersNotification: Id;
    static NSWorkspaceActiveSpaceDidChangeNotification: Id;
    static NSWindowDidChangeBackingPropertiesNotification: Id;
}
unsafe extern "C" {
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn pthread_main_np() -> i32;
    fn objc_allocateClassPair(parent: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn objc_disposeClassPair(class: Id);
    fn class_addMethod(
        class: Id,
        selector: Id,
        implementation: *const c_void,
        types: *const c_char,
    ) -> ObjcBool;
}

// NSRange is two NSUIntegers. CGRect here is an argument, never a return
// through msg!. Large getters below call their typed IMP on both architectures.
type InputCallback =
    unsafe extern "C" fn(*const c_void, Id, u32, *const u8, usize, TextRange, TextRange);
unsafe extern "C" {
    fn deskdive_input_install(window: Id, context: *const c_void, send: InputCallback);
    fn deskdive_input_sync(
        window: Id,
        bytes: *const u8,
        length: usize,
        marked: TextRange,
        selected: TextRange,
    );
    fn deskdive_input_anchor(window: Id, local: CGRect);
    fn deskdive_input_focus(window: Id, editing: bool, discard: bool) -> bool;
}

// Implemented in stage.m. Frames and points are AppKit's, from the bottom left.
unsafe extern "C" {
    fn deskdive_stage_new(frame: CGRect, marker: i64) -> Id;
    fn deskdive_stage_display(stage: Id, frame: CGRect);
    fn deskdive_stage_control(stage: Id, cue: i32);
    fn deskdive_stage_click(stage: Id, point: CGPoint);
    fn deskdive_stage_free(stage: Id);
    fn deskdive_glass_new() -> Id;
    fn deskdive_glass_place(glass: Id, frame: CGRect, radius: f64);
    fn deskdive_window_fade(window: Id, alpha: f64) -> f64;
    fn deskdive_window_alpha(window: Id, alpha: f64);
}

fn sync_document(window: Id, editor: &Editor) {
    let (text, marked, selected) = editor.document();
    unsafe {
        deskdive_input_sync(window, text.as_ptr(), text.len(), marked, selected);
    }
}

unsafe extern "C" fn input_event(
    context: *const c_void,
    window: Id,
    kind: u32,
    bytes: *const u8,
    len: usize,
    selected: TextRange,
    replacement: TextRange,
) {
    // Windows owns the context until it deactivates the view on the main thread.
    let editor = unsafe { &*context.cast::<RefCell<Editor>>() };
    let Ok(text) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(bytes, len) }) else {
        return;
    };
    let mut editor = editor.borrow_mut();
    editor.input(kind, text, selected, replacement);
    sync_document(window, &editor);
    // A candidate clicked in the system window can arrive while nextEvent
    // is waiting, without a key event for our panel.
    post_wake();
}

#[repr(C)]
#[derive(Default)]
struct NSEdgeInsets {
    top: f64,
    left: f64,
    bottom: f64,
    right: f64,
}

// Call the typed implementation directly. A 32-byte struct result would need
// objc_msgSend_stret on x86_64, but ordinary objc_msgSend on arm64.
// The caller must check availability and supply the getter's exact return type.
unsafe fn screen_property<T>(screen: Id, selector: Id) -> T {
    unsafe {
        let get =
            msg!(screen, c"methodForSelector:", unsafe extern "C" fn(Id, Id) -> T, Id => selector);
        get(screen, selector)
    }
}

fn ns_screen(display_id: u32) -> Option<Id> {
    unsafe {
        // mainScreen follows keyboard focus, which may be on a different display.
        let list = msg!(class(c"NSScreen"), c"screens", Id);
        let key = msg!(class(c"NSString"), c"stringWithUTF8String:", Id,
            *const c_char => c"NSScreenNumber".as_ptr());
        if list.is_null() || key.is_null() {
            return None;
        }
        for i in 0..msg!(list, c"count", usize) {
            let screen = msg!(list, c"objectAtIndex:", Id, usize => i);
            if screen.is_null() {
                continue;
            }
            let devices = msg!(screen, c"deviceDescription", Id);
            if devices.is_null() {
                continue;
            }
            let number = msg!(devices, c"objectForKey:", Id, Id => key);
            if number.is_null() || msg!(number, c"unsignedIntValue", u32) != display_id {
                continue;
            }
            return Some(screen);
        }
    }
    None
}

#[derive(Clone, Copy)]
pub(super) struct Display {
    pub screen: Screen,
    pub scale: f64,
    pub usable: Rect,
    full: CGRect,
}

impl Display {
    pub fn new(screen: Screen) -> ResultOf<Self> {
        let ns =
            ns_screen(screen.id).ok_or_else(|| OverlayError::Unavailable("NSScreen".into()))?;
        let (full, visible, scale, safe): (CGRect, CGRect, f64, NSEdgeInsets) = unsafe {
            let selector = sel_registerName(c"safeAreaInsets".as_ptr());
            (
                screen_property(ns, sel_registerName(c"frame".as_ptr())),
                screen_property(ns, sel_registerName(c"visibleFrame".as_ptr())),
                msg!(ns, c"backingScaleFactor", f64),
                if msg!(ns,c"respondsToSelector:",ObjcBool,Id=>selector) != NO {
                    screen_property(ns, selector)
                } else {
                    NSEdgeInsets::default()
                },
            )
        };
        if !scale.is_finite() || scale <= 0. {
            return Err(OverlayError::Backend("NSScreen scale".into()));
        }
        let visible_pixels = viewport::visible_pixels(
            screen.pixels,
            (full.origin.x, full.origin.y, full.size.height),
            (
                visible.origin.x,
                visible.origin.y,
                visible.size.width,
                visible.size.height,
            ),
            scale,
        );
        // Both insets are measured from the same top edge.
        let top = appkit_geometry::top_inset(
            (full.origin.y, full.size.height),
            (visible.origin.y, visible.size.height),
            safe.top,
            scale,
        );
        let inset = |n: f64| (n * scale).ceil() as u32;
        let left = inset(safe.left);
        let safe_pixels = Rect {
            x: screen.pixels.x.saturating_add_unsigned(left),
            y: screen.pixels.y.saturating_add_unsigned(top),
            width: screen.pixels.width.saturating_sub(left + inset(safe.right)),
            height: screen
                .pixels
                .height
                .saturating_sub(top + inset(safe.bottom)),
        };
        let (usable, _) = clamp_viewport(visible_pixels, safe_pixels)
            .ok_or_else(|| OverlayError::Unavailable("NSScreen.visibleFrame".into()))?;
        Ok(Self {
            screen,
            full,
            scale,
            usable,
        })
    }
}

pub(super) fn post_wake() {
    let _pool = Pool::new();
    unsafe {
        let app = NSApp;
        if app.is_null() {
            return;
        }
        let event = msg!(class(c"NSEvent"), c"otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:", Id,
            usize => 15, CGPoint => CGPoint::default(), usize => 0, f64 => 0.,
            isize => 0, Id => null_mut(), i16 => 0, isize => 0, isize => 0);
        if !event.is_null() {
            msg!(app, c"postEvent:atStart:", (), Id => event, ObjcBool => NO);
        }
    }
}

static REDRAW: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn display_changed(_: u32, flags: u32, _: *const c_void) {
    if flags & 1 == 0 {
        REDRAW.store(true, Ordering::Release);
        post_wake();
    }
}

pub(super) struct Application(Id);
impl Application {
    pub(super) fn launch() -> Result<Self, OverlayError> {
        unsafe {
            if pthread_main_np() == 0 {
                return Err(disconnected());
            }
            let app = msg!(class(c"NSApplication"), c"sharedApplication", Id);
            if app.is_null() {
                return Err(OverlayError::Unavailable("NSApplication".into()));
            }
            msg!(app, c"setActivationPolicy:", ObjcBool, isize => 1); // Accessory
            msg!(app, c"finishLaunching", ());
            CGDisplayRegisterReconfigurationCallback(display_changed, null());
            Ok(Self(app))
        }
    }

    pub(super) fn pump(&self, mut windows: Option<&mut Windows>) {
        unsafe {
            let before = windows.as_ref().map_or(0, |w| w.events.len());
            // A window that ignores the mouse is not told when the pointer moves
            // from a rounded corner onto a button, so look again shortly.
            let corner = windows.as_ref().is_some_and(|w| w.pointer_on_corner());
            let faded = windows.as_ref().and_then(|w| w.fade_end());
            let wait = faded
                .map(|at| at.saturating_duration_since(Instant::now()).as_secs_f64())
                .into_iter()
                .chain(corner.then_some(0.05))
                .reduce(f64::min);
            let until = match wait {
                Some(wait) => {
                    msg!(class(c"NSDate"), c"dateWithTimeIntervalSinceNow:", Id, f64 => wait)
                }
                None => msg!(class(c"NSDate"), c"distantFuture", Id),
            };
            let e = msg!(self.0, c"nextEventMatchingMask:untilDate:inMode:dequeue:", Id,
                u64 => u64::MAX, Id => until, Id => NSDefaultRunLoopMode, ObjcBool => YES);
            if !e.is_null() && !windows.as_mut().is_some_and(|w| w.handle(e)) {
                msg!(self.0, c"sendEvent:", (), Id => e);
            }
            if let Some(w) = windows {
                w.events.append(&mut w.editor.borrow_mut().events);
                w.finish_fades(Instant::now());
                w.sync_hover(crate::desktop::macos::current_pointer());
                if w.visible && w.editing && msg!(w.pill.window.0, c"isKeyWindow", ObjcBool) == NO {
                    w.blur(false);
                    w.events.push(UiInput::FocusLost);
                }
                if REDRAW.swap(false, Ordering::AcqRel) {
                    w.events.push(UiInput::Redraw);
                }
                if w.events.len() != before {
                    if let Some(wake) = &w.wake {
                        wake();
                    }
                    w.signal.notify();
                }
            }
            msg!(self.0, c"updateWindows", ());
        }
    }
}

impl Drop for Application {
    fn drop(&mut self) {
        unsafe {
            CGDisplayRemoveReconfigurationCallback(display_changed, null());
        }
    }
}

// A borderless panel normally cannot become key. Permit it for the command
// panel alone. Passive mouse clicks are consumed before AppKit can focus it.
fn command_class() -> Result<Id, OverlayError> {
    extern "C" fn geometry_changed(_: Id, _: Id, _: Id) {
        REDRAW.store(true, Ordering::Release);
        post_wake();
    }
    extern "C" fn can_key(_: Id, _: Id) -> ObjcBool {
        YES
    }
    let name = c"DeskDiveCommandPanel";
    let existing = class(name);
    if !existing.is_null() {
        return Ok(existing);
    }
    unsafe {
        let cls = objc_allocateClassPair(class(c"NSPanel"), name.as_ptr(), 0);
        let encoding = if cfg!(target_arch = "aarch64") {
            c"B@:"
        } else {
            c"c@:"
        };
        if cls.is_null()
            || class_addMethod(
                cls,
                sel_registerName(c"canBecomeKeyWindow".as_ptr()),
                can_key as *const c_void,
                encoding.as_ptr(),
            ) == NO
            || class_addMethod(
                cls,
                sel_registerName(c"deskdiveGeometryChanged:".as_ptr()),
                geometry_changed as *const c_void,
                c"v@:@".as_ptr(),
            ) == NO
        {
            if !cls.is_null() {
                objc_disposeClassPair(cls);
            }
            return Err(OverlayError::Unavailable(
                "objc_allocateClassPair (NSPanel)".into(),
            ));
        }
        objc_registerClassPair(cls);
        Ok(cls)
    }
}

struct Panel(Id);

impl Panel {
    fn new(canvas: bool, command: bool) -> Result<Self, OverlayError> {
        let cls = if !command {
            class(c"NSPanel")
        } else {
            command_class()?
        };
        unsafe {
            let p = msg!(cls, c"alloc", Id);
            let p = msg!(p, c"initWithContentRect:styleMask:backing:defer:", Id,
                CGRect => rect(0., 0., 1., 1.), usize => 1 << 7, usize => 2, ObjcBool => NO); // nonactivating, buffered
            if p.is_null() {
                return Err(OverlayError::Unavailable("NSPanel".into()));
            }
            if !canvas {
                msg!(p, c"setAcceptsMouseMovedEvents:", (), ObjcBool => YES);
            }
            if command {
                let center = msg!(class(c"NSNotificationCenter"), c"defaultCenter", Id);
                let workspace = msg!(
                    msg!(class(c"NSWorkspace"), c"sharedWorkspace", Id),
                    c"notificationCenter",
                    Id
                );
                for (source, notification) in [
                    (center, NSApplicationDidChangeScreenParametersNotification),
                    (center, NSWindowDidChangeBackingPropertiesNotification),
                    (workspace, NSWorkspaceActiveSpaceDidChangeNotification),
                ] {
                    msg!(source,c"addObserver:selector:name:object:",(),Id=>p,
                        Id=>sel_registerName(c"deskdiveGeometryChanged:".as_ptr()),Id=>notification,Id=>null_mut());
                }
            }
            msg!(p, c"setReleasedWhenClosed:", (), ObjcBool => NO);
            msg!(p, c"setOpaque:", (), ObjcBool => NO);
            msg!(p, c"setBackgroundColor:", (), Id => msg!(class(c"NSColor"), c"clearColor", Id));
            msg!(p, c"setHasShadow:", (), ObjcBool => NO);
            msg!(p, c"setHidesOnDeactivate:", (), ObjcBool => NO);
            msg!(p, c"setLevel:", (), isize => 25); // NSStatusWindowLevel
            msg!(p, c"setCollectionBehavior:", (), usize => 1 | (1 << 4) | (1 << 6) | (1 << 8)); // all Spaces, stationary, ignores cycle, full-screen auxiliary
            msg!(p, c"setBecomesKeyOnlyIfNeeded:", (), ObjcBool => YES);
            msg!(p, c"setIgnoresMouseEvents:", (), ObjcBool => if canvas { YES } else { NO });
            Ok(Self(p))
        }
    }

    fn place(&self, frame: CGRect, content: Id, glass: Option<Id>) {
        unsafe {
            msg!(self.0, c"setFrame:display:", (), CGRect => frame, ObjcBool => NO);
            // Replacing the content view would blink the glass. In the command
            // panel it would also resign first responder and end the current
            // conversion.
            let view = msg!(self.0, c"contentView", Id);
            msg!(view, c"setSubviews:", (), Id => layers(glass, content));
            msg!(self.0, c"display", ());
        }
    }
}

/// A display inside the canvas, given the canvas's left and bottom edges.
fn local_frame(screen: &Screen, (left, bottom): (f64, f64)) -> CGRect {
    let r = screen.points;
    rect(
        r.origin.x - left,
        bottom - r.origin.y - r.size.height,
        r.size.width,
        r.size.height,
    )
}

/// Back to front.
fn layers(glass: Option<Id>, content: Id) -> Id {
    unsafe {
        let views = msg!(class(c"NSMutableArray"), c"array", Id);
        for view in glass.into_iter().chain([content]) {
            msg!(views, c"addObject:", (), Id => view);
        }
        views
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            for center in [
                msg!(class(c"NSNotificationCenter"), c"defaultCenter", Id),
                msg!(
                    msg!(class(c"NSWorkspace"), c"sharedWorkspace", Id),
                    c"notificationCenter",
                    Id
                ),
            ] {
                msg!(center,c"removeObserver:",(),Id=>self.0);
            }
            msg!(self.0, c"close", ());
            msg!(self.0, c"release", ());
        }
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> CGRect {
    CGRect::new(&CGPoint::new(x, y), &CGSize::new(width, height))
}

// The panel owns its content view, which retains each image view, image and
// bitmap representation. Replace the borrowed handles with the content view.
struct Bitmap {
    view: Id,
    rep: Id,
    crop: Rect,
    size: CGSize,
}

fn require(value: Id, name: &str) -> Result<Id, OverlayError> {
    if value.is_null() {
        Err(OverlayError::Unavailable(name.into()))
    } else {
        Ok(value)
    }
}

/// The glow around each display and the agent's own pointer. The canvas window
/// that holds them ignores the mouse and stays out of DeskDive's own captures.
/// Dropping it gives the system cursor back.
struct Stage(Id);

impl Drop for Stage {
    fn drop(&mut self) {
        unsafe { deskdive_stage_free(self.0) };
    }
}

/// System glass behind a surface's bitmap.
struct Glass(Id);

impl Glass {
    fn new() -> Result<Self, OverlayError> {
        unsafe {
            let view = require(deskdive_glass_new(), "NSGlassEffectView")?;
            Ok(Self(msg!(view, c"retain", Id)))
        }
    }
}

impl Drop for Glass {
    fn drop(&mut self) {
        unsafe { msg!(self.0, c"release", ()) };
    }
}

impl Bitmap {
    fn new(crop: Rect, frame: CGRect) -> Result<Self, OverlayError> {
        unsafe {
            let rep = require(rgba_bitmap(crop.width, crop.height), "NSBitmapImageRep")?;
            msg!(rep,c"setSize:",(),CGSize=>frame.size);
            let image = msg!(msg!(class(c"NSImage"), c"alloc", Id), c"initWithSize:", Id, CGSize => frame.size);
            require(msg!(image, c"autorelease", Id), "NSImage")?;
            msg!(image, c"setCacheMode:", (), usize => 3); // NSImageCacheNever
            msg!(image, c"addRepresentation:", (), Id => rep);
            let view = msg!(msg!(class(c"NSImageView"), c"alloc", Id), c"initWithFrame:", Id, CGRect => frame);
            require(msg!(view, c"autorelease", Id), "NSImageView")?;
            msg!(view, c"setImageScaling:", (), usize => 1);
            msg!(view, c"setImage:", (), Id => image);
            Ok(Self {
                view,
                rep,
                crop,
                size: frame.size,
            })
        }
    }

    fn upload(&self, area: Rect, pixels: &Pixmap) -> Result<(), OverlayError> {
        let Some((src, dest)) = viewport::damage_region(area, self.crop) else {
            return Ok(());
        };
        if area.width != pixels.width() || area.height != pixels.height() {
            return Err(OverlayError::Backend("NSBitmapImageRep bounds".into()));
        }
        unsafe {
            let dst = msg!(self.rep, c"bitmapData", *mut u8);
            if dst.is_null() {
                return Err(OverlayError::Backend("NSBitmapImageRep data".into()));
            }
            for y in 0..src.height as usize {
                let start = ((src.y as usize + y) * area.width as usize + src.x as usize) * 4;
                let offset =
                    ((dest.y as usize + y) * self.crop.width as usize + dest.x as usize) * 4;
                std::ptr::copy_nonoverlapping(
                    pixels.data().as_ptr().add(start),
                    dst.add(offset),
                    src.width as usize * 4,
                );
            }
            let sx = self.size.width / f64::from(self.crop.width);
            let sy = self.size.height / f64::from(self.crop.height);
            let dirty = rect(
                f64::from(dest.x) * sx,
                self.size.height - (f64::from(dest.y) + f64::from(dest.height)) * sy,
                f64::from(dest.width) * sx,
                f64::from(dest.height) * sy,
            );
            msg!(self.view, c"setNeedsDisplayInRect:", (), CGRect => dirty);
        }
        Ok(())
    }
}

fn tracking(view: Id) -> Result<(), OverlayError> {
    unsafe {
        let area = msg!(msg!(class(c"NSTrackingArea"), c"alloc", Id), c"initWithRect:options:owner:userInfo:", Id,
            CGRect => CGRect::default(), usize => 0x01|0x02|0x80|0x200, Id => view, Id => null_mut());
        require(area, "NSTrackingArea")?;
        // The view retains the area and is its non-retained owner.
        msg!(view, c"addTrackingArea:", (), Id => area);
        msg!(area, c"release", ());
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Placement {
    viewport: Viewport,
    /// The whole surface, including any part the display edge crops.
    requested: (u32, u32),
    bounds: CGRect,
    scale: f64,
}
struct Surface {
    window: Panel,
    placement: Option<Placement>,
    ordered: bool,
    /// Fading out until then. The window stays ordered and published, so
    /// captures leave it out, but it takes no input.
    leaving: Option<Instant>,
    /// A fade may still be running.
    faded: bool,
    bitmap: Option<Bitmap>,
    input: Option<InputShape>,
    ignoring: bool,
    /// Show glass behind the bitmap from the next draw on.
    frosted: bool,
    glass: Option<Glass>,
}
impl Surface {
    fn hover(&mut self, cursor: Option<CGPoint>, dragging: bool) {
        let local = self.placement.and_then(|p| {
            let pt = cursor?;
            if !p.bounds.contains(&pt) {
                return None;
            }
            Some((
                ((pt.x - p.bounds.origin.x) * p.scale).floor() as i32 + p.viewport.crop_offset.0,
                ((pt.y - p.bounds.origin.y) * p.scale).floor() as i32 + p.viewport.crop_offset.1,
            ))
        });
        let ignore = self.leaving.is_some()
            || viewport::should_ignore_mouse(self.input.map(|s| s.rect), local, dragging)
            || !dragging
                && local.is_some_and(|(x, y)| self.input.is_some_and(|s| !s.contains(x, y)));
        if self.ignoring != ignore {
            self.ignoring = ignore;
            unsafe {
                msg!(self.window.0,c"setIgnoresMouseEvents:",(),ObjcBool=>if ignore { YES } else { NO });
            }
        }
    }

    /// Where the window is, unless it is on its way out.
    fn bounds(&self) -> Option<CGRect> {
        let p = self.placement.filter(|_| self.leaving.is_none())?;
        Some(p.bounds)
    }

    fn interactive_cg(&self, region: Option<Rect>) -> Option<CGRect> {
        let p = self.placement.filter(|_| self.leaving.is_none())?;
        let (x, y, w, h) = viewport::hit_rect_in_points(
            region,
            p.viewport,
            (p.bounds.origin.x, p.bounds.origin.y),
            p.scale,
        )?;
        Some(rect(x, y, w, h))
    }
    fn new(pill: bool) -> Result<Self, OverlayError> {
        Ok(Self {
            window: Panel::new(false, pill)?,
            placement: None,
            ordered: false,
            leaving: None,
            faded: false,
            bitmap: None,
            input: None,
            ignoring: false,
            frosted: true,
            glass: None,
        })
    }
    fn draw(
        &mut self,
        pixels: Option<&Pixmap>,
        requested: Rect,
        display: Display,
        primary_height: f64,
        input: Option<InputShape>,
    ) -> Result<(), OverlayError> {
        let Display {
            screen: display,
            full,
            scale,
            usable,
        } = display;
        let changed = self.input != input;
        self.input = input;
        if requested.width == 1 && requested.height == 1 && input.is_none() {
            self.placement = None;
            return Ok(());
        }
        let Some((clipped, crop)) = clamp_viewport(requested, usable) else {
            self.placement = None;
            return Ok(());
        };
        let viewport = Viewport {
            screen: clipped,
            crop_offset: (crop.x, crop.y),
        };
        let frame = rect(
            full.origin.x + f64::from(clipped.x - display.pixels.x) / scale,
            full.origin.y + full.size.height
                - (f64::from(clipped.y - display.pixels.y) + f64::from(clipped.height)) / scale,
            f64::from(clipped.width) / scale,
            f64::from(clipped.height) / scale,
        );
        let area = Rect {
            x: 0,
            y: 0,
            ..requested
        };
        let size = (requested.width, requested.height);
        let kept = self.placement.filter(|old| {
            let (from, to) = (old.viewport, viewport);
            old.scale == scale
                && old.requested == size
                && from.crop_offset == to.crop_offset
                && (from.screen.width, from.screen.height) == (to.screen.width, to.screen.height)
                && self.frosted == self.glass.is_some()
        });
        let moved = kept.is_none();
        if moved {
            let pixels = pixels.ok_or_else(|| OverlayError::Backend("HUD bitmap".into()))?;
            let bitmap = Bitmap::new(crop, rect(0., 0., frame.size.width, frame.size.height))?;
            bitmap.upload(area, pixels)?;
            tracking(bitmap.view)?;
            if !self.frosted {
                self.glass = None;
            } else if self.glass.is_none() {
                self.glass = Some(Glass::new()?);
            }
            let glass = self.glass.as_ref().map(|glass| {
                // The whole face, including any part the display edge crops.
                let below = f64::from(requested.height) - f64::from(crop.y);
                let face = rect(
                    -f64::from(crop.x) / scale,
                    frame.size.height - below / scale,
                    f64::from(requested.width) / scale,
                    f64::from(requested.height) / scale,
                );
                let radius = input.map_or(face.size.height / 2., |shape| {
                    f64::from(shape.radius_px) / scale
                });
                unsafe { deskdive_glass_place(glass.0, face, radius) };
                glass.0
            });
            self.window.place(frame, bitmap.view, glass);
            self.bitmap = Some(bitmap);
        } else {
            // Keep the tracking area stable through pulses, hover repaints and
            // drags.
            if let (Some(pixels), Some(bitmap)) = (pixels, &self.bitmap) {
                bitmap.upload(area, pixels)?;
            }
            if kept.is_some_and(|old| old.viewport != viewport) {
                unsafe { msg!(self.window.0, c"setFrameOrigin:", (), CGPoint => frame.origin) };
            }
        }
        if changed || moved {
            unsafe {
                msg!(self.window.0,c"setHasShadow:",(),ObjcBool=>if input.is_some(){YES}else{NO});
                msg!(self.window.0, c"invalidateShadow", ());
            }
        }
        let bounds = rect(
            frame.origin.x,
            appkit_geometry::flip_y(primary_height, frame.origin.y, frame.size.height),
            frame.size.width,
            frame.size.height,
        );
        self.placement = Some(Placement {
            viewport,
            requested: size,
            bounds,
            scale,
        });
        Ok(())
    }
    fn order(&mut self, show: bool, fade: bool) {
        if show && self.placement.is_some() {
            let back = self.leaving.take().is_some();
            let new = !std::mem::replace(&mut self.ordered, true);
            if !fade {
                self.opaque();
            } else if new {
                unsafe { deskdive_window_alpha(self.window.0, 0.) };
            }
            if new {
                self.window.order(true);
            }
            if fade && (new || back) {
                self.fade(1.);
            }
        } else if self.ordered && fade {
            if self.leaving.is_none() {
                self.leaving = Some(Instant::now() + self.fade(0.));
            }
        } else if self.ordered {
            self.window.order(false);
            self.ordered = false;
            self.leaving = None;
            self.opaque();
        }
    }

    fn fade(&mut self, alpha: f64) -> Duration {
        self.faded = true;
        Duration::from_secs_f64(unsafe { deskdive_window_fade(self.window.0, alpha) })
    }

    /// End any fade at once.
    fn opaque(&mut self) {
        if std::mem::take(&mut self.faded) {
            unsafe { deskdive_window_alpha(self.window.0, 1.) };
        }
    }
}
impl Panel {
    fn order(&self, show: bool) {
        unsafe {
            if show {
                msg!(self.0, c"orderFrontRegardless", ());
            } else {
                msg!(self.0, c"orderOut:", (), Id => null_mut());
            }
        }
    }
    fn id(&self) -> u32 {
        u32::try_from(unsafe { msg!(self.0, c"windowNumber", isize) }).unwrap_or_default()
    }
}
pub(super) struct Windows {
    canvas: Panel,
    tiles: Vec<Bitmap>,
    stage: Option<Stage>,
    screens: Vec<Screen>,
    /// Left and bottom edges of the canvas in global points.
    origin: (f64, f64),
    control: (ControlCue, bool),
    raised: bool,
    pill: Surface,
    panel: Surface,
    pointer: Pointer,
    panel_drag: bool,
    face: FaceKind,
    visible: bool,
    editing: bool,
    editor: Rc<RefCell<Editor>>,
    pub(super) excluded: bool,
    pub(super) events: Vec<UiInput>,
    signal: Arc<Signal>,
    pub(super) wake: Option<Wake>,
}

impl Windows {
    pub(super) fn new(signal: Arc<Signal>) -> Result<Self, OverlayError> {
        let pill = Surface::new(true)?;
        let editor = Rc::new(RefCell::new(Editor::default()));
        unsafe {
            deskdive_input_install(pill.window.0, Rc::as_ptr(&editor).cast(), input_event);
        }
        Ok(Self {
            canvas: Panel::new(true, false)?,
            tiles: vec![],
            stage: None,
            screens: vec![],
            origin: (0., 0.),
            control: Default::default(),
            raised: false,
            pill,
            editor,
            panel: Surface::new(false)?,
            pointer: Pointer::default(),
            panel_drag: false,
            face: FaceKind::Pill,
            visible: false,
            editing: false,
            excluded: capture_capabilities().1,
            events: vec![],
            signal,
            wake: None,
        })
    }
    pub(super) fn fade_end(&self) -> Option<Instant> {
        [self.pill.leaving, self.panel.leaving]
            .into_iter()
            .flatten()
            .min()
    }

    fn finish_fades(&mut self, now: Instant) {
        if self.fade_end().is_none_or(|at| now < at) {
            return;
        }
        for surface in [&mut self.pill, &mut self.panel] {
            if surface.leaving.is_some_and(|at| now >= at) {
                surface.order(false, false);
            }
        }
        self.settle();
    }

    /// Publish the windows that are left, or retire the canvas with the last.
    fn settle(&mut self) {
        if self.visible || self.fade_end().is_some() {
            self.publish();
        } else {
            self.canvas.order(false);
            HUD.lock().unwrap().publish(None);
        }
    }

    pub(super) fn set_control(&mut self, cue: ControlCue, border: bool) {
        self.control = (cue, border);
        self.sync_stage();
        NativeOverlay::mark_status_items(cue != ControlCue::Off);
    }

    fn sync_stage(&mut self) {
        let cue = match self.control {
            (cue, true) if self.visible => cue,
            _ => ControlCue::Off,
        };
        if let Some(stage) = &self.stage {
            unsafe { deskdive_stage_control(stage.0, cue as i32) };
        }
        // The agent's pointer replaces the system cursor, so it has to stay
        // above the menus it opens. A card that asks for a decision goes on top.
        let raised = cue != ControlCue::Off && self.face != FaceKind::Trusted;
        if self.raised != raised {
            self.raised = raised;
            // One above NSPopUpMenuWindowLevel, or back to NSStatusWindowLevel.
            let level = if raised { 102 } else { 25 };
            unsafe { msg!(self.canvas.0, c"setLevel:", (), isize => level) };
            // Changing level also brings the canvas to the front of it.
            for surface in [&self.pill, &self.panel] {
                if !raised && surface.ordered {
                    surface.window.order(true);
                }
            }
        }
    }

    /// Global pixels, as the cue reports them.
    pub(super) fn click(&self, (x, y): (i32, i32)) {
        if let Some(stage) = &self.stage
            && let Some(screen) = self.screens.iter().find(|s| s.pixels.contains(x, y))
        {
            let at = screen.to_point(x, y);
            let local = CGPoint::new(at.x - self.origin.0, self.origin.1 - at.y);
            unsafe { deskdive_stage_click(stage.0, local) };
        }
    }

    fn pointer_on_corner(&self) -> bool {
        self.visible
            && [&self.pill, &self.panel]
                .iter()
                .any(|s| s.ordered && s.ignoring && s.input.is_some())
    }

    fn sync_hover(&mut self, cursor: Option<CGPoint>) {
        let old = (self.pill.ignoring, self.panel.ignoring);
        self.pill.hover(cursor, self.pointer.dragging());
        self.panel.hover(cursor, self.panel_drag);
        if old.0 != self.pill.ignoring {
            if self.pill.ignoring {
                self.events.push(UiInput::Leave);
            } else if let (Some(pt), Some(p)) = (cursor, self.pill.placement) {
                let gx =
                    p.viewport.screen.x + ((pt.x - p.bounds.origin.x) * p.scale).floor() as i32;
                let gy =
                    p.viewport.screen.y + ((pt.y - p.bounds.origin.y) * p.scale).floor() as i32;
                self.events.push(UiInput::Motion(gx, gy));
            }
        }
        if !old.1 && self.panel.ignoring {
            self.events.push(UiInput::PanelHover(None));
        }
        if self.visible && old != (self.pill.ignoring, self.panel.ignoring) {
            self.publish();
        }
    }

    fn canvas(&mut self, f: &Frame) -> Result<(), OverlayError> {
        if f.patches.is_empty() && !f.blank {
            return Ok(());
        }
        if f.rebuild || self.stage.is_none() {
            let mut x = 0f64;
            let mut y = 0f64;
            let mut right = 0f64;
            let mut bottom = 0f64;
            for s in &f.screens {
                let r = s.points;
                x = x.min(r.origin.x);
                y = y.min(r.origin.y);
                right = right.max(r.origin.x + r.size.width);
                bottom = bottom.max(r.origin.y + r.size.height);
            }
            let frame = rect(
                x,
                f.screens[0].points.size.height - bottom,
                right - x,
                bottom - y,
            );
            let stage;
            unsafe {
                let content = msg!(msg!(class(c"NSView"), c"alloc", Id), c"initWithFrame:", Id,
                    CGRect => rect(0., 0., right-x, bottom-y));
                require(msg!(content, c"autorelease", Id), "Canvas view")?;
                stage = Stage(require(
                    deskdive_stage_new(rect(0., 0., right - x, bottom - y), marker()),
                    "Control stage",
                )?);
                for s in &f.screens {
                    deskdive_stage_display(stage.0, local_frame(s, (x, bottom)));
                }
                msg!(content, c"addSubview:", (), Id => stage.0);
                // The old content view goes, and its tiles with it.
                self.tiles.clear();
                self.canvas.place(frame, content, None);
            }
            self.screens.clone_from(&f.screens);
            self.origin = (x, bottom);
            // The old stage goes first, so it cannot undo what the new one hides.
            self.stage = None;
            self.stage = Some(stage);
            self.sync_stage();
        }
        if f.blank {
            for tile in self.tiles.drain(..) {
                unsafe { msg!(tile.view, c"removeFromSuperview", ()) };
            }
        } else if self.tiles.is_empty() {
            self.add_tiles(f.workspace)?;
        }
        for (area, pixels) in &f.patches {
            for tile in &self.tiles {
                tile.upload(*area, pixels)?;
            }
        }
        Ok(())
    }

    /// Clear bitmaps under the stage, one for each display.
    fn add_tiles(&mut self, workspace: Rect) -> Result<(), OverlayError> {
        let Some(stage) = &self.stage else {
            return Ok(());
        };
        let area = Rect {
            x: 0,
            y: 0,
            ..workspace
        };
        let mut tiles = Vec::new();
        for s in &self.screens {
            let crop = Rect {
                x: s.pixels.x - workspace.x,
                y: s.pixels.y - workspace.y,
                ..s.pixels
            };
            if clamp_viewport(crop, area).is_none_or(|(area, _)| area != crop) {
                return Err(OverlayError::Backend("Canvas layout changed".into()));
            }
            tiles.push(Bitmap::new(crop, local_frame(s, self.origin))?);
        }
        for tile in &tiles {
            unsafe {
                let data = msg!(tile.rep, c"bitmapData", *mut u8);
                if data.is_null() {
                    return Err(OverlayError::Backend("NSBitmapImageRep data".into()));
                }
                let bytes = tile.crop.width as usize * tile.crop.height as usize * 4;
                std::ptr::write_bytes(data, 0, bytes);
            }
        }
        unsafe {
            let content = msg!(stage.0, c"superview", Id);
            for tile in &tiles {
                msg!(content, c"addSubview:positioned:relativeTo:", (),
                    Id => tile.view, isize => -1, Id => stage.0); // NSWindowBelow
            }
        }
        self.tiles = tiles;
        Ok(())
    }

    pub(super) fn draw(&mut self, f: Frame) -> Result<(), OverlayError> {
        self.canvas(&f)?;
        let height = f.screens[0].points.size.height;
        // A card that asks for a decision keeps its opaque face.
        self.pill.frosted = f.face == FaceKind::Pill;
        self.pill
            .draw(f.pill.as_ref(), f.pill_bounds, f.dock, height, f.pill_input)?;
        if let (Some(b), Some(placement)) = (f.candidate, self.pill.placement) {
            let (x, y, width, height) = candidate_rect(
                (b.x, b.y, b.width, b.height),
                placement.viewport.crop_offset,
                placement.bounds.size.height,
                placement.scale,
            );
            unsafe { deskdive_input_anchor(self.pill.window.0, rect(x, y, width, height)) };
        }
        self.face = f.face;
        self.sync_stage();
        self.pointer.region = f.pill_input.map(|s| s.rect);
        if let Some((pixels, bounds)) = f.panel {
            self.panel
                .draw(pixels.as_ref(), bounds, f.dock, height, f.panel_input)?;
        } else {
            self.panel.placement = None;
            self.panel.input = None;
            self.panel_drag = false;
        }
        let cursor = crate::desktop::macos::current_pointer();
        self.pill.hover(cursor, self.pointer.dragging());
        self.panel.hover(cursor, self.panel_drag);
        if self.visible {
            if (!self.panel.ordered && self.panel.placement.is_some())
                || (!self.pill.ordered && self.pill.placement.is_some())
            {
                HUD.lock().unwrap().begin_show();
            }
            // A card that asks for a decision is opaque from its first frame.
            // Otherwise a pill that is waking up goes on doing so.
            let fade = f.face != FaceKind::Trusted;
            let kept = self.pill.ordered && self.pill.placement.is_some();
            self.pill.order(true, fade && kept);
            self.panel.order(true, fade);
            // Leaving windows let go of the mouse before they are published.
            self.panel.hover(cursor, self.panel_drag);
            self.publish();
        }
        Ok(())
    }
    fn publish(&self) {
        let corner = self.panel.ordered && self.panel.ignoring && self.panel.bounds().is_some();
        let ids = [
            self.canvas.id(),
            if self.pill.ordered {
                self.pill.window.id()
            } else {
                0
            },
            if self.panel.ordered {
                self.panel.window.id()
            } else {
                0
            },
        ];
        HUD.lock().unwrap().publish(Some(Hud {
            ids,
            ids_complete: valid_hud(ids, self.pill.ordered, self.panel.ordered),
            pill: self.pill.interactive_cg(self.pointer.region),
            trusted_pill: self.face == FaceKind::Trusted
                && self.pill.ordered
                && !self.pill.ignoring,
            // The event tap watches one pass-through surface at a time.
            // While over a clear sheet corner it must wake the main loop
            // on re-entry, even with no visible Pill in tray-only mode.
            pill_surface: if corner {
                self.panel.bounds()
            } else {
                self.pill.bounds()
            },
            pill_ignoring: self.pill.ignoring && !corner,
            panel: self.panel.interactive_cg(self.panel.input.map(|s| s.rect)),
        }));
    }
    /// Without a fade, the windows are on or off the screen when this returns.
    pub(super) fn show(&mut self, visible: bool, fade: bool) {
        let cut = !visible && !fade && self.fade_end().is_some();
        if self.visible == visible && !cut {
            return;
        }
        if visible {
            HUD.lock().unwrap().begin_show();
            self.canvas.order(true);
        }
        self.visible = visible;
        self.pill.order(visible, fade);
        self.panel.order(visible, fade);
        self.sync_stage();
        if visible {
            // Fading out let go of the mouse.
            let cursor = crate::desktop::macos::current_pointer();
            self.pill.hover(cursor, self.pointer.dragging());
            self.panel.hover(cursor, self.panel_drag);
            self.publish();
            if self.editing {
                unsafe {
                    msg!(self.pill.window.0, c"makeKeyWindow", ());
                }
            }
        } else {
            if fade {
                self.pill.hover(None, false);
                self.panel.hover(None, false);
            }
            self.settle();
        }
    }
    fn blur(&mut self, temporary: bool) {
        self.editing = false;
        self.editor.borrow_mut().blur(temporary);
        self.events.retain(|event| {
            !matches!(
                event,
                UiInput::Text(_)
                    | UiInput::Preedit(_)
                    | UiInput::CommitText(_)
                    | UiInput::CancelComposition
                    | UiInput::Backspace
                    | UiInput::Enter
                    | UiInput::Escape
            )
        });
        unsafe {
            deskdive_input_focus(self.pill.window.0, false, !temporary);
        }
    }

    pub(super) fn discard_suspended_input(&mut self) {
        if !self.editing
            && (self.editor.borrow().marked.is_some() || !self.editor.borrow().draft.is_empty())
        {
            self.blur(false);
        }
    }

    pub(super) fn set_editing(
        &mut self,
        editing: bool,
        draft: String,
        marked: Option<ImeEdit>,
    ) -> Result<(), OverlayError> {
        let window = self.pill.window.0;
        if !editing {
            // finish_edit clears editor_draft first. Capture hiding does not.
            self.blur(!draft.is_empty() || marked.is_some());
            if self.visible {
                unsafe { msg!(window, c"resignKeyWindow", ()) };
            }
            return Ok(());
        }
        if self.editor.borrow().marked.is_some() && self.editor.borrow().marked != marked {
            self.blur(false);
        }
        self.editor.borrow_mut().focus(draft, marked);
        sync_document(window, &self.editor.borrow());
        unsafe {
            msg!(window, c"makeKeyWindow", ());
            if msg!(window, c"isKeyWindow", ObjcBool) == NO
                || !deskdive_input_focus(window, true, false)
            {
                self.blur(false);
                msg!(window, c"resignKeyWindow", ());
                return Err(OverlayError::Backend("NSPanel.makeFirstResponder".into()));
            }
        }
        self.editing = true;
        Ok(())
    }

    pub(super) fn poll(&mut self) -> (Vec<UiInput>, usize) {
        let batch = take_inputs(&mut self.events);
        if !self.events.is_empty() {
            self.signal.notify();
        }
        (batch, self.editor.borrow().caret)
    }

    fn handle(&mut self, event: Id) -> bool {
        unsafe {
            if !self.visible {
                return false;
            }
            let target = msg!(event, c"window", Id);
            let panel = target == self.panel.window.0;
            let surface = if panel { &self.panel } else { &self.pill };
            if target != surface.window.0 || !surface.ordered {
                return false;
            }
            let Some(placement) = surface.placement else {
                return false;
            };
            let kind = msg!(event, c"type", usize);
            let input = match kind {
                1 | 2 | 4 | 5 | 6 | 8 | 9 | 22 => {
                    let physical = if matches!(kind, 1 | 2 | 4 | 6 | 22) {
                        let cg = msg!(event, c"CGEvent", CGEventRef);
                        let source = (!cg.is_null()).then(|| {
                            (
                                CGEventGetIntegerValueField(
                                    cg,
                                    EventField::EVENT_SOURCE_UNIX_PROCESS_ID,
                                ),
                                CGEventGetIntegerValueField(cg, EventField::EVENT_SOURCE_USER_DATA),
                            )
                        });
                        crate::overlay::native::appkit_physical_click(source, marker())
                    } else {
                        false
                    };
                    let p = msg!(event, c"locationInWindow", CGPoint);
                    let local = appkit_geometry::local_pixel(
                        p.x,
                        p.y,
                        placement.bounds.size.height,
                        placement.scale,
                    );
                    let ((gx, gy), (lx, ly)) = placement.viewport.coordinates(local);
                    let inside = surface.input.is_some_and(|s| s.contains(lx, ly));
                    if kind == 22 {
                        let delta = msg!(event, c"scrollingDeltaY", f64);
                        if physical && inside && delta != 0. {
                            let rows = -delta.signum() as i32;
                            if panel {
                                self.events.push(UiInput::PanelScroll(rows));
                            } else if self.face == FaceKind::Trusted {
                                self.events.push(UiInput::CardScroll(rows));
                            }
                        }
                        return true;
                    }
                    if panel {
                        match kind {
                            1 if inside
                                && placement.viewport.panel_click(kind, physical, (gx, gy)) =>
                            {
                                self.panel_drag = true;
                                self.events.push(UiInput::PanelClick(lx, ly));
                            }
                            2 | 6 if physical && self.panel_drag => {
                                self.panel_drag = kind != 2;
                                self.events.push(UiInput::PanelDrag(lx, ly, kind == 2));
                            }
                            5 | 8 | 9 => self.events.push(UiInput::PanelHover(
                                (kind != 9 && inside).then_some((lx, ly)),
                            )),
                            _ => {}
                        }
                        return true;
                    }
                    if matches!(kind, 1 | 4) && !inside {
                        return true;
                    }
                    if !self.pointer.accepts(kind, (lx, ly), physical) {
                        return false;
                    }
                    match kind {
                        1 => {
                            let process = msg!(class(c"NSProcessInfo"), c"processInfo", Id);
                            let captured_at = crate::overlay::native::appkit_event_instant(
                                Instant::now(),
                                msg!(process, c"systemUptime", f64),
                                msg!(event, c"timestamp", f64),
                            );
                            self.events.push(UiInput::Press(gx, gy));
                            UiInput::Click(
                                lx,
                                ly,
                                crate::desktop::InputSource::Physical,
                                captured_at,
                            )
                        }
                        2 => UiInput::Release(gx, gy),
                        4 => UiInput::TogglePanel,
                        9 => UiInput::Leave,
                        _ => UiInput::Motion(gx, gy),
                    }
                }
                10 if self.editing && !panel => {
                    let view = msg!(target, c"contentView", Id);
                    msg!(view, c"keyDown:", (), Id => event);
                    return true;
                }
                _ => return false,
            };
            self.events.push(input);
            true
        }
    }
}
impl Drop for Windows {
    fn drop(&mut self) {
        self.blur(false);
        self.show(false, false);
        // The tray outlives the HUD in a resident process.
        NativeOverlay::mark_status_items(false);
    }
}
