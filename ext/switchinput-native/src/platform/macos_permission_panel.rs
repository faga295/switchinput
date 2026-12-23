use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::ptr;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, sel};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSApplication, NSBackingStoreType,
    NSColor, NSCursor, NSDragOperation, NSDraggingContext, NSDraggingItem,
    NSDraggingSession, NSDraggingSource, NSEvent, NSFloatingWindowLevel, NSFont, NSImage,
    NSImageView, NSPanel, NSResponder, NSRunningApplication, NSScreen,
    NSTextField, NSView, NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
};
use objc2_core_graphics::{
    CGMutablePath, CGPath, CGWindowListCopyWindowInfo, CGWindowListOption,
};
use objc2_foundation::{
    NSArray, NSBundle, NSDictionary, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize,
    NSString, NSTimer, NSURL,
};
use objc2_quartz_core::{
    CAAnimation, CAAnimationGroup, CAKeyframeAnimation, CAMediaTiming, CAMediaTimingFunction,
    CAShapeLayer, kCALineCapRound, kCALineJoinRound, kCAMediaTimingFunctionEaseInEaseOut,
};

use crate::model::PermissionStatus;

use super::macos::run_on_main_async;

const SYSTEM_SETTINGS_BUNDLE_ID: &str = "com.apple.systempreferences";
const PANEL_WIDTH: f64 = 340.0;
const PANEL_HEIGHT: f64 = 84.0;
const SETTINGS_GAP_PT: f64 = 10.0;
const SCREEN_EDGE_MARGIN_PT: f64 = 12.0;
const ENTRANCE_SLIDE_OFFSET_PT: f64 = 18.0;
const SETTINGS_TRACK_INTERVAL_SECS: f64 = 0.25;
const SETTINGS_CLOSED_GRACE_TICKS: u8 = 2;
const DRAG_THRESHOLD_PT: f64 = 3.0;
const GHOST_ANIMATION_KEY: &str = "switchinput.dragUpGhost";
const CHEVRON_ANIMATION_KEY: &str = "switchinput.dragUpChevron";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionGuideKind {
    InputMonitoring,
    Accessibility,
}

pub(crate) fn resolve_app_bundle_path(
    bundle_path: &Path,
    executable_path: Option<&Path>,
) -> Option<PathBuf> {
    if is_app_bundle_path(bundle_path) {
        return Some(bundle_path.to_path_buf());
    }
    executable_path.and_then(|exe_path| {
        exe_path
            .ancestors()
            .find(|ancestor| is_app_bundle_path(ancestor))
            .map(Path::to_path_buf)
    })
}

fn is_app_bundle_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
}

pub(crate) fn current_app_bundle_path() -> Option<PathBuf> {
    let bundle_path = PathBuf::from(NSBundle::mainBundle().bundlePath().to_string());
    let executable_path = std::env::current_exe().ok();
    resolve_app_bundle_path(&bundle_path, executable_path.as_deref())
}

pub(crate) fn permission_flags_should_close(
    active_kind: PermissionGuideKind,
    input_monitoring_granted: bool,
    accessibility_granted: bool,
) -> bool {
    if input_monitoring_granted && accessibility_granted {
        return true;
    }
    match active_kind {
        PermissionGuideKind::InputMonitoring => input_monitoring_granted,
        PermissionGuideKind::Accessibility => accessibility_granted,
    }
}

pub(crate) fn permission_panel_should_close(
    active_kind: PermissionGuideKind,
    permission: &PermissionStatus,
) -> bool {
    permission_flags_should_close(
        active_kind,
        permission.input_monitoring_granted,
        permission.accessibility_granted,
    )
}

fn point_in_rect(point: NSPoint, rect: NSRect) -> bool {
    point.x >= rect.origin.x
        && point.x <= rect.origin.x + rect.size.width
        && point.y >= rect.origin.y
        && point.y <= rect.origin.y + rect.size.height
}

pub(crate) fn should_close_after_drag_drop(
    active_kind: PermissionGuideKind,
    operation: NSDragOperation,
    mouse_location: NSPoint,
    windows_front_to_back: &[(bool, NSRect)],
) -> bool {
    if active_kind != PermissionGuideKind::InputMonitoring {
        return false;
    }
    if operation == NSDragOperation::None {
        return false;
    }
    windows_front_to_back
        .iter()
        .find(|(_, rect)| point_in_rect(mouse_location, *rect))
        .is_some_and(|(is_settings, _)| *is_settings)
}

pub(crate) fn update_settings_visibility_should_close(
    seen_settings: &mut bool,
    missing_ticks: &mut u8,
    settings_visible: bool,
    is_dragging: bool,
) -> bool {
    if settings_visible {
        *seen_settings = true;
        *missing_ticks = 0;
        return false;
    }
    if !*seen_settings || is_dragging {
        return false;
    }
    *missing_ticks = missing_ticks.saturating_add(1);
    *missing_ticks >= SETTINGS_CLOSED_GRACE_TICKS
}

fn copy_for_kind(kind: PermissionGuideKind) -> (&'static str, &'static str) {
    match kind {
        PermissionGuideKind::InputMonitoring => (
            "Input Monitoring",
            "Drag up into Input Monitoring",
        ),
        PermissionGuideKind::Accessibility => (
            "Accessibility",
            "Drag up into Accessibility",
        ),
    }
}

pub(crate) fn cg_rect_to_appkit_rect(
    cg_x: f64,
    cg_y: f64,
    cg_w: f64,
    cg_h: f64,
    primary_screen_height: f64,
) -> NSRect {
    NSRect::new(
        NSPoint::new(cg_x, primary_screen_height - (cg_y + cg_h)),
        NSSize::new(cg_w, cg_h),
    )
}

pub(crate) fn compute_panel_origin_below_settings(
    settings_frame_appkit: Option<NSRect>,
    visible_frame: NSRect,
    panel_size: NSSize,
) -> NSPoint {
    let min_x = visible_frame.origin.x + SCREEN_EDGE_MARGIN_PT;
    let max_x = (visible_frame.origin.x + visible_frame.size.width
        - panel_size.width
        - SCREEN_EDGE_MARGIN_PT)
        .max(min_x);
    let min_y = visible_frame.origin.y + SCREEN_EDGE_MARGIN_PT;
    let max_y = (visible_frame.origin.y + visible_frame.size.height
        - panel_size.height
        - SCREEN_EDGE_MARGIN_PT)
        .max(min_y);

    match settings_frame_appkit {
        Some(settings) => {
            let centered_x = settings.origin.x + (settings.size.width - panel_size.width) / 2.0;
            let below_y = settings.origin.y - panel_size.height - SETTINGS_GAP_PT;
            NSPoint::new(
                centered_x.clamp(min_x, max_x),
                below_y.clamp(min_y, max_y),
            )
        }
        None => {
            let centered_x =
                visible_frame.origin.x + (visible_frame.size.width - panel_size.width) / 2.0;
            let available_h = (visible_frame.size.height - panel_size.height).max(0.0);
            let lower_y = visible_frame.origin.y + (available_h * 0.16).max(SCREEN_EDGE_MARGIN_PT);
            NSPoint::new(
                centered_x.clamp(min_x, max_x),
                lower_y.clamp(min_y, max_y),
            )
        }
    }
}

fn collect_layer0_windows_front_to_back(mtm: MainThreadMarker) -> Vec<(bool, NSRect)> {
    let bundle_id = NSString::from_str(SYSTEM_SETTINGS_BUNDLE_ID);
    let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(&bundle_id);
    if apps.is_empty() {
        return Vec::new();
    }
    let pids: Vec<i32> = apps.iter().map(|app| app.processIdentifier()).collect();

    let screens = NSScreen::screens(mtm);
    if screens.is_empty() {
        return Vec::new();
    }
    let primary_screen_height = screens.objectAtIndex(0).frame().size.height;

    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(cf_list) = CGWindowListCopyWindowInfo(options, 0) else {
        return Vec::new();
    };
    let ns_list: &NSArray<NSDictionary<NSString, AnyObject>> = unsafe {
        &*(&*cf_list as *const _ as *const NSArray<NSDictionary<NSString, AnyObject>>)
    };

    let key_pid = NSString::from_str("kCGWindowOwnerPID");
    let key_layer = NSString::from_str("kCGWindowLayer");
    let key_alpha = NSString::from_str("kCGWindowAlpha");
    let key_bounds = NSString::from_str("kCGWindowBounds");
    let key_x = NSString::from_str("X");
    let key_y = NSString::from_str("Y");
    let key_w = NSString::from_str("Width");
    let key_h = NSString::from_str("Height");

    let mut windows = Vec::new();
    for dict in ns_list.iter() {
        let layer = dict
            .objectForKey(&key_layer)
            .and_then(|obj| obj.downcast_ref::<NSNumber>().map(|num| num.intValue()))
            .unwrap_or(-1);
        if layer != 0 {
            continue;
        }
        let alpha = dict
            .objectForKey(&key_alpha)
            .and_then(|obj| obj.downcast_ref::<NSNumber>().map(|num| num.doubleValue()))
            .unwrap_or(1.0);
        if alpha <= 0.0 {
            continue;
        }

        let Some(pid_obj) = dict.objectForKey(&key_pid) else {
            continue;
        };
        let Some(pid_num) = pid_obj.downcast_ref::<NSNumber>() else {
            continue;
        };
        let is_settings = pids.contains(&pid_num.intValue());

        let Some(bounds_obj) = dict.objectForKey(&key_bounds) else {
            continue;
        };
        let Some(bounds_any) = bounds_obj.downcast_ref::<NSDictionary>() else {
            continue;
        };
        let bounds: &NSDictionary<NSString, AnyObject> = unsafe {
            &*(bounds_any as *const NSDictionary as *const NSDictionary<NSString, AnyObject>)
        };
        let (Some(x), Some(y), Some(w), Some(h)) = (
            bounds
                .objectForKey(&key_x)
                .and_then(|v| v.downcast_ref::<NSNumber>().map(|n| n.doubleValue())),
            bounds
                .objectForKey(&key_y)
                .and_then(|v| v.downcast_ref::<NSNumber>().map(|n| n.doubleValue())),
            bounds
                .objectForKey(&key_w)
                .and_then(|v| v.downcast_ref::<NSNumber>().map(|n| n.doubleValue())),
            bounds
                .objectForKey(&key_h)
                .and_then(|v| v.downcast_ref::<NSNumber>().map(|n| n.doubleValue())),
        ) else {
            continue;
        };
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        windows.push((
            is_settings,
            cg_rect_to_appkit_rect(x, y, w, h, primary_screen_height),
        ));
    }

    windows
}

fn find_system_settings_window_rect(mtm: MainThreadMarker) -> Option<NSRect> {
    collect_layer0_windows_front_to_back(mtm)
        .into_iter()
        .find(|(is_settings, rect)| {
            *is_settings && rect.size.width >= 300.0 && rect.size.height >= 300.0
        })
        .map(|(_, rect)| rect)
}

fn visible_frame_for_rect(mtm: MainThreadMarker, settings_rect: Option<NSRect>) -> Option<NSRect> {
    if let Some(rect) = settings_rect {
        let center_x = rect.origin.x + rect.size.width / 2.0;
        let center_y = rect.origin.y + rect.size.height / 2.0;
        for screen in NSScreen::screens(mtm).iter() {
            let frame = screen.frame();
            if center_x >= frame.origin.x
                && center_x <= frame.origin.x + frame.size.width
                && center_y >= frame.origin.y
                && center_y <= frame.origin.y + frame.size.height
            {
                return Some(screen.visibleFrame());
            }
        }
    }
    NSScreen::mainScreen(mtm).map(|screen| screen.visibleFrame())
}

fn ns_number_array(values: &[f64]) -> Retained<NSArray<NSNumber>> {
    let items: Vec<Retained<NSNumber>> = values
        .iter()
        .map(|value| NSNumber::numberWithDouble(*value))
        .collect();
    NSArray::from_retained_slice(&items)
}

fn as_untyped_array(array: &NSArray<NSNumber>) -> &NSArray {
    unsafe { &*(array as *const NSArray<NSNumber>).cast::<NSArray>() }
}

fn make_dashed_border_layer(bounds: NSRect) -> Retained<CAShapeLayer> {
    let layer = CAShapeLayer::layer();
    let inset = 1.0;
    let cg_rect = NSRect::new(
        NSPoint::new(inset, inset),
        NSSize::new(
            (bounds.size.width - inset * 2.0).max(0.0),
            (bounds.size.height - inset * 2.0).max(0.0),
        ),
    );
    let path = unsafe { CGPath::with_rounded_rect(cg_rect, 11.0, 11.0, ptr::null()) };
    layer.setPath(Some(&path));
    layer.setFillColor(None);
    let accent = NSColor::controlAccentColor()
        .colorWithAlphaComponent(0.45)
        .CGColor();
    layer.setStrokeColor(Some(&accent));
    layer.setLineWidth(1.25);
    let dash = ns_number_array(&[5.0, 4.0]);
    layer.setLineDashPattern(Some(&dash));
    layer
}

fn make_chevron_layer(center_x: f64, base_y: f64) -> Retained<CAShapeLayer> {
    let layer = CAShapeLayer::layer();
    let path = CGMutablePath::new();
    let half_w = 6.5;
    let height = 5.0;
    unsafe {
        CGMutablePath::move_to_point(Some(&path), ptr::null(), center_x - half_w, base_y);
        CGMutablePath::add_line_to_point(Some(&path), ptr::null(), center_x, base_y + height);
        CGMutablePath::add_line_to_point(Some(&path), ptr::null(), center_x + half_w, base_y);
    }
    layer.setPath(Some(path.as_ref()));
    layer.setFillColor(None);
    let stroke = NSColor::controlAccentColor().CGColor();
    layer.setStrokeColor(Some(&stroke));
    layer.setLineWidth(2.0);
    layer.setLineCap(unsafe { kCALineCapRound });
    layer.setLineJoin(unsafe { kCALineJoinRound });
    layer.setOpacity(0.2);
    layer
}

fn install_chevron_wave_animation(layer: &CAShapeLayer, phase_index: usize) {
    let key = NSString::from_str(CHEVRON_ANIMATION_KEY);
    layer.removeAnimationForKey(&key);

    let anim = CAKeyframeAnimation::animationWithKeyPath(Some(&NSString::from_str("opacity")));
    let (values, times): (&[f64], &[f64]) = match phase_index {
        0 => (&[0.18, 0.95, 0.18, 0.18], &[0.0, 0.22, 0.46, 1.0]),
        1 => (&[0.18, 0.18, 0.95, 0.18, 0.18], &[0.0, 0.16, 0.38, 0.62, 1.0]),
        _ => (&[0.18, 0.18, 0.95, 0.18, 0.18], &[0.0, 0.32, 0.54, 0.78, 1.0]),
    };
    let val_arr = ns_number_array(values);
    let time_arr = ns_number_array(times);
    unsafe {
        anim.setValues(Some(as_untyped_array(&val_arr)));
    }
    anim.setKeyTimes(Some(&time_arr));
    anim.setDuration(1.85);
    anim.setRepeatCount(f32::INFINITY);
    anim.setRemovedOnCompletion(false);
    let timing =
        CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseInEaseOut });
    anim.setTimingFunction(Some(&timing));
    layer.addAnimation_forKey(&anim, Some(&key));
}

fn install_ghost_drag_up_animation(ghost_view: &NSImageView) {
    let Some(layer) = ghost_view.layer() else {
        return;
    };
    let key = NSString::from_str(GHOST_ANIMATION_KEY);
    layer.removeAnimationForKey(&key);

    let translate_y =
        CAKeyframeAnimation::animationWithKeyPath(Some(&NSString::from_str("transform.translation.y")));
    let ty_values = ns_number_array(&[0.0, 0.0, 24.0, 26.0, 26.0]);
    let ty_times = ns_number_array(&[0.0, 0.14, 0.70, 0.84, 1.0]);
    unsafe {
        translate_y.setValues(Some(as_untyped_array(&ty_values)));
    }
    translate_y.setKeyTimes(Some(&ty_times));

    let opacity = CAKeyframeAnimation::animationWithKeyPath(Some(&NSString::from_str("opacity")));
    let op_values = ns_number_array(&[0.0, 0.86, 0.82, 0.0, 0.0]);
    let op_times = ns_number_array(&[0.0, 0.16, 0.66, 0.84, 1.0]);
    unsafe {
        opacity.setValues(Some(as_untyped_array(&op_values)));
    }
    opacity.setKeyTimes(Some(&op_times));

    let group = CAAnimationGroup::animation();
    let anims: Retained<NSArray<CAAnimation>> = {
        let ty_ref: &CAAnimation = &translate_y;
        let op_ref: &CAAnimation = &opacity;
        NSArray::from_slice(&[ty_ref, op_ref])
    };
    group.setAnimations(Some(&anims));
    group.setDuration(1.85);
    group.setRepeatCount(f32::INFINITY);
    group.setRemovedOnCompletion(false);
    let timing =
        CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseInEaseOut });
    group.setTimingFunction(Some(&timing));
    layer.addAnimation_forKey(&group, Some(&key));
}

struct DragSourceIvars {
    bundle_url: RefCell<Option<Retained<NSURL>>>,
    drag_image: RefCell<Option<Retained<NSImage>>>,
    ghost_icon_view: RefCell<Option<Retained<NSImageView>>>,
    mouse_down_point: Cell<Option<NSPoint>>,
    dragging_started: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DragSourceIvars]
    #[name = "SwitchInputDragSourceView"]
    struct SwitchInputDragSourceView;

    unsafe impl NSObjectProtocol for SwitchInputDragSourceView {}

    unsafe impl NSDraggingSource for SwitchInputDragSourceView {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn dragging_session_source_operation_mask(
            &self,
            _session: &NSDraggingSession,
            _context: NSDraggingContext,
        ) -> NSDragOperation {
            NSDragOperation::Copy | NSDragOperation::Link | NSDragOperation::Generic
        }

        #[unsafe(method(ignoreModifierKeysForDraggingSession:))]
        fn ignore_modifier_keys_for_dragging_session(&self, _session: &NSDraggingSession) -> bool {
            true
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn dragging_session_ended(
            &self,
            _session: &NSDraggingSession,
            _screen_point: NSPoint,
            operation: NSDragOperation,
        ) {
            self.ivars().mouse_down_point.set(None);
            self.ivars().dragging_started.set(false);
            self.sync_ghost_visibility();
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let active_kind = PANEL_STATE.with(|slot| {
                slot.try_borrow().ok().and_then(|guard| {
                    guard
                        .as_ref()
                        .filter(|controller| controller.panel.isVisible())
                        .map(|controller| controller.active_kind)
                })
            });
            let Some(active_kind) = active_kind else {
                return;
            };
            let windows = collect_layer0_windows_front_to_back(mtm);
            let mouse_location = NSEvent::mouseLocation();
            if should_close_after_drag_drop(active_kind, operation, mouse_location, &windows) {
                PANEL_STATE.with(|slot| {
                    if let Ok(mut guard) = slot.try_borrow_mut()
                        && let Some(controller) = guard.as_mut()
                        && controller.panel.isVisible()
                    {
                        controller.close();
                    }
                });
            }
        }
    }

    impl SwitchInputDragSourceView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            if self.ivars().bundle_url.borrow().is_some() {
                self.addCursorRect_cursor(self.bounds(), &NSCursor::openHandCursor());
            }
        }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> *mut NSView {
            let frame = self.frame();
            let inside_x = point.x >= frame.origin.x && point.x <= frame.origin.x + frame.size.width;
            let inside_y = point.y >= frame.origin.y && point.y <= frame.origin.y + frame.size.height;
            if inside_x && inside_y {
                (self as *const Self as *mut Self).cast::<NSView>()
            } else {
                ptr::null_mut()
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.ivars()
                .mouse_down_point
                .set(Some(event.locationInWindow()));
            self.ivars().dragging_started.set(false);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            if self.ivars().dragging_started.get() {
                return;
            }
            let current_point = event.locationInWindow();
            if let Some(down_point) = self.ivars().mouse_down_point.get() {
                let delta_x = current_point.x - down_point.x;
                let delta_y = current_point.y - down_point.y;
                if delta_x.hypot(delta_y) < DRAG_THRESHOLD_PT {
                    return;
                }
            }
            let bundle_url = self.ivars().bundle_url.borrow().clone();
            let Some(bundle_url) = bundle_url else {
                return;
            };
            let item = NSDraggingItem::initWithPasteboardWriter(
                NSDraggingItem::alloc(),
                ProtocolObject::from_ref(&*bundle_url),
            );
            let local_point = self.convertPoint_fromView(current_point, None);
            let icon_size = 64.0;
            let drag_frame = NSRect::new(
                NSPoint::new(
                    local_point.x - icon_size / 2.0,
                    local_point.y - icon_size / 2.0,
                ),
                NSSize::new(icon_size, icon_size),
            );
            let drag_image = self.ivars().drag_image.borrow().clone();
            let image_contents: Option<&AnyObject> = drag_image
                .as_deref()
                .map(|image| unsafe { &*(image as *const NSImage).cast::<AnyObject>() });
            unsafe {
                item.setDraggingFrame_contents(drag_frame, image_contents);
            }
            let items = NSArray::from_slice(&[&*item]);
            let _session = self.beginDraggingSessionWithItems_event_source(
                &items,
                event,
                ProtocolObject::from_ref(self),
            );
            self.ivars().dragging_started.set(true);
            if let Some(ghost) = self.ivars().ghost_icon_view.borrow().as_ref() {
                ghost.setHidden(true);
            }
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            self.ivars().mouse_down_point.set(None);
            self.ivars().dragging_started.set(false);
            self.sync_ghost_visibility();
        }
    }
);

impl SwitchInputDragSourceView {
    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        bundle_url: Option<Retained<NSURL>>,
        drag_image: Option<Retained<NSImage>>,
    ) -> Retained<Self> {
        let allocated = Self::alloc(mtm).set_ivars(DragSourceIvars {
            bundle_url: RefCell::new(bundle_url),
            drag_image: RefCell::new(drag_image),
            ghost_icon_view: RefCell::new(None),
            mouse_down_point: Cell::new(None),
            dragging_started: Cell::new(false),
        });
        unsafe { objc2::msg_send![super(allocated), initWithFrame: frame] }
    }

    fn set_ghost_icon_view(&self, ghost: Retained<NSImageView>) {
        *self.ivars().ghost_icon_view.borrow_mut() = Some(ghost);
    }

    fn is_dragging(&self) -> bool {
        self.ivars().dragging_started.get()
    }

    fn sync_ghost_visibility(&self) {
        let show_ghost =
            self.ivars().bundle_url.borrow().is_some() && !self.ivars().dragging_started.get();
        if let Some(ghost) = self.ivars().ghost_icon_view.borrow().as_ref() {
            ghost.setHidden(!show_ghost);
            if show_ghost {
                install_ghost_drag_up_animation(ghost);
            }
        }
    }

    fn update_target(
        &self,
        bundle_url: Option<Retained<NSURL>>,
        drag_image: Option<Retained<NSImage>>,
    ) {
        *self.ivars().bundle_url.borrow_mut() = bundle_url;
        *self.ivars().drag_image.borrow_mut() = drag_image;
        self.sync_ghost_visibility();
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
        }
    }
}

struct PanelActionIvars;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PanelActionIvars]
    #[name = "SwitchInputPanelActionTarget"]
    struct SwitchInputPanelActionTarget;

    unsafe impl NSObjectProtocol for SwitchInputPanelActionTarget {}

    impl SwitchInputPanelActionTarget {
        #[unsafe(method(trackSettingsTimerFired:))]
        fn track_settings_timer_fired(&self, _timer: Option<&NSTimer>) {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            PANEL_STATE.with(|slot| {
                let Ok(mut guard) = slot.try_borrow_mut() else {
                    return;
                };
                if let Some(controller) = guard.as_mut() {
                    if !controller.panel.isVisible() {
                        controller.stop_tracking_timer();
                        return;
                    }
                    let (input_monitoring_granted, accessibility_granted) =
                        super::macos::current_permission_flags();
                    if permission_flags_should_close(
                        controller.active_kind,
                        input_monitoring_granted,
                        accessibility_granted,
                    ) {
                        controller.close();
                        return;
                    }
                    let settings_rect = find_system_settings_window_rect(mtm);
                    if update_settings_visibility_should_close(
                        &mut controller.seen_settings_window,
                        &mut controller.missing_settings_ticks,
                        settings_rect.is_some(),
                        controller.drag_card.is_dragging(),
                    ) {
                        controller.close();
                        return;
                    }
                    controller.reposition_below_settings(mtm, settings_rect, true);
                }
            });
        }
    }
);

impl SwitchInputPanelActionTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let allocated = Self::alloc(mtm).set_ivars(PanelActionIvars);
        unsafe { objc2::msg_send![super(allocated), init] }
    }
}

struct PermissionPanelController {
    panel: Retained<NSPanel>,
    drag_card: Retained<SwitchInputDragSourceView>,
    drag_icon_view: Retained<NSImageView>,
    ghost_icon_view: Retained<NSImageView>,
    chevron_layers: Vec<Retained<CAShapeLayer>>,
    drag_name_label: Retained<NSTextField>,
    drag_hint_label: Retained<NSTextField>,
    action_target: Retained<SwitchInputPanelActionTarget>,
    tracking_timer: Option<Retained<NSTimer>>,
    last_auto_origin: Option<NSPoint>,
    user_repositioned: bool,
    seen_settings_window: bool,
    missing_settings_ticks: u8,
    active_kind: PermissionGuideKind,
}

impl PermissionPanelController {
    fn new(mtm: MainThreadMarker, kind: PermissionGuideKind) -> Self {
        let content_rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(PANEL_WIDTH, PANEL_HEIGHT),
        );
        let style_mask = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::UtilityWindow;
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            content_rect,
            style_mask,
            NSBackingStoreType::Buffered,
            false,
        );
        panel.setFloatingPanel(true);
        panel.setLevel(NSFloatingWindowLevel);
        panel.setHidesOnDeactivate(false);
        unsafe {
            panel.setReleasedWhenClosed(false);
        }
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::MoveToActiveSpace
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );

        let content_view = NSView::initWithFrame(NSView::alloc(mtm), content_rect);
        let padding = 10.0;
        let card_width = PANEL_WIDTH - padding * 2.0;
        let card_height = PANEL_HEIGHT - padding * 2.0;
        let card_rect = NSRect::new(
            NSPoint::new(padding, padding),
            NSSize::new(card_width, card_height),
        );
        let drag_card = SwitchInputDragSourceView::new(mtm, card_rect, None, None);
        drag_card.setWantsLayer(true);
        let mut chevron_layers = Vec::with_capacity(3);
        if let Some(layer) = drag_card.layer() {
            layer.setCornerRadius(12.0);
            let bg_color = NSColor::controlBackgroundColor().CGColor();
            layer.setBackgroundColor(Some(&bg_color));
            let border = make_dashed_border_layer(drag_card.bounds());
            layer.addSublayer(&border);
            let chevron_x = card_width - 26.0;
            for (index, base_y) in [17.0, 28.0, 39.0].iter().enumerate() {
                let chevron = make_chevron_layer(chevron_x, *base_y);
                layer.addSublayer(&chevron);
                install_chevron_wave_animation(&chevron, index);
                chevron_layers.push(chevron);
            }
        }

        let icon_size = 42.0;
        let fallback_icon =
            NSImage::initWithSize(NSImage::alloc(), NSSize::new(icon_size, icon_size));
        let drag_icon_view = NSImageView::imageViewWithImage(&fallback_icon, mtm);
        drag_icon_view.setFrame(NSRect::new(
            NSPoint::new(14.0, (card_height - icon_size) / 2.0),
            NSSize::new(icon_size, icon_size),
        ));
        drag_card.addSubview(&drag_icon_view);

        let ghost_size = 38.0;
        let ghost_icon_view = NSImageView::imageViewWithImage(&fallback_icon, mtm);
        ghost_icon_view.setFrame(NSRect::new(
            NSPoint::new(16.0, (card_height - ghost_size) / 2.0),
            NSSize::new(ghost_size, ghost_size),
        ));
        ghost_icon_view.setWantsLayer(true);
        if let Some(ghost_layer) = ghost_icon_view.layer() {
            ghost_layer.setOpacity(0.0);
            ghost_layer.setShadowOpacity(0.28);
            ghost_layer.setShadowRadius(6.0);
        }
        drag_card.addSubview(&ghost_icon_view);
        drag_card.set_ghost_icon_view(ghost_icon_view.clone());

        let text_x = 68.0;
        let text_width = card_width - text_x - 48.0;
        let drag_name_label = NSTextField::labelWithString(&NSString::from_str("SwitchInput.app"), mtm);
        drag_name_label.setFrame(NSRect::new(
            NSPoint::new(text_x, 33.0),
            NSSize::new(text_width, 18.0),
        ));
        drag_name_label.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
        drag_name_label.setTextColor(Some(&NSColor::labelColor()));
        drag_card.addSubview(&drag_name_label);

        let drag_hint_label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        drag_hint_label.setFrame(NSRect::new(
            NSPoint::new(text_x, 13.0),
            NSSize::new(text_width, 16.0),
        ));
        drag_hint_label.setFont(Some(&NSFont::systemFontOfSize(11.5)));
        drag_hint_label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        drag_card.addSubview(&drag_hint_label);

        content_view.addSubview(&drag_card);

        let action_target = SwitchInputPanelActionTarget::new(mtm);
        panel.setContentView(Some(&content_view));

        let mut controller = Self {
            panel,
            drag_card,
            drag_icon_view,
            ghost_icon_view,
            chevron_layers,
            drag_name_label,
            drag_hint_label,
            action_target,
            tracking_timer: None,
            last_auto_origin: None,
            user_repositioned: false,
            seen_settings_window: false,
            missing_settings_ticks: 0,
            active_kind: kind,
        };
        controller.configure_for_kind(mtm, kind);
        controller
    }

    fn configure_for_kind(&mut self, mtm: MainThreadMarker, kind: PermissionGuideKind) {
        self.active_kind = kind;

        let (title, hint) = copy_for_kind(kind);
        self.panel.setTitle(&NSString::from_str(title));
        self.drag_hint_label.setStringValue(&NSString::from_str(hint));

        let bundle_path = current_app_bundle_path();
        let bundle_url = bundle_path.as_ref().map(|path| {
            let path_str = NSString::from_str(&path.to_string_lossy());
            NSURL::fileURLWithPath(&path_str)
        });
        let icon_image = bundle_path
            .as_ref()
            .map(|path| {
                let path_str = NSString::from_str(&path.to_string_lossy());
                let image = NSWorkspace::sharedWorkspace().iconForFile(&path_str);
                image.setSize(NSSize::new(64.0, 64.0));
                image
            })
            .or_else(|| {
                let app = NSApplication::sharedApplication(mtm);
                let image = app.applicationIconImage()?;
                image.setSize(NSSize::new(64.0, 64.0));
                Some(image)
            });

        if let Some(image) = icon_image.as_ref() {
            self.drag_icon_view.setImage(Some(image));
            self.ghost_icon_view.setImage(Some(image));
        }
        let app_label = bundle_path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "SwitchInput.app".to_owned());
        self.drag_name_label
            .setStringValue(&NSString::from_str(&app_label));

        self.drag_card.update_target(bundle_url, icon_image);
        for (index, chevron) in self.chevron_layers.iter().enumerate() {
            install_chevron_wave_animation(chevron, index);
        }
    }

    fn target_origin_for_settings(
        &self,
        mtm: MainThreadMarker,
        settings_rect: Option<NSRect>,
    ) -> Option<NSPoint> {
        let visible_frame = visible_frame_for_rect(mtm, settings_rect)?;
        let panel_size = self.panel.frame().size;
        Some(compute_panel_origin_below_settings(
            settings_rect,
            visible_frame,
            panel_size,
        ))
    }

    fn reposition_below_settings(
        &mut self,
        mtm: MainThreadMarker,
        settings_rect: Option<NSRect>,
        animate: bool,
    ) {
        if self.user_repositioned
            || self.drag_card.is_dragging()
            || (self.seen_settings_window && settings_rect.is_none())
        {
            return;
        }
        let current_frame = self.panel.frame();
        if let Some(last_origin) = self.last_auto_origin {
            let moved_x = (current_frame.origin.x - last_origin.x).abs();
            let moved_y = (current_frame.origin.y - last_origin.y).abs();
            if moved_x > 4.0 || moved_y > 4.0 {
                self.user_repositioned = true;
                return;
            }
        }
        let Some(target_origin) = self.target_origin_for_settings(mtm, settings_rect) else {
            return;
        };
        if (current_frame.origin.x - target_origin.x).abs() <= 1.0
            && (current_frame.origin.y - target_origin.y).abs() <= 1.0
        {
            self.last_auto_origin = Some(target_origin);
            return;
        }
        let target_frame = NSRect::new(target_origin, current_frame.size);
        self.last_auto_origin = Some(target_origin);
        self.panel.setFrame_display_animate(target_frame, true, animate);
    }

    fn start_tracking_timer(&mut self) {
        self.stop_tracking_timer();
        let target_obj: &AnyObject =
            unsafe { &*(Retained::as_ptr(&self.action_target).cast::<AnyObject>()) };
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                SETTINGS_TRACK_INTERVAL_SECS,
                target_obj,
                sel!(trackSettingsTimerFired:),
                None,
                true,
            )
        };
        self.tracking_timer = Some(timer);
    }

    fn stop_tracking_timer(&mut self) {
        if let Some(timer) = self.tracking_timer.take() {
            timer.invalidate();
        }
    }

    fn show(&mut self, mtm: MainThreadMarker) {
        self.user_repositioned = false;
        self.last_auto_origin = None;
        self.missing_settings_ticks = 0;
        let settings_rect = find_system_settings_window_rect(mtm);
        self.seen_settings_window = settings_rect.is_some();
        let was_visible = self.panel.isVisible();
        let frame_size = self.panel.frame().size;
        if let Some(target_origin) = self.target_origin_for_settings(mtm, settings_rect) {
            let target_frame = NSRect::new(target_origin, frame_size);
            self.last_auto_origin = Some(target_origin);
            if was_visible {
                self.panel.setFrame_display_animate(target_frame, true, true);
                self.panel.orderFrontRegardless();
            } else {
                let start_frame = NSRect::new(
                    NSPoint::new(target_origin.x, target_origin.y - ENTRANCE_SLIDE_OFFSET_PT),
                    frame_size,
                );
                self.panel.setFrame_display(start_frame, false);
                self.panel.setAlphaValue(0.0);
                self.panel.orderFrontRegardless();
                NSAnimationContext::beginGrouping();
                let context = NSAnimationContext::currentContext();
                context.setDuration(0.24);
                let timing = CAMediaTimingFunction::functionWithName(unsafe {
                    kCAMediaTimingFunctionEaseInEaseOut
                });
                context.setTimingFunction(Some(&timing));
                let animator = self.panel.animator();
                animator.setFrame_display(target_frame, true);
                animator.setAlphaValue(1.0);
                NSAnimationContext::endGrouping();
            }
        } else {
            self.panel.center();
            self.panel.setAlphaValue(1.0);
            self.panel.orderFrontRegardless();
        }
        self.drag_card.sync_ghost_visibility();
        self.start_tracking_timer();
    }

    fn close(&mut self) {
        self.stop_tracking_timer();
        self.seen_settings_window = false;
        self.missing_settings_ticks = 0;
        self.panel.orderOut(None);
    }
}

impl Drop for PermissionPanelController {
    fn drop(&mut self) {
        self.stop_tracking_timer();
    }
}

thread_local! {
    static PANEL_STATE: RefCell<Option<PermissionPanelController>> = const { RefCell::new(None) };
}

pub(crate) fn show_permission_panel(kind: PermissionGuideKind) {
    run_on_main_async(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        PANEL_STATE.with(|slot| {
            let mut guard = slot.borrow_mut();
            match guard.as_mut() {
                Some(controller) => {
                    controller.configure_for_kind(mtm, kind);
                    controller.show(mtm);
                }
                None => {
                    let mut controller = PermissionPanelController::new(mtm, kind);
                    controller.show(mtm);
                    *guard = Some(controller);
                }
            }
        });
    });
}

pub(crate) fn close_permission_panel() {
    run_on_main_async(|| {
        if MainThreadMarker::new().is_none() {
            return;
        }
        PANEL_STATE.with(|slot| {
            if let Some(controller) = slot.borrow_mut().as_mut() {
                controller.close();
            }
        });
    });
}

pub(crate) fn sync_permission_panel_state(permission: &PermissionStatus) {
    let permission_snapshot = permission.clone();
    run_on_main_async(move || {
        if MainThreadMarker::new().is_none() {
            return;
        }
        PANEL_STATE.with(|slot| {
            if let Some(controller) = slot.borrow_mut().as_mut()
                && controller.panel.isVisible()
                && permission_panel_should_close(controller.active_kind, &permission_snapshot)
            {
                controller.close();
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use objc2_app_kit::NSDragOperation;
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    use crate::model::PermissionStatus;

    use super::{
        PANEL_HEIGHT, PANEL_WIDTH, PermissionGuideKind, SCREEN_EDGE_MARGIN_PT,
        SETTINGS_CLOSED_GRACE_TICKS, SETTINGS_GAP_PT, cg_rect_to_appkit_rect,
        compute_panel_origin_below_settings, permission_panel_should_close,
        resolve_app_bundle_path, should_close_after_drag_drop,
        update_settings_visibility_should_close,
    };

    #[test]
    fn resolve_app_bundle_path_handles_app_bundle_executable_and_raw_binary() {
        let direct = resolve_app_bundle_path(
            Path::new("/Applications/SwitchInput.app"),
            Some(Path::new("/Applications/SwitchInput.app/Contents/MacOS/SwitchInput")),
        );
        assert_eq!(direct.as_deref(), Some(Path::new("/Applications/SwitchInput.app")));

        let from_exe = resolve_app_bundle_path(
            Path::new("/Applications/SwitchInput.app/Contents/MacOS"),
            Some(Path::new("/Applications/SwitchInput.app/Contents/MacOS/SwitchInput")),
        );
        assert_eq!(from_exe.as_deref(), Some(Path::new("/Applications/SwitchInput.app")));

        let raw = resolve_app_bundle_path(
            Path::new("/tmp/target/debug"),
            Some(Path::new("/tmp/target/debug/switchinput")),
        );
        assert!(raw.is_none());
    }

    #[test]
    fn permission_panel_should_close_matches_active_kind() {
        let neither = PermissionStatus {
            platform: "macos".into(),
            supported: true,
            input_monitoring_granted: false,
            accessibility_granted: false,
            message: None,
        };
        assert!(!permission_panel_should_close(
            PermissionGuideKind::InputMonitoring,
            &neither
        ));
        assert!(!permission_panel_should_close(
            PermissionGuideKind::Accessibility,
            &neither
        ));

        let only_input = PermissionStatus {
            input_monitoring_granted: true,
            ..neither.clone()
        };
        assert!(permission_panel_should_close(
            PermissionGuideKind::InputMonitoring,
            &only_input
        ));
        assert!(!permission_panel_should_close(
            PermissionGuideKind::Accessibility,
            &only_input
        ));

        let only_accessibility = PermissionStatus {
            accessibility_granted: true,
            ..neither
        };
        assert!(!permission_panel_should_close(
            PermissionGuideKind::InputMonitoring,
            &only_accessibility
        ));
        assert!(permission_panel_should_close(
            PermissionGuideKind::Accessibility,
            &only_accessibility
        ));
    }

    #[test]
    fn cg_rect_to_appkit_rect_flips_y_using_primary_screen_height() {
        let rect = cg_rect_to_appkit_rect(200.0, 120.0, 715.0, 600.0, 982.0);
        assert_eq!(rect.origin.x, 200.0);
        assert_eq!(rect.origin.y, 262.0);
        assert_eq!(rect.size.width, 715.0);
        assert_eq!(rect.size.height, 600.0);
    }

    #[test]
    fn compute_panel_origin_places_centered_below_settings_and_clamps_to_screen() {
        let visible = NSRect::new(NSPoint::new(0.0, 40.0), NSSize::new(1512.0, 900.0));
        let panel_size = NSSize::new(PANEL_WIDTH, PANEL_HEIGHT);

        let settings = NSRect::new(NSPoint::new(400.0, 300.0), NSSize::new(715.0, 560.0));
        let origin = compute_panel_origin_below_settings(Some(settings), visible, panel_size);
        assert!((origin.x - (400.0 + (715.0 - PANEL_WIDTH) / 2.0)).abs() < 0.01);
        assert!((origin.y - (300.0 - PANEL_HEIGHT - SETTINGS_GAP_PT)).abs() < 0.01);

        let low_settings = NSRect::new(NSPoint::new(400.0, 100.0), NSSize::new(715.0, 560.0));
        let clamped = compute_panel_origin_below_settings(Some(low_settings), visible, panel_size);
        assert_eq!(clamped.y, visible.origin.y + SCREEN_EDGE_MARGIN_PT);

        let fallback = compute_panel_origin_below_settings(None, visible, panel_size);
        assert!((fallback.x - (1512.0 - PANEL_WIDTH) / 2.0).abs() < 0.01);
        assert!(fallback.y >= visible.origin.y + SCREEN_EDGE_MARGIN_PT);
    }

    #[test]
    fn should_close_after_drag_drop_requires_topmost_settings_window_and_input_monitoring() {
        let settings = NSRect::new(NSPoint::new(200.0, 200.0), NSSize::new(720.0, 600.0));
        let overlapping_front =
            NSRect::new(NSPoint::new(350.0, 350.0), NSSize::new(240.0, 180.0));
        let inside = NSPoint::new(450.0, 420.0);
        let gap_below_settings = NSPoint::new(450.0, 195.0);
        let outside = NSPoint::new(1200.0, 900.0);
        let only_settings = [(true, settings)];
        let occluded_settings = [(false, overlapping_front), (true, settings)];

        assert!(!should_close_after_drag_drop(
            PermissionGuideKind::Accessibility,
            NSDragOperation::Copy,
            inside,
            &only_settings,
        ));
        assert!(!should_close_after_drag_drop(
            PermissionGuideKind::InputMonitoring,
            NSDragOperation::None,
            inside,
            &only_settings,
        ));
        assert!(!should_close_after_drag_drop(
            PermissionGuideKind::InputMonitoring,
            NSDragOperation::Copy,
            gap_below_settings,
            &only_settings,
        ));
        assert!(!should_close_after_drag_drop(
            PermissionGuideKind::InputMonitoring,
            NSDragOperation::Copy,
            inside,
            &occluded_settings,
        ));
        assert!(should_close_after_drag_drop(
            PermissionGuideKind::InputMonitoring,
            NSDragOperation::Copy,
            inside,
            &only_settings,
        ));
        assert!(should_close_after_drag_drop(
            PermissionGuideKind::InputMonitoring,
            NSDragOperation::Generic,
            inside,
            &only_settings,
        ));
        assert!(!should_close_after_drag_drop(
            PermissionGuideKind::InputMonitoring,
            NSDragOperation::Copy,
            outside,
            &only_settings,
        ));
        assert!(!should_close_after_drag_drop(
            PermissionGuideKind::InputMonitoring,
            NSDragOperation::Copy,
            inside,
            &[],
        ));
    }

    #[test]
    fn update_settings_visibility_closes_only_after_settings_was_seen_and_closed() {
        let mut seen = false;
        let mut missing = 0;
        assert!(!update_settings_visibility_should_close(
            &mut seen,
            &mut missing,
            false,
            false
        ));
        assert!(!update_settings_visibility_should_close(
            &mut seen,
            &mut missing,
            true,
            false
        ));
        assert!(seen);
        assert_eq!(missing, 0);
        assert!(!update_settings_visibility_should_close(
            &mut seen,
            &mut missing,
            false,
            true
        ));
        assert_eq!(missing, 0);
        for _ in 1..SETTINGS_CLOSED_GRACE_TICKS {
            assert!(!update_settings_visibility_should_close(
                &mut seen,
                &mut missing,
                false,
                false
            ));
        }
        assert!(update_settings_visibility_should_close(
            &mut seen,
            &mut missing,
            false,
            false
        ));
    }
}
