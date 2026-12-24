use std::collections::{BTreeMap, btree_map::Entry};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSBitmapImageFileType, NSBitmapImageRep, NSImage,
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification,
};
use objc2_foundation::{
    NSBundle, NSDictionary, NSNotification, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
    NSURL,
};

use crate::model::{
    AppEntry, InputSource, KeyEventInfo, PermissionStatus, derive_short_label, merge_app_entry,
};
use crate::platform::{EventCallback, PlatformBackend, PlatformEvent};

type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFArrayRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFStringRef = *const c_void;
type CFBooleanRef = *const c_void;
type CFNumberRef = *const c_void;
type CFDateRef = *const c_void;
type CFTypeID = usize;
type MDItemRef = *const c_void;
type CFMachPortRef = *const c_void;
type CFRunLoopRef = *const c_void;
type CFRunLoopSourceRef = *const c_void;
type CFNotificationCenterRef = *const c_void;
type CFNotificationCallback = unsafe extern "C" fn(
    CFNotificationCenterRef,
    *mut c_void,
    CFStringRef,
    *const c_void,
    CFDictionaryRef,
);
type CFIndex = isize;
type OSStatus = i32;
type Boolean = u8;
type TISInputSourceRef = *const c_void;
type CGEventTapProxy = *const c_void;
type CGEventRef = *const c_void;
type CGEventType = u32;
type CGEventMask = u64;
type CGEventFlags = u64;
type AXUIElementRef = *const c_void;
type AXError = i32;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT64_TYPE: c_int = 4;
const CF_ABSOLUTE_TIME_UNIX_EPOCH_OFFSET: f64 = 978_307_200.0;
const K_CG_SESSION_EVENT_TAP: u32 = 1;
const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
const K_CG_EVENT_TAP_OPTION_LISTEN_ONLY: u32 = 1;
const K_CG_EVENT_KEY_DOWN: CGEventType = 10;
const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: CGEventType = 0xFFFF_FFFE;
const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: CGEventType = 0xFFFF_FFFF;
const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
const K_CG_KEYBOARD_EVENT_AUTOREPEAT: u32 = 8;
const K_CF_NOTIFICATION_SUSPENSION_BEHAVIOR_COALESCE: CFIndex = 2;
const K_CF_RUN_LOOP_RUN_FINISHED: i32 = 1;
const K_CF_RUN_LOOP_RUN_STOPPED: i32 = 2;
const MAIN_SWITCH_TIMEOUT: Duration = Duration::from_millis(2_500);
const MAIN_QUERY_TIMEOUT: Duration = Duration::from_millis(1_000);
const INPUT_MONITORING_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent";
const ACCESSIBILITY_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
const K_AX_ERROR_SUCCESS: AXError = 0;
const AX_MESSAGING_TIMEOUT_SECS: f32 = 0.25;
const AX_FOCUS_POLL_INTERVAL: Duration = Duration::from_millis(80);

const K_CG_EVENT_FLAG_MASK_CONTROL: CGEventFlags = 0x0004_0000;
const K_CG_EVENT_FLAG_MASK_ALTERNATE: CGEventFlags = 0x0008_0000;
const K_CG_EVENT_FLAG_MASK_COMMAND: CGEventFlags = 0x0010_0000;
const K_CG_EVENT_FLAG_MASK_SECONDARY_FN: CGEventFlags = 0x0080_0000;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFBooleanRef;
    static kCFRunLoopCommonModes: CFStringRef;
    static kCFRunLoopDefaultMode: CFStringRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFRelease(cf: CFTypeRef);
    fn CFURLCopyFileSystemPath(an_url: CFTypeRef, path_style: CFIndex) -> CFStringRef;
    fn CFURLCopyAbsoluteURL(relative_url: CFTypeRef) -> CFTypeRef;
    fn CFArrayGetCount(array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFArrayRef, idx: CFIndex) -> *const c_void;
    fn CFStringGetLength(string: CFStringRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(
        string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> Boolean;
    fn CFBooleanGetValue(boolean: CFBooleanRef) -> Boolean;
    fn CFEqual(cf1: CFTypeRef, cf2: CFTypeRef) -> Boolean;
    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFDateGetTypeID() -> CFTypeID;
    fn CFNumberGetValue(
        number: CFNumberRef,
        the_type: c_int,
        value_ptr: *mut c_void,
    ) -> Boolean;
    fn CFDateGetAbsoluteTime(date: CFDateRef) -> f64;
    fn CFDictionaryCreate(
        alloc: CFAllocatorRef,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: CFIndex,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRemoveSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRunInMode(
        mode: CFStringRef,
        seconds: f64,
        return_after_source_handled: Boolean,
    ) -> i32;
    fn CFRunLoopStop(rl: CFRunLoopRef);
    fn CFMachPortCreateRunLoopSource(
        allocator: CFAllocatorRef,
        port: CFMachPortRef,
        order: CFIndex,
    ) -> CFRunLoopSourceRef;
    fn CFMachPortIsValid(port: CFMachPortRef) -> Boolean;
    fn CFMachPortInvalidate(port: CFMachPortRef);
    fn CFNotificationCenterGetDistributedCenter() -> CFNotificationCenterRef;
    fn CFNotificationCenterAddObserver(
        center: CFNotificationCenterRef,
        observer: *const c_void,
        call_back: CFNotificationCallback,
        name: CFStringRef,
        object: *const c_void,
        suspension_behavior: CFIndex,
    );
    fn CFNotificationCenterRemoveObserver(
        center: CFNotificationCenterRef,
        observer: *const c_void,
        name: CFStringRef,
        object: *const c_void,
    );
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn MDItemCreate(allocator: CFAllocatorRef, path: CFStringRef) -> MDItemRef;
    fn MDItemCopyAttribute(item: MDItemRef, name: CFStringRef) -> CFTypeRef;
}

#[cfg(test)]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: c_int,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    fn CFDateCreate(allocator: CFAllocatorRef, abs_time: f64) -> CFDateRef;
    fn CFURLCreateWithFileSystemPath(
        allocator: CFAllocatorRef,
        file_path: CFStringRef,
        path_style: CFIndex,
        is_directory: Boolean,
    ) -> CFTypeRef;
    fn CFURLCreateWithFileSystemPathRelativeToBase(
        allocator: CFAllocatorRef,
        file_path: CFStringRef,
        path_style: CFIndex,
        is_directory: Boolean,
        base_url: CFTypeRef,
    ) -> CFTypeRef;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyInputSourceID: CFStringRef;
    static kTISPropertyLocalizedName: CFStringRef;
    static kTISPropertyIconImageURL: CFStringRef;
    static kTISPropertyInputSourceCategory: CFStringRef;
    static kTISCategoryKeyboardInputSource: CFStringRef;
    static kTISPropertyInputSourceIsSelectCapable: CFStringRef;
    static kTISPropertyInputSourceIsEnabled: CFStringRef;
    static kTISNotifySelectedKeyboardInputSourceChanged: CFStringRef;

    fn TISCreateInputSourceList(
        properties: CFDictionaryRef,
        include_all_installed: Boolean,
    ) -> CFArrayRef;
    fn TISCopyCurrentKeyboardInputSource() -> TISInputSourceRef;
    fn TISGetInputSourceProperty(
        input_source: TISInputSourceRef,
        property_key: CFStringRef,
    ) -> *const c_void;
    fn TISSelectInputSource(input_source: TISInputSourceRef) -> OSStatus;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: CGEventMask,
        callback: extern "C" fn(
            CGEventTapProxy,
            CGEventType,
            CGEventRef,
            *mut c_void,
        ) -> CGEventRef,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventGetFlags(event: CGEventRef) -> CGEventFlags;
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> Boolean;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementSetMessagingTimeout(
        element: AXUIElementRef,
        timeout_in_seconds: f32,
    ) -> AXError;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut i32) -> AXError;
}

#[link(name = "System")]
unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn pthread_main_np() -> c_int;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

fn is_main_thread() -> bool {
    unsafe { pthread_main_np() != 0 }
}

pub(crate) fn run_on_main_async<F: FnOnce() + Send + 'static>(func: F) {
    if is_main_thread() {
        func();
        return;
    }

    extern "C" fn trampoline<F: FnOnce() + Send + 'static>(raw: *mut c_void) {
        let boxed = unsafe { Box::from_raw(raw as *mut F) };
        boxed();
    }

    let raw = Box::into_raw(Box::new(func)).cast::<c_void>();
    unsafe {
        dispatch_async_f(&_dispatch_main_q as *const c_void, raw, trampoline::<F>);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MainDispatchError {
    Cancelled,
    Timeout,
}

enum DispatchState<R> {
    Pending,
    Running,
    Completed(R),
    Cancelled,
}

fn dispatch_and_wait<R, D, F>(
    timeout: Duration,
    cancel: Option<&Arc<AtomicBool>>,
    dispatcher: D,
    func: F,
) -> Result<R, MainDispatchError>
where
    R: Send + 'static,
    D: FnOnce(Box<dyn FnOnce() + Send + 'static>),
    F: FnOnce() -> R + Send + 'static,
{
    if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return Err(MainDispatchError::Cancelled);
    }

    let state = Arc::new((Mutex::new(DispatchState::<R>::Pending), Condvar::new()));
    let state_bg = Arc::clone(&state);
    let cancel_bg = cancel.map(Arc::clone);

    dispatcher(Box::new(move || {
        {
            let mut guard = state_bg
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !matches!(*guard, DispatchState::Pending) {
                return;
            }
            if cancel_bg
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                *guard = DispatchState::Cancelled;
                state_bg.1.notify_one();
                return;
            }
            *guard = DispatchState::Running;
        }
        let value = func();
        let mut guard = state_bg
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = DispatchState::Completed(value);
        state_bg.1.notify_one();
    }));

    let deadline = Instant::now() + timeout;
    let mut guard = state
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
        match std::mem::replace(&mut *guard, DispatchState::Pending) {
            DispatchState::Completed(value) => return Ok(value),
            DispatchState::Cancelled => {
                *guard = DispatchState::Cancelled;
                return Err(MainDispatchError::Cancelled);
            }
            DispatchState::Running => {
                *guard = DispatchState::Running;
                let (next_guard, _) = state
                    .1
                    .wait_timeout(guard, Duration::from_millis(25))
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard = next_guard;
            }
            DispatchState::Pending => {
                if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                    *guard = DispatchState::Cancelled;
                    return Err(MainDispatchError::Cancelled);
                }
                let now = Instant::now();
                if now >= deadline {
                    *guard = DispatchState::Cancelled;
                    return Err(MainDispatchError::Timeout);
                }
                let slice = (deadline - now).min(Duration::from_millis(25));
                let (next_guard, _) = state
                    .1
                    .wait_timeout(guard, slice)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard = next_guard;
            }
        }
    }
}

fn run_on_main_timeout<R, F>(
    timeout: Duration,
    cancel: Option<&Arc<AtomicBool>>,
    func: F,
) -> Result<R, MainDispatchError>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    if is_main_thread() {
        return Ok(func());
    }
    dispatch_and_wait(timeout, cancel, |task| run_on_main_async(task), func)
}

const FNV1A64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A64_PRIME: u64 = 0x0000_0100_0000_01b3;

fn fnv1a64_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV1A64_PRIME);
    }
    hash
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    fnv1a64_update(FNV1A64_OFFSET_BASIS, bytes)
}

fn fnv1a64_pair(left: &str, right: &str) -> u64 {
    let hash = fnv1a64_update(FNV1A64_OFFSET_BASIS, left.as_bytes());
    let hash = fnv1a64_update(hash, &[0]);
    fnv1a64_update(hash, right.as_bytes())
}

static ICON_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn write_cached_png(cache_dir: &Path, icon_path: &Path, hash: u64, png_bytes: &[u8]) -> bool {
    if fs::create_dir_all(cache_dir).is_err() {
        return false;
    }
    let temp_path = cache_dir.join(format!(
        "{hash:016x}@2x-{}-{}.tmp",
        std::process::id(),
        ICON_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    if fs::write(&temp_path, png_bytes).is_err() {
        let _ = fs::remove_file(&temp_path);
        return false;
    }
    if fs::rename(&temp_path, icon_path).is_err() {
        let _ = fs::remove_file(&temp_path);
        return fs::metadata(icon_path)
            .map(|metadata| metadata.len() > 0)
            .unwrap_or(false);
    }
    true
}

fn extract_app_icon_png(
    bundle_path: &str,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<Option<Vec<u8>>, MainDispatchError> {
    let bundle_path = bundle_path.to_owned();
    run_on_main_timeout(MAIN_QUERY_TIMEOUT, cancel, move || {
        let ns_path = NSString::from_str(&bundle_path);
        let image = NSWorkspace::sharedWorkspace().iconForFile(&ns_path);
        let mut rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(64.0, 64.0));
        image.setSize(rect.size);
        let cg_image =
            unsafe { image.CGImageForProposedRect_context_hints(&mut rect, None, None) }?;
        let rep = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &cg_image);
        let props = NSDictionary::new();
        let png_data =
            unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) }?;
        Some(png_data.to_vec())
    })
}

fn cache_app_icon_uri_with_cancel(
    app_id: &str,
    bundle_path: &str,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<Option<String>, MainDispatchError> {
    if app_id.trim().is_empty() || bundle_path.trim().is_empty() {
        return Ok(None);
    }
    let cache_dir = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("SwitchInput")
        .join("icons");
    let key = format!("{app_id}\0{bundle_path}");
    let hash = fnv1a64(key.as_bytes());
    let icon_path = cache_dir.join(format!("{hash:016x}@2x.png"));
    if fs::metadata(&icon_path)
        .map(|metadata| metadata.len() > 0)
        .unwrap_or(false)
    {
        return Ok(Some(format!("file://{}", icon_path.display())));
    }

    let Some(png_bytes) = extract_app_icon_png(bundle_path, cancel)? else {
        return Ok(None);
    };
    if png_bytes.is_empty() {
        return Ok(None);
    }
    if !write_cached_png(&cache_dir, &icon_path, hash, &png_bytes) {
        return Ok(None);
    }
    Ok(Some(format!("file://{}", icon_path.display())))
}

fn cache_input_source_icon_uri(input_id: &str, icon_file_path: &str) -> Option<String> {
    let cache_dir = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("SwitchInput")
        .join("input-icons");
    cache_input_source_icon_uri_in_dir(&cache_dir, input_id, icon_file_path)
}

fn cache_input_source_icon_uri_in_dir(
    cache_dir: &Path,
    input_id: &str,
    icon_file_path: &str,
) -> Option<String> {
    if input_id.trim().is_empty() || icon_file_path.trim().is_empty() {
        return None;
    }
    let hash = fnv1a64_pair(input_id, icon_file_path);
    let icon_path = cache_dir.join(format!("{hash:016x}@2x.png"));
    if fs::metadata(&icon_path)
        .map(|metadata| metadata.len() > 0)
        .unwrap_or(false)
    {
        return Some(format!("file://{}", icon_path.display()));
    }

    let ns_path = NSString::from_str(icon_file_path);
    let image = NSImage::initWithContentsOfFile(NSImage::alloc(), &ns_path)?;
    let mut rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(48.0, 48.0));
    image.setSize(rect.size);
    let cg_image = unsafe { image.CGImageForProposedRect_context_hints(&mut rect, None, None) }?;
    let rep = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &cg_image);
    let props = NSDictionary::new();
    let png_data =
        unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) }?;
    let png_bytes = png_data.to_vec();
    if png_bytes.is_empty() {
        return None;
    }
    if !write_cached_png(&cache_dir, &icon_path, hash, &png_bytes) {
        return None;
    }
    Some(format!("file://{}", icon_path.display()))
}

unsafe fn cf_string_to_rust(cf_str: CFStringRef) -> Option<String> {
    if cf_str.is_null() {
        return None;
    }
    let len = unsafe { CFStringGetLength(cf_str) };
    let max_size = unsafe { CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) } + 1;
    let mut buffer = vec![0u8; max_size.max(1) as usize];
    let ok = unsafe {
        CFStringGetCString(
            cf_str,
            buffer.as_mut_ptr().cast::<c_char>(),
            buffer.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    if ok == 0 {
        return None;
    }
    let c_str = unsafe { CStr::from_ptr(buffer.as_ptr().cast::<c_char>()) };
    Some(c_str.to_string_lossy().into_owned())
}

unsafe fn cf_url_to_file_path(cf_url: CFTypeRef) -> Option<String> {
    if cf_url.is_null() {
        return None;
    }

    let abs_url = unsafe { CFURLCopyAbsoluteURL(cf_url) };
    let path_ref = unsafe {
        if abs_url.is_null() {
            CFURLCopyFileSystemPath(cf_url, 0)
        } else {
            CFURLCopyFileSystemPath(abs_url, 0)
        }
    };
    let path = unsafe { cf_string_to_rust(path_ref) };

    unsafe {
        if !path_ref.is_null() {
            CFRelease(path_ref);
        }
        if !abs_url.is_null() {
            CFRelease(abs_url);
        }
    }

    path
}

fn create_cf_string(value: &str) -> CFStringRef {
    let Ok(c_string) = CString::new(value) else {
        return ptr::null();
    };
    unsafe {
        CFStringCreateWithCString(
            ptr::null(),
            c_string.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        )
    }
}

fn unix_ms_from_cf_absolute_time(absolute_time: f64) -> u64 {
    if !absolute_time.is_finite() {
        return 0;
    }
    let unix_ms = (absolute_time + CF_ABSOLUTE_TIME_UNIX_EPOCH_OFFSET) * 1000.0;
    if unix_ms <= 0.0 {
        0
    } else {
        unix_ms as u64
    }
}

fn cf_number_to_u64(value: CFTypeRef) -> u64 {
    if value.is_null() {
        return 0;
    }
    unsafe {
        if CFGetTypeID(value) != CFNumberGetTypeID() {
            return 0;
        }
    }
    let mut count: i64 = 0;
    let ok = unsafe {
        CFNumberGetValue(
            value as CFNumberRef,
            K_CF_NUMBER_SINT64_TYPE,
            (&mut count as *mut i64).cast::<c_void>(),
        )
    };
    if ok == 0 || count < 0 {
        0
    } else {
        count as u64
    }
}

fn cf_date_to_unix_ms(value: CFTypeRef) -> u64 {
    if value.is_null() {
        return 0;
    }
    unsafe {
        if CFGetTypeID(value) != CFDateGetTypeID() {
            return 0;
        }
        unix_ms_from_cf_absolute_time(CFDateGetAbsoluteTime(value as CFDateRef))
    }
}

fn read_md_item_usage(path: &str) -> (u64, u64) {
    let path_string = create_cf_string(path);
    let use_count_key = create_cf_string("kMDItemUseCount");
    let last_used_key = create_cf_string("kMDItemLastUsedDate");
    if path_string.is_null() || use_count_key.is_null() || last_used_key.is_null() {
        unsafe {
            if !path_string.is_null() {
                CFRelease(path_string);
            }
            if !use_count_key.is_null() {
                CFRelease(use_count_key);
            }
            if !last_used_key.is_null() {
                CFRelease(last_used_key);
            }
        }
        return (0, 0);
    }

    unsafe {
        let item = MDItemCreate(ptr::null(), path_string);
        if item.is_null() {
            CFRelease(path_string);
            CFRelease(use_count_key);
            CFRelease(last_used_key);
            return (0, 0);
        }

        let use_count_value = MDItemCopyAttribute(item, use_count_key);
        let last_used_value = MDItemCopyAttribute(item, last_used_key);
        let use_count = if use_count_value.is_null() {
            0
        } else {
            cf_number_to_u64(use_count_value)
        };
        let last_used_ms = if last_used_value.is_null() {
            0
        } else {
            cf_date_to_unix_ms(last_used_value)
        };

        if !use_count_value.is_null() {
            CFRelease(use_count_value);
        }
        if !last_used_value.is_null() {
            CFRelease(last_used_value);
        }
        CFRelease(item);
        CFRelease(path_string);
        CFRelease(use_count_key);
        CFRelease(last_used_key);
        (use_count, last_used_ms)
    }
}

fn merge_app(apps: &mut BTreeMap<String, AppEntry>, incoming: AppEntry) {
    match apps.entry(incoming.id.clone()) {
        Entry::Vacant(entry) => {
            entry.insert(incoming);
        }
        Entry::Occupied(mut entry) => merge_app_entry(entry.get_mut(), &incoming),
    }
}

fn current_input_source_id_on_main() -> Option<String> {
    unsafe {
        let source = TISCopyCurrentKeyboardInputSource();
        if source.is_null() {
            return None;
        }
        let id_ptr = TISGetInputSourceProperty(source, kTISPropertyInputSourceID) as CFStringRef;
        let id = cf_string_to_rust(id_ptr);
        CFRelease(source);
        id
    }
}

fn list_input_sources_on_main() -> Vec<InputSource> {
    let current_id = current_input_source_id_on_main();
    let mut results = Vec::new();

    unsafe {
        let list = TISCreateInputSourceList(ptr::null(), 0);
        if list.is_null() {
            return results;
        }
        let count = CFArrayGetCount(list);
        for idx in 0..count {
            let source = CFArrayGetValueAtIndex(list, idx) as TISInputSourceRef;
            if source.is_null() {
                continue;
            }
            let category =
                TISGetInputSourceProperty(source, kTISPropertyInputSourceCategory) as CFTypeRef;
            if category.is_null() || CFEqual(category, kTISCategoryKeyboardInputSource) == 0 {
                continue;
            }
            let selectable =
                TISGetInputSourceProperty(source, kTISPropertyInputSourceIsSelectCapable)
                    as CFBooleanRef;
            if selectable.is_null() || CFBooleanGetValue(selectable) == 0 {
                continue;
            }
            let enabled =
                TISGetInputSourceProperty(source, kTISPropertyInputSourceIsEnabled) as CFBooleanRef;
            if enabled.is_null() || CFBooleanGetValue(enabled) == 0 {
                continue;
            }

            let id_ptr =
                TISGetInputSourceProperty(source, kTISPropertyInputSourceID) as CFStringRef;
            let Some(id) = cf_string_to_rust(id_ptr) else {
                continue;
            };
            if id.contains("CharacterPalette")
                || id.contains("KeyboardViewer")
                || id.contains("PressAndHold")
            {
                continue;
            }
            let name_ptr =
                TISGetInputSourceProperty(source, kTISPropertyLocalizedName) as CFStringRef;
            let name = cf_string_to_rust(name_ptr).unwrap_or_else(|| id.clone());
            let short_label = derive_short_label(&id, &name);
            let is_current = current_id.as_deref() == Some(id.as_str());
            let icon_url = TISGetInputSourceProperty(source, kTISPropertyIconImageURL);
            let icon_uri = cf_url_to_file_path(icon_url)
                .and_then(|path| cache_input_source_icon_uri(&id, &path));
            results.push(InputSource {
                id,
                name,
                short_label,
                is_current,
                icon_uri,
            });
        }
        CFRelease(list);
    }

    results
}

fn select_input_source_on_main(target_id: &str) -> Result<(), String> {
    let Ok(c_id) = CString::new(target_id) else {
        return Err("Invalid input source ID".to_owned());
    };
    unsafe {
        let cf_id = CFStringCreateWithCString(ptr::null(), c_id.as_ptr(), K_CF_STRING_ENCODING_UTF8);
        if cf_id.is_null() {
            return Err("Failed to build input source filter".to_owned());
        }
        let keys = [kTISPropertyInputSourceID as *const c_void, kTISPropertyInputSourceIsEnabled as *const c_void];
        let values = [cf_id as *const c_void, kCFBooleanTrue as *const c_void];
        let filter = CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            keys.len() as CFIndex,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        );
        CFRelease(cf_id);
        if filter.is_null() {
            return Err("Failed to create input source query".to_owned());
        }
        let list = TISCreateInputSourceList(filter, 0);
        CFRelease(filter);
        if list.is_null() {
            return Err(format!("Input source not found: {target_id}"));
        }
        let count = CFArrayGetCount(list);
        if count <= 0 {
            CFRelease(list);
            return Err(format!("Input source is disabled or unavailable: {target_id}"));
        }
        let source = CFArrayGetValueAtIndex(list, 0) as TISInputSourceRef;
        let status = TISSelectInputSource(source);
        CFRelease(list);
        if status == 0 {
            Ok(())
        } else {
            Err(format!("Failed to switch input source (OSStatus {status})"))
        }
    }
}

fn running_app_to_entry(app: &NSRunningApplication) -> Option<AppEntry> {
    running_app_to_entry_with_cancel(app, None)
}

fn running_app_to_entry_with_cancel(
    app: &NSRunningApplication,
    cancel: Option<&Arc<AtomicBool>>,
) -> Option<AppEntry> {
    let id = app
        .bundleIdentifier()
        .map(|value| value.to_string())
        .or_else(|| {
            app.executableURL()
                .and_then(|url| url.path())
                .map(|path| path.to_string())
        })?;
    if id.trim().is_empty() {
        return None;
    }
    let name = app
        .localizedName()
        .map(|value| value.to_string())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| id.clone());
    let icon_uri = app
        .bundleURL()
        .and_then(|url| url.path())
        .map(|path| path.to_string())
        .and_then(|path| cache_app_icon_uri_with_cancel(&id, &path, cancel).ok().flatten());
    Some(AppEntry {
        id,
        name,
        use_count: 0,
        last_used_ms: 0,
        icon_uri,
        is_running: true,
    })
}

fn should_ignore_focus_app(
    policy: NSApplicationActivationPolicy,
    bundle_id: Option<&str>,
    bundle_path: Option<&str>,
) -> bool {
    if policy == NSApplicationActivationPolicy::Prohibited {
        return true;
    }
    if bundle_path.is_some_and(|path| {
        path.contains("/Input Methods/") || path.ends_with(".xpc") || path.ends_with(".appex")
    }) {
        return true;
    }
    matches!(
        bundle_id,
        Some(
            "com.apple.TextInputMenuAgent"
                | "com.apple.TextInputSwitcher"
                | "com.apple.PressAndHold"
                | "com.apple.dock"
                | "com.apple.systemuiserver"
                | "com.apple.controlcenter"
                | "com.apple.notificationcenterui"
        )
    )
}

fn lookup_focus_app_entry(
    pid: i32,
    cancel: Option<&Arc<AtomicBool>>,
) -> Option<AppEntry> {
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    let bundle_id = app.bundleIdentifier().map(|value| value.to_string());
    let bundle_path = app
        .bundleURL()
        .and_then(|url| url.path())
        .map(|path| path.to_string());
    if should_ignore_focus_app(
        app.activationPolicy(),
        bundle_id.as_deref(),
        bundle_path.as_deref(),
    ) {
        return None;
    }
    running_app_to_entry_with_cancel(&app, cancel)
}

fn handle_focused_pid_sample<L>(
    focused_pid: Option<i32>,
    last_active_pid: &AtomicI32,
    stop_flag: &AtomicBool,
    lookup: L,
    tx: &mpsc::Sender<PlatformEvent>,
) where
    L: FnOnce(i32) -> Option<AppEntry>,
{
    if stop_flag.load(Ordering::SeqCst) {
        return;
    }
    let Some(pid) = focused_pid.filter(|pid| *pid > 0) else {
        return;
    };
    if pid == last_active_pid.load(Ordering::SeqCst) {
        return;
    }
    let Some(entry) = lookup(pid) else {
        return;
    };
    if stop_flag.load(Ordering::SeqCst) {
        return;
    }
    last_active_pid.store(pid, Ordering::SeqCst);
    let _ = tx.send(PlatformEvent::AppActivated(entry));
}

fn is_macos_char_keycode(keycode: i64) -> bool {
    matches!(
        keycode,
        0x00..=0x23 | 0x25..=0x2F | 0x32
    )
}

struct TapContext {
    tx: mpsc::Sender<PlatformEvent>,
    tap_port: CFMachPortRef,
}

extern "C" fn event_tap_callback(
    _proxy: CGEventTapProxy,
    event_type: CGEventType,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    if user_info.is_null() {
        return event;
    }
    let ctx = unsafe { &*(user_info as *const TapContext) };
    if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT
        || event_type == K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT
    {
        if !ctx.tap_port.is_null() {
            unsafe { CGEventTapEnable(ctx.tap_port, true) };
        }
        return event;
    }
    if event_type == K_CG_EVENT_KEY_DOWN && !event.is_null() {
        let is_autorepeat =
            unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_AUTOREPEAT) != 0 };
        if is_autorepeat {
            return event;
        }
        let flags = unsafe { CGEventGetFlags(event) };
        let keycode = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) };
        let has_cmd = (flags & K_CG_EVENT_FLAG_MASK_COMMAND) != 0;
        let has_ctrl = (flags & K_CG_EVENT_FLAG_MASK_CONTROL) != 0;
        let has_alt = (flags & K_CG_EVENT_FLAG_MASK_ALTERNATE) != 0;
        let has_fn = (flags & K_CG_EVENT_FLAG_MASK_SECONDARY_FN) != 0;
        let is_char_key = !has_fn && is_macos_char_keycode(keycode);
        if is_char_key && !has_cmd && !has_ctrl && !has_alt {
            let _ = ctx.tx.send(PlatformEvent::KeyPressed(KeyEventInfo {
                is_char_key: true,
                has_cmd,
                has_ctrl,
                has_alt,
                is_autorepeat: false,
            }));
        }
    }
    event
}

struct InputSourceObserverContext {
    tx: mpsc::Sender<PlatformEvent>,
    stop_flag: Arc<AtomicBool>,
}

unsafe extern "C" fn input_source_changed_callback(
    _center: CFNotificationCenterRef,
    observer: *mut c_void,
    _name: CFStringRef,
    _object: *const c_void,
    _user_info: CFDictionaryRef,
) {
    if observer.is_null() {
        return;
    }
    let context = unsafe { &*(observer as *const InputSourceObserverContext) };
    if context.stop_flag.load(Ordering::SeqCst) {
        return;
    }
    let input_id = current_input_source_id_on_main();
    let _ = context
        .tx
        .send(PlatformEvent::InputSourceChanged(input_id));
}

struct ObserverToken(Retained<ProtocolObject<dyn NSObjectProtocol>>);
// SAFETY: The observer token is only registered/removed through NSWorkspace notification center.
unsafe impl Send for ObserverToken {}
unsafe impl Sync for ObserverToken {}

struct RunLoopHandle(CFRunLoopRef);
// SAFETY: CFRunLoopStop is documented by Apple as thread-safe.
unsafe impl Send for RunLoopHandle {}

#[cfg(test)]
struct TapPortHandle(CFMachPortRef);
#[cfg(test)]
// SAFETY: CFMachPortInvalidate is thread-safe and only used while tap_thread holds the port alive.
unsafe impl Send for TapPortHandle {}

struct TapActiveGuard {
    active: Arc<AtomicBool>,
}

impl Drop for TapActiveGuard {
    fn drop(&mut self) {
        self.active.store(false, Ordering::SeqCst);
    }
}

struct ActiveFlagGuard {
    active: Arc<AtomicBool>,
}

impl Drop for ActiveFlagGuard {
    fn drop(&mut self) {
        self.active.store(false, Ordering::SeqCst);
    }
}

struct CFReleaseGuard(CFTypeRef);

impl Drop for CFReleaseGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

fn copy_ax_focused_pid(element: AXUIElementRef, attribute: CFStringRef) -> Option<i32> {
    if element.is_null() || attribute.is_null() {
        return None;
    }
    let mut value: CFTypeRef = ptr::null();
    let result = unsafe { AXUIElementCopyAttributeValue(element, attribute, &mut value) };
    if result != K_AX_ERROR_SUCCESS || value.is_null() {
        if !value.is_null() {
            unsafe { CFRelease(value) };
        }
        return None;
    }
    let mut pid = 0;
    let pid_result = unsafe { AXUIElementGetPid(value, &mut pid) };
    unsafe { CFRelease(value) };
    if pid_result == K_AX_ERROR_SUCCESS && pid > 0 {
        Some(pid)
    } else {
        None
    }
}

pub(crate) fn is_accessibility_trusted() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

pub(crate) fn is_input_monitoring_granted() -> bool {
    unsafe { CGPreflightListenEventAccess() }
}

pub(crate) fn current_permission_flags() -> (bool, bool) {
    (is_input_monitoring_granted(), is_accessibility_trusted())
}

struct AxFocusHandle {
    active: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl AxFocusHandle {
    fn spawn(
        tx: mpsc::Sender<PlatformEvent>,
        stop_flag: Arc<AtomicBool>,
        last_active_pid: Arc<AtomicI32>,
    ) -> Option<Self> {
        let active = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_active = Arc::clone(&active);
        let thread_wake = Arc::clone(&wake);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
        let thread = thread::Builder::new()
            .name("switchinput-ax-focus".into())
            .spawn(move || {
                if stop_flag.load(Ordering::SeqCst) {
                    let _ = ready_tx.send(false);
                    return;
                }
                let system_wide = unsafe { AXUIElementCreateSystemWide() };
                if system_wide.is_null() {
                    let _ = ready_tx.send(false);
                    return;
                }
                let _system_wide_guard = CFReleaseGuard(system_wide);
                unsafe { AXUIElementSetMessagingTimeout(system_wide, AX_MESSAGING_TIMEOUT_SECS) };

                let focused_ui_attribute = create_cf_string("AXFocusedUIElement");
                let focused_app_attribute = create_cf_string("AXFocusedApplication");
                if focused_ui_attribute.is_null() || focused_app_attribute.is_null() {
                    if !focused_ui_attribute.is_null() {
                        let _guard = CFReleaseGuard(focused_ui_attribute);
                    }
                    if !focused_app_attribute.is_null() {
                        let _guard = CFReleaseGuard(focused_app_attribute);
                    }
                    let _ = ready_tx.send(false);
                    return;
                }
                let _focused_ui_guard = CFReleaseGuard(focused_ui_attribute);
                let _focused_app_guard = CFReleaseGuard(focused_app_attribute);

                thread_active.store(true, Ordering::SeqCst);
                let _active_guard = ActiveFlagGuard {
                    active: Arc::clone(&thread_active),
                };
                let _ = ready_tx.send(true);
                while !stop_flag.load(Ordering::SeqCst) {
                    let focused_pid = copy_ax_focused_pid(system_wide, focused_ui_attribute)
                        .or_else(|| copy_ax_focused_pid(system_wide, focused_app_attribute));
                    if focused_pid.is_none() && !is_accessibility_trusted() {
                        break;
                    }
                    handle_focused_pid_sample(
                        focused_pid,
                        &last_active_pid,
                        &stop_flag,
                        |pid| lookup_focus_app_entry(pid, Some(&stop_flag)),
                        &tx,
                    );

                    let (wake_lock, wake_signal) = &*thread_wake;
                    let mut woken = wake_lock
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if *woken || stop_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    let (next, _) = wake_signal
                        .wait_timeout(woken, AX_FOCUS_POLL_INTERVAL)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    woken = next;
                    if *woken || stop_flag.load(Ordering::SeqCst) {
                        break;
                    }
                }
            })
            .ok()?;
        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(true) => Some(Self {
                active,
                wake,
                thread: Some(thread),
            }),
            _ => {
                let mut woken = wake
                    .0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *woken = true;
                wake.1.notify_all();
                drop(woken);
                let _ = thread.join();
                None
            }
        }
    }

    fn is_alive(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    fn stop(&mut self) {
        {
            let mut woken = self
                .wake
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *woken = true;
        }
        self.wake.1.notify_all();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.active.store(false, Ordering::SeqCst);
    }
}

struct EventTapHandle {
    run_loop: Arc<Mutex<Option<RunLoopHandle>>>,
    #[cfg(test)]
    tap_port: Arc<Mutex<Option<TapPortHandle>>>,
    active: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl EventTapHandle {
    fn spawn(tx: mpsc::Sender<PlatformEvent>, stop_flag: Arc<AtomicBool>) -> Option<Self> {
        Self::spawn_with_creator(tx, stop_flag, create_session_event_tap)
    }

    fn spawn_with_creator<C>(
        tx: mpsc::Sender<PlatformEvent>,
        stop_flag: Arc<AtomicBool>,
        create_tap: C,
    ) -> Option<Self>
    where
        C: FnOnce(*mut c_void) -> CFMachPortRef + Send + 'static,
    {
        let run_loop: Arc<Mutex<Option<RunLoopHandle>>> = Arc::new(Mutex::new(None));
        #[cfg(test)]
        let tap_port: Arc<Mutex<Option<TapPortHandle>>> = Arc::new(Mutex::new(None));
        let active = Arc::new(AtomicBool::new(false));
        let tap_rl_holder = Arc::clone(&run_loop);
        #[cfg(test)]
        let tap_port_holder = Arc::clone(&tap_port);
        let tap_active = Arc::clone(&active);
        let tap_stop = Arc::clone(&stop_flag);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
        let thread = thread::Builder::new()
            .name("switchinput-cg-tap".into())
            .spawn(move || {
                if tap_stop.load(Ordering::SeqCst) {
                    let _ = ready_tx.send(false);
                    return;
                }
                let mut ctx = Box::new(TapContext {
                    tx,
                    tap_port: ptr::null(),
                });
                let ctx_ptr = (&mut *ctx as *mut TapContext).cast::<c_void>();
                let tap = create_tap(ctx_ptr);
                if tap.is_null() {
                    let _ = ready_tx.send(false);
                    return;
                }
                ctx.tap_port = tap;
                let source = unsafe { CFMachPortCreateRunLoopSource(ptr::null(), tap, 0) };
                if source.is_null() {
                    unsafe {
                        CFMachPortInvalidate(tap);
                        CFRelease(tap);
                    }
                    let _ = ready_tx.send(false);
                    return;
                }
                let current_rl = unsafe { CFRunLoopGetCurrent() };
                {
                    let Ok(mut rl_guard) = tap_rl_holder.lock() else {
                        unsafe {
                            CFMachPortInvalidate(tap);
                            CFRelease(source);
                            CFRelease(tap);
                        }
                        let _ = ready_tx.send(false);
                        return;
                    };
                    if tap_stop.load(Ordering::SeqCst) {
                        unsafe {
                            CFMachPortInvalidate(tap);
                            CFRelease(source);
                            CFRelease(tap);
                        }
                        let _ = ready_tx.send(false);
                        return;
                    }
                    *rl_guard = Some(RunLoopHandle(current_rl));
                }
                #[cfg(test)]
                if let Ok(mut port_guard) = tap_port_holder.lock() {
                    *port_guard = Some(TapPortHandle(tap));
                }
                tap_active.store(true, Ordering::SeqCst);
                let _active_guard = TapActiveGuard {
                    active: Arc::clone(&tap_active),
                };
                unsafe {
                    CFRunLoopAddSource(current_rl, source, kCFRunLoopCommonModes);
                    CGEventTapEnable(tap, true);
                }
                let _ = ready_tx.send(true);
                unsafe {
                    while !tap_stop.load(Ordering::SeqCst) {
                        let status = CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.1, 0);
                        if status == K_CF_RUN_LOOP_RUN_FINISHED
                            || status == K_CF_RUN_LOOP_RUN_STOPPED
                            || CFMachPortIsValid(tap) == 0
                        {
                            break;
                        }
                    }
                }
                tap_active.store(false, Ordering::SeqCst);
                #[cfg(test)]
                if let Ok(mut port_guard) = tap_port_holder.lock() {
                    *port_guard = None;
                }
                if let Ok(mut rl_guard) = tap_rl_holder.lock() {
                    *rl_guard = None;
                }
                unsafe {
                    CFRunLoopRemoveSource(current_rl, source, kCFRunLoopCommonModes);
                    CFMachPortInvalidate(tap);
                    CFRelease(source);
                    CFRelease(tap);
                }
            })
            .ok()?;
        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(true) => Some(Self {
                run_loop,
                #[cfg(test)]
                tap_port,
                active,
                thread: Some(thread),
            }),
            _ => {
                if let Ok(mut rl_guard) = run_loop.lock()
                    && let Some(rl) = rl_guard.take()
                {
                    unsafe { CFRunLoopStop(rl.0) };
                }
                let _ = thread.join();
                None
            }
        }
    }

    fn is_alive(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    fn invalidate_port_for_test(&self) -> bool {
        if let Ok(port_guard) = self.tap_port.lock()
            && let Some(port) = port_guard.as_ref()
        {
            unsafe { CFMachPortInvalidate(port.0) };
            return true;
        }
        false
    }

    fn stop(&mut self) {
        if let Ok(mut rl_guard) = self.run_loop.lock()
            && let Some(rl) = rl_guard.take()
        {
            unsafe { CFRunLoopStop(rl.0) };
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.active.store(false, Ordering::SeqCst);
    }
}

fn create_session_event_tap(ctx_ptr: *mut c_void) -> CFMachPortRef {
    let mask: CGEventMask = 1u64 << K_CG_EVENT_KEY_DOWN;
    unsafe {
        CGEventTapCreate(
            K_CG_SESSION_EVENT_TAP,
            K_CG_HEAD_INSERT_EVENT_TAP,
            K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
            mask,
            event_tap_callback,
            ctx_ptr,
        )
    }
}

struct MonitorHandles {
    observer: Option<ObserverToken>,
    input_source_observer: Option<usize>,
    event_tap: Option<EventTapHandle>,
    ax_focus: Option<AxFocusHandle>,
    worker_thread: Option<JoinHandle<()>>,
    stop_flag: Arc<AtomicBool>,
}

pub struct MacOsBackend {
    monitoring: AtomicBool,
    handles: Mutex<Option<MonitorHandles>>,
    active_stop: Mutex<Option<Arc<AtomicBool>>>,
    injected_tx: Arc<Mutex<Option<mpsc::Sender<PlatformEvent>>>>,
    deadline_provider: Arc<Mutex<Option<super::DeadlineProvider>>>,
}

impl MacOsBackend {
    pub fn new() -> Self {
        Self {
            monitoring: AtomicBool::new(false),
            handles: Mutex::new(None),
            active_stop: Mutex::new(None),
            injected_tx: Arc::new(Mutex::new(None)),
            deadline_provider: Arc::new(Mutex::new(None)),
        }
    }

    fn active_stop_flag(&self) -> Option<Arc<AtomicBool>> {
        self.active_stop
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(Arc::clone))
    }
}

impl PlatformBackend for MacOsBackend {
    fn list_input_sources(&self) -> Vec<InputSource> {
        let stop_flag = self.active_stop_flag();
        run_on_main_timeout(
            MAIN_QUERY_TIMEOUT,
            stop_flag.as_ref(),
            list_input_sources_on_main,
        )
        .unwrap_or_default()
    }

    fn current_input_source_id(&self) -> Option<String> {
        let stop_flag = self.active_stop_flag();
        run_on_main_timeout(
            MAIN_QUERY_TIMEOUT,
            stop_flag.as_ref(),
            current_input_source_id_on_main,
        )
        .ok()
        .flatten()
    }

    fn select_input_source(&self, input_id: &str) -> Result<(), String> {
        let target = input_id.to_owned();
        let stop_flag = self.active_stop_flag();
        match run_on_main_timeout(
            MAIN_SWITCH_TIMEOUT,
            stop_flag.as_ref(),
            move || select_input_source_on_main(&target),
        ) {
            Ok(result) => result,
            Err(MainDispatchError::Cancelled) => Err(format!(
                "Monitoring stopped before switching input source: {input_id}"
            )),
            Err(MainDispatchError::Timeout) => Err(format!(
                "Timed out waiting for main thread to switch input source: {input_id}"
            )),
        }
    }

    fn frontmost_app(&self) -> Option<AppEntry> {
        let stop_flag = self.active_stop_flag();
        run_on_main_timeout(MAIN_QUERY_TIMEOUT, stop_flag.as_ref(), || {
            let workspace = NSWorkspace::sharedWorkspace();
            workspace
                .frontmostApplication()
                .and_then(|app| running_app_to_entry(&app))
        })
        .ok()
        .flatten()
    }

    fn self_app_id(&self) -> Option<String> {
        let current = NSRunningApplication::currentApplication();
        running_app_to_entry(&current).map(|entry| entry.id)
    }

    fn list_installed_apps(&self) -> Vec<AppEntry> {
        let mut apps: BTreeMap<String, AppEntry> = BTreeMap::new();
        let stop_flag = self.active_stop_flag();
        let mut main_unavailable = false;

        let running_raw: Vec<(String, String, Option<String>)> = match run_on_main_timeout(
            MAIN_QUERY_TIMEOUT,
            stop_flag.as_ref(),
            || {
                let workspace = NSWorkspace::sharedWorkspace();
                let list = workspace.runningApplications();
                let mut entries = Vec::new();
                for idx in 0..list.count() {
                    let app = list.objectAtIndex(idx);
                    if app.activationPolicy() == NSApplicationActivationPolicy::Regular {
                        let id = app
                            .bundleIdentifier()
                            .map(|value| value.to_string())
                            .or_else(|| {
                                app.executableURL()
                                    .and_then(|url| url.path())
                                    .map(|path| path.to_string())
                            });
                        let Some(id) = id.filter(|value| !value.trim().is_empty()) else {
                            continue;
                        };
                        let name = app
                            .localizedName()
                            .map(|value| value.to_string())
                            .filter(|value| !value.trim().is_empty())
                            .unwrap_or_else(|| id.clone());
                        let bundle_path = app
                            .bundleURL()
                            .and_then(|url| url.path())
                            .map(|path| path.to_string());
                        entries.push((id, name, bundle_path));
                    }
                }
                entries
            },
        ) {
            Ok(entries) => entries,
            Err(_) => {
                main_unavailable = true;
                Vec::new()
            }
        };
        for (id, name, bundle_path) in running_raw {
            let (use_count, last_used_ms, icon_uri) = match bundle_path.as_deref() {
                Some(path) => {
                    let (use_count, last_used_ms) = read_md_item_usage(path);
                    let icon_uri = if main_unavailable {
                        None
                    } else {
                        match cache_app_icon_uri_with_cancel(&id, path, stop_flag.as_ref()) {
                            Ok(uri) => uri,
                            Err(_) => {
                                main_unavailable = true;
                                None
                            }
                        }
                    };
                    (use_count, last_used_ms, icon_uri)
                }
                None => (0, 0, None),
            };
            merge_app(
                &mut apps,
                AppEntry {
                    id,
                    name,
                    use_count,
                    last_used_ms,
                    icon_uri,
                    is_running: true,
                },
            );
        }

        let mut search_dirs = vec![
            PathBuf::from("/Applications"),
            PathBuf::from("/System/Applications"),
            PathBuf::from("/System/Applications/Utilities"),
        ];
        if let Some(home) = dirs::home_dir() {
            search_dirs.push(home.join("Applications"));
        }

        for dir in search_dirs {
            let Ok(read_dir) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in read_dir.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("app") {
                    continue;
                }
                let Some(path_str) = path.to_str() else {
                    continue;
                };
                let ns_path = NSString::from_str(path_str);
                let Some(bundle) = NSBundle::bundleWithPath(&ns_path) else {
                    continue;
                };
                let Some(bundle_id) = bundle.bundleIdentifier().map(|value| value.to_string())
                else {
                    continue;
                };
                let fallback_name = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or(&bundle_id)
                    .to_owned();
                let name = bundle
                    .infoDictionary()
                    .and_then(|dict| {
                        let display_key = NSString::from_str("CFBundleDisplayName");
                        let name_key = NSString::from_str("CFBundleName");
                        dict.objectForKey(&display_key)
                            .or_else(|| dict.objectForKey(&name_key))
                            .and_then(|obj| obj.downcast::<NSString>().ok())
                            .map(|value| value.to_string())
                    })
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or(fallback_name);

                let (use_count, last_used_ms) = read_md_item_usage(path_str);
                let icon_uri = if main_unavailable {
                    None
                } else {
                    match cache_app_icon_uri_with_cancel(&bundle_id, path_str, stop_flag.as_ref()) {
                        Ok(uri) => uri,
                        Err(_) => {
                            main_unavailable = true;
                            None
                        }
                    }
                };
                merge_app(
                    &mut apps,
                    AppEntry {
                        id: bundle_id,
                        name,
                        use_count,
                        last_used_ms,
                        icon_uri,
                        is_running: false,
                    },
                );
            }
        }

        let self_id = self.self_app_id();
        let mut result: Vec<AppEntry> = apps
            .into_values()
            .filter(|entry| self_id.as_deref() != Some(entry.id.as_str()))
            .collect();
        result.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.id.cmp(&right.id))
        });
        result
    }

    fn permission_status(&self) -> PermissionStatus {
        let input_monitoring_granted = is_input_monitoring_granted();
        let accessibility_granted = is_accessibility_trusted();
        let message = match (input_monitoring_granted, accessibility_granted) {
            (true, true) => None,
            (false, true) => Some(
                "Grant Input Monitoring permission to record typed input source habits. Manual rules and auto-switching still work without it."
                    .to_owned(),
            ),
            (true, false) => Some(
                "Grant Accessibility permission to auto-switch input sources for floating launchers and panels (e.g. Tinycast, Spotlight, Raycast)."
                    .to_owned(),
            ),
            (false, false) => Some(
                "Grant Input Monitoring to record typing habits and Accessibility to auto-switch floating launchers (e.g. Tinycast, Spotlight, Raycast)."
                    .to_owned(),
            ),
        };
        PermissionStatus {
            platform: "macos".to_owned(),
            supported: true,
            input_monitoring_granted,
            accessibility_granted,
            message,
        }
    }

    fn request_input_monitoring_permission(&self) -> bool {
        request_permission_with(
            is_input_monitoring_granted,
            || {
                open_input_monitoring_settings();
                super::macos_permission_panel::show_permission_panel(
                    super::macos_permission_panel::PermissionGuideKind::InputMonitoring,
                );
            },
        )
    }

    fn request_accessibility_permission(&self) -> bool {
        request_permission_with(is_accessibility_trusted, || {
            open_accessibility_settings();
            super::macos_permission_panel::show_permission_panel(
                super::macos_permission_panel::PermissionGuideKind::Accessibility,
            );
        })
    }

    fn sync_permission_panel(&self, permission: &PermissionStatus) {
        super::macos_permission_panel::sync_permission_panel_state(permission);
    }

    fn close_permission_panel(&self) {
        super::macos_permission_panel::close_permission_panel();
    }

    fn relaunch_app(&self) -> bool {
        let Some(bundle_path) = super::macos_permission_panel::current_app_bundle_path() else {
            return false;
        };
        let spawned = Command::new("/bin/sh")
            .arg("-c")
            .arg(
                "pid=\"$1\"; app=\"$2\"; i=0; while kill -0 \"$pid\" 2>/dev/null && [ \"$i\" -lt 100 ]; do sleep 0.1; i=$((i + 1)); done; /usr/bin/open \"$app\"",
            )
            .arg("_")
            .arg(std::process::id().to_string())
            .arg(bundle_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok();
        if spawned {
            self.close_permission_panel();
            self.stop_monitoring();
        }
        spawned
    }

    fn start_monitoring(&self, callback: EventCallback) -> Result<(), String> {
        let mut guard = self
            .handles
            .lock()
            .map_err(|_| "Monitoring state lock poisoned".to_owned())?;
        if guard.is_some() {
            return Ok(());
        }

        let stop_flag = Arc::new(AtomicBool::new(false));
        let last_active_pid = Arc::new(AtomicI32::new(0));
        if let Ok(mut active_stop) = self.active_stop.lock() {
            *active_stop = Some(Arc::clone(&stop_flag));
        }
        let (tx, rx) = mpsc::channel::<PlatformEvent>();
        if let Ok(mut injected) = self.injected_tx.lock() {
            *injected = Some(tx.clone());
        }

        let worker_stop = Arc::clone(&stop_flag);
        let worker_cb = Arc::clone(&callback);
        let worker_deadline = Arc::clone(&self.deadline_provider);
        let worker_thread = thread::Builder::new()
            .name("switchinput-event-worker".into())
            .spawn(move || {
                super::run_event_worker(
                    rx,
                    worker_stop,
                    worker_deadline,
                    super::current_wall_time_ms,
                    |event| event,
                    worker_cb,
                );
            })
            .map_err(|err| {
                if let Ok(mut injected) = self.injected_tx.lock() {
                    *injected = None;
                }
                format!("Failed to start event worker thread: {err}")
            })?;

        let cleanup_partial = |observer: Option<ObserverToken>,
                               tx: mpsc::Sender<PlatformEvent>,
                               worker_thread: JoinHandle<()>,
                               stop_flag: &Arc<AtomicBool>| {
            stop_flag.store(true, Ordering::SeqCst);
            if let Ok(mut injected) = self.injected_tx.lock() {
                *injected = None;
            }
            if let Some(observer) = observer {
                run_on_main_async(move || {
                    let token = observer;
                    let workspace = NSWorkspace::sharedWorkspace();
                    let center = workspace.notificationCenter();
                    let raw: &AnyObject = token.0.as_ref();
                    unsafe { center.removeObserver(raw) };
                });
            }
            drop(tx);
            let _ = worker_thread.join();
            if let Ok(mut active_stop) = self.active_stop.lock() {
                if active_stop
                    .as_ref()
                    .is_some_and(|flag| Arc::ptr_eq(flag, stop_flag))
                {
                    *active_stop = None;
                }
            }
        };

        let ws_tx = tx.clone();
        let ws_stop = Arc::clone(&stop_flag);
        let ws_last_pid = Arc::clone(&last_active_pid);
        let observer = match run_on_main_timeout(MAIN_QUERY_TIMEOUT, Some(&stop_flag), move || {
            let workspace = NSWorkspace::sharedWorkspace();
            let initial_pid = workspace
                .frontmostApplication()
                .map(|app| app.processIdentifier())
                .unwrap_or(0);
            ws_last_pid.store(initial_pid, Ordering::SeqCst);
            let center = workspace.notificationCenter();
            let block_last_pid = Arc::clone(&ws_last_pid);
            let block = RcBlock::new(move |notification: NonNull<NSNotification>| {
                if ws_stop.load(Ordering::SeqCst) {
                    return;
                }
                let notification = unsafe { notification.as_ref() };
                let entry = notification.userInfo().and_then(|info| {
                    let obj = info.objectForKey(unsafe { NSWorkspaceApplicationKey })?;
                    let app = obj.downcast::<NSRunningApplication>().ok()?;
                    let app_entry = running_app_to_entry(&app)?;
                    block_last_pid.store(app.processIdentifier(), Ordering::SeqCst);
                    Some(app_entry)
                });
                if let Some(app_entry) = entry {
                    let _ = ws_tx.send(PlatformEvent::AppActivated(app_entry));
                }
            });
            let token = unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceDidActivateApplicationNotification),
                    None,
                    None,
                    &block,
                )
            };
            ObserverToken(token)
        }) {
            Ok(observer) => observer,
            Err(_) => {
                cleanup_partial(None, tx, worker_thread, &stop_flag);
                return Err("Timed out registering macOS workspace observer on main thread".to_owned());
            }
        };

        let is_tx = tx.clone();
        let is_stop = Arc::clone(&stop_flag);
        let input_source_observer =
            match run_on_main_timeout(MAIN_QUERY_TIMEOUT, Some(&stop_flag), move || unsafe {
                let raw = Box::into_raw(Box::new(InputSourceObserverContext {
                    tx: is_tx,
                    stop_flag: is_stop,
                })) as usize;
                let center = CFNotificationCenterGetDistributedCenter();
                CFNotificationCenterAddObserver(
                    center,
                    raw as *const c_void,
                    input_source_changed_callback,
                    kTISNotifySelectedKeyboardInputSourceChanged,
                    ptr::null(),
                    K_CF_NOTIFICATION_SUSPENSION_BEHAVIOR_COALESCE,
                );
                raw
            }) {
                Ok(observer_context) => observer_context,
                Err(_) => {
                    cleanup_partial(Some(observer), tx, worker_thread, &stop_flag);
                    return Err(
                        "Timed out registering macOS input source observer on main thread"
                            .to_owned(),
                    );
                }
            };

        // Start CGEventTap thread if input monitoring permission is granted
        let event_tap = if unsafe { CGPreflightListenEventAccess() } {
            EventTapHandle::spawn(tx.clone(), Arc::clone(&stop_flag))
        } else {
            None
        };

        let ax_focus = if is_accessibility_trusted() {
            AxFocusHandle::spawn(
                tx.clone(),
                Arc::clone(&stop_flag),
                Arc::clone(&last_active_pid),
            )
        } else {
            None
        };

        *guard = Some(MonitorHandles {
            observer: Some(observer),
            input_source_observer: Some(input_source_observer),
            event_tap,
            ax_focus,
            worker_thread: Some(worker_thread),
            stop_flag,
        });
        self.monitoring.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop_monitoring(&self) {
        self.monitoring.store(false, Ordering::SeqCst);
        if let Ok(mut injected) = self.injected_tx.lock() {
            *injected = None;
        }
        if let Some(flag) = self.active_stop_flag() {
            flag.store(true, Ordering::SeqCst);
        }
        let handles = self.handles.lock().ok().and_then(|mut guard| {
            if let Some(handles) = guard.as_ref() {
                handles.stop_flag.store(true, Ordering::SeqCst);
            }
            guard.take()
        });
        let Some(mut handles) = handles else {
            return;
        };

        handles.stop_flag.store(true, Ordering::SeqCst);

        if let Some(observer) = handles.observer.take() {
            run_on_main_async(move || {
                let token = observer;
                let workspace = NSWorkspace::sharedWorkspace();
                let center = workspace.notificationCenter();
                let raw: &AnyObject = token.0.as_ref();
                unsafe { center.removeObserver(raw) };
            });
        }

        if let Some(observer_context) = handles.input_source_observer.take() {
            run_on_main_async(move || unsafe {
                let observer_ptr = observer_context as *const c_void;
                let center = CFNotificationCenterGetDistributedCenter();
                CFNotificationCenterRemoveObserver(
                    center,
                    observer_ptr,
                    kTISNotifySelectedKeyboardInputSourceChanged,
                    ptr::null(),
                );
                drop(Box::from_raw(
                    observer_context as *mut InputSourceObserverContext,
                ));
            });
        }

        if let Some(mut event_tap) = handles.event_tap.take() {
            event_tap.stop();
        }
        if let Some(mut ax_focus) = handles.ax_focus.take() {
            ax_focus.stop();
        }
        if let Some(handle) = handles.worker_thread.take() {
            let _ = handle.join();
        }
        if let Ok(mut active_stop) = self.active_stop.lock() {
            if active_stop
                .as_ref()
                .is_some_and(|flag| Arc::ptr_eq(flag, &handles.stop_flag))
            {
                *active_stop = None;
            }
        }
    }

    fn is_monitoring(&self) -> bool {
        self.monitoring.load(Ordering::SeqCst)
    }

    fn has_key_listener(&self) -> bool {
        self.handles
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .as_ref()
                    .and_then(|handles| handles.event_tap.as_ref())
                    .map(EventTapHandle::is_alive)
            })
            .unwrap_or(false)
    }

    fn has_focus_listener(&self) -> bool {
        self.handles
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .as_ref()
                    .and_then(|handles| handles.ax_focus.as_ref())
                    .map(AxFocusHandle::is_alive)
            })
            .unwrap_or(false)
    }

    fn pushes_input_source_changes(&self) -> bool {
        true
    }

    fn inject_event(&self, event: PlatformEvent) {
        if let Ok(guard) = self.injected_tx.lock()
            && let Some(tx) = guard.as_ref()
        {
            let _ = tx.send(event);
        }
    }

    fn set_deadline_provider(&self, provider: Option<super::DeadlineProvider>) {
        if let Ok(mut guard) = self.deadline_provider.lock() {
            *guard = provider;
        }
    }
}

fn open_input_monitoring_settings() {
    open_system_settings_url(INPUT_MONITORING_SETTINGS_URL);
}

fn open_accessibility_settings() {
    open_system_settings_url(ACCESSIBILITY_SETTINGS_URL);
}

fn open_system_settings_url(url: &'static str) {
    run_on_main_async(move || {
        let url_str = NSString::from_str(url);
        if let Some(url) = NSURL::URLWithString(&url_str) {
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    });
}

fn request_permission_with<R, O>(request: R, open_settings: O) -> bool
where
    R: FnOnce() -> bool,
    O: FnOnce(),
{
    let granted = request();
    if !granted {
        open_settings();
    }
    granted
}

impl Drop for MacOsBackend {
    fn drop(&mut self) {
        self.stop_monitoring();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{
        CFDateCreate, CFNumberCreate, CFRelease, CFTypeRef, K_CF_NUMBER_SINT64_TYPE,
        CFURLCreateWithFileSystemPath, CFURLCreateWithFileSystemPathRelativeToBase,
        ACCESSIBILITY_SETTINGS_URL, CGPreflightListenEventAccess, EventTapHandle,
        INPUT_MONITORING_SETTINGS_URL, InputSourceObserverContext, MAIN_SWITCH_TIMEOUT,
        MacOsBackend, MainDispatchError, MonitorHandles, ObserverToken, PlatformBackend,
        cache_input_source_icon_uri_in_dir, cf_date_to_unix_ms, cf_number_to_u64,
        cf_url_to_file_path, create_cf_string, dispatch_and_wait, fnv1a64, fnv1a64_pair,
        handle_focused_pid_sample, is_macos_char_keycode, read_md_item_usage,
        request_permission_with, should_ignore_focus_app, unix_ms_from_cf_absolute_time,
    };
    use crate::model::AppEntry;
    use crate::platform::PlatformEvent;

    #[test]
    fn computes_stable_fnv1a_icon_hashes() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
        assert_eq!(fnv1a64_pair("abc", "def"), fnv1a64(b"abc\0def"));
    }

    #[test]
    fn resolves_relative_cf_url_to_absolute_file_path() {
        let base_path = create_cf_string(
            "/System/Library/Input Methods/SCIM.app/Contents/PlugIns/SCIM_Extension.appex/",
        );
        let relative_path = create_cf_string("Contents/Resources/pinyin.tiff");
        assert!(!base_path.is_null());
        assert!(!relative_path.is_null());

        let base_url =
            unsafe { CFURLCreateWithFileSystemPath(ptr::null(), base_path, 0, 1) };
        assert!(!base_url.is_null());
        let relative_url = unsafe {
            CFURLCreateWithFileSystemPathRelativeToBase(
                ptr::null(),
                relative_path,
                0,
                0,
                base_url,
            )
        };
        assert!(!relative_url.is_null());

        let resolved_path = unsafe { cf_url_to_file_path(relative_url) };
        assert_eq!(
            resolved_path.as_deref(),
            Some(
                "/System/Library/Input Methods/SCIM.app/Contents/PlugIns/SCIM_Extension.appex/Contents/Resources/pinyin.tiff"
            )
        );

        unsafe {
            CFRelease(relative_url);
            CFRelease(base_url);
            CFRelease(relative_path as CFTypeRef);
            CFRelease(base_path as CFTypeRef);
        }
    }

    #[test]
    fn caches_existing_system_input_source_icon_as_png() {
        let icon_path = "/System/Library/Input Methods/SCIM.app/Contents/PlugIns/SCIM_Extension.appex/Contents/Resources/pinyin.tiff";
        let cache_dir = std::env::temp_dir().join(format!(
            "switchinput-icon-test-{}-{}",
            std::process::id(),
            fnv1a64(b"cache_input_source_icon_uri_in_dir")
        ));
        let _ = fs::remove_dir_all(&cache_dir);

        if Path::new(icon_path).exists() {
            let input_id = "com.apple.inputmethod.SCIM";
            let icon_uri = cache_input_source_icon_uri_in_dir(&cache_dir, input_id, icon_path);
            let cached_icon_path = cache_dir.join(format!(
                "{:016x}@2x.png",
                fnv1a64_pair(input_id, icon_path)
            ));

            assert_eq!(
                icon_uri,
                Some(format!("file://{}", cached_icon_path.display()))
            );
            assert!(cached_icon_path.exists());
            let header = fs::read(&cached_icon_path).expect("Failed to read cached icon");
            assert!(header.starts_with(b"\x89PNG\r\n\x1a\n"));
        } else {
            assert_eq!(
                cache_input_source_icon_uri_in_dir(
                    &cache_dir,
                    "com.apple.inputmethod.SCIM",
                    icon_path
                ),
                None
            );
        }

        let _ = fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn filters_real_char_keycodes_only() {
        // Letters, digits, punctuation
        assert!(is_macos_char_keycode(0x00)); // A
        assert!(is_macos_char_keycode(0x12)); // 1
        assert!(is_macos_char_keycode(0x2B)); // Comma
        assert!(is_macos_char_keycode(0x32)); // Grave

        // Non-character keys excluded
        assert!(!is_macos_char_keycode(0x24)); // Return
        assert!(!is_macos_char_keycode(0x30)); // Tab
        assert!(!is_macos_char_keycode(0x31)); // Space
        assert!(!is_macos_char_keycode(0x33)); // Delete
        assert!(!is_macos_char_keycode(0x35)); // Escape
        assert!(!is_macos_char_keycode(0x37)); // Command
        assert!(!is_macos_char_keycode(0x39)); // CapsLock
        assert!(!is_macos_char_keycode(0x7B)); // LeftArrow
    }

    #[test]
    fn converts_mditem_usage_numbers_and_dates() {
        assert_eq!(unix_ms_from_cf_absolute_time(0.0), 978_307_200_000);
        assert_eq!(unix_ms_from_cf_absolute_time(10.0), 978_307_210_000);
        assert_eq!(unix_ms_from_cf_absolute_time(-978_307_200.0), 0);
        assert_eq!(unix_ms_from_cf_absolute_time(f64::NAN), 0);

        let count: i64 = 1234;
        let number = unsafe {
            CFNumberCreate(
                ptr::null(),
                K_CF_NUMBER_SINT64_TYPE,
                (&count as *const i64).cast(),
            )
        };
        assert!(!number.is_null());
        assert_eq!(cf_number_to_u64(number as CFTypeRef), 1234);
        unsafe { CFRelease(number as CFTypeRef) };

        let negative: i64 = -1;
        let negative_number = unsafe {
            CFNumberCreate(
                ptr::null(),
                K_CF_NUMBER_SINT64_TYPE,
                (&negative as *const i64).cast(),
            )
        };
        assert!(!negative_number.is_null());
        assert_eq!(cf_number_to_u64(negative_number as CFTypeRef), 0);
        unsafe { CFRelease(negative_number as CFTypeRef) };

        let date = unsafe { CFDateCreate(ptr::null(), 10.0) };
        assert!(!date.is_null());
        assert_eq!(cf_date_to_unix_ms(date as CFTypeRef), 978_307_210_000);
        unsafe { CFRelease(date as CFTypeRef) };

        assert_eq!(read_md_item_usage("/definitely/missing/switchinput.app"), (0, 0));
    }

    #[test]
    fn event_tap_rapid_start_and_stop_does_not_deadlock() {
        if !unsafe { CGPreflightListenEventAccess() } {
            return;
        }
        let started = Instant::now();
        for _ in 0..25 {
            let (tx, _rx) = mpsc::channel();
            let stop_flag = Arc::new(AtomicBool::new(false));
            let Some(mut tap) = EventTapHandle::spawn(tx, Arc::clone(&stop_flag)) else {
                panic!("event tap thread should spawn");
            };
            assert!(tap.is_alive());
            stop_flag.store(true, Ordering::SeqCst);
            tap.stop();
            assert!(!tap.is_alive());
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "rapid event tap start/stop took too long: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn failed_event_tap_creation_returns_none_instead_of_false_alive_handle() {
        let (tx, _rx) = mpsc::channel();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let handle = EventTapHandle::spawn_with_creator(tx, stop_flag, |_| ptr::null());
        assert!(handle.is_none());
    }

    #[test]
    fn invalidated_event_tap_port_exits_promptly_and_reports_not_alive() {
        if !unsafe { CGPreflightListenEventAccess() } {
            return;
        }
        let (tx, _rx) = mpsc::channel();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let mut tap = EventTapHandle::spawn(tx, stop_flag).expect("event tap should start");
        assert!(tap.is_alive());
        assert!(tap.invalidate_port_for_test());

        let deadline = Instant::now() + Duration::from_secs(1);
        while tap.is_alive() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !tap.is_alive(),
            "event tap must exit and report not alive after CFMachPortInvalidate"
        );
        tap.stop();
    }

    #[test]
    fn dispatch_and_wait_survives_busy_spell_and_cancels_cleanly_without_split_brain() {
        let busy_result = dispatch_and_wait(
            MAIN_SWITCH_TIMEOUT,
            None,
            |task| {
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(700));
                    task();
                });
            },
            || Ok::<_, String>("switched"),
        );
        assert_eq!(busy_result, Ok(Ok("switched")));

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let ran_after_cancel = Arc::new(AtomicBool::new(false));
        let ran_clone = Arc::clone(&ran_after_cancel);
        let cancel_clone = Arc::clone(&cancel_flag);
        let (tx_task, rx_task) = mpsc::channel::<Box<dyn FnOnce() + Send + 'static>>();
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            cancel_clone.store(true, Ordering::SeqCst);
        });
        let cancel_result = dispatch_and_wait(
            MAIN_SWITCH_TIMEOUT,
            Some(&cancel_flag),
            |task| {
                let _ = tx_task.send(task);
            },
            move || {
                ran_clone.store(true, Ordering::SeqCst);
                Ok::<_, String>(())
            },
        );
        cancel_thread.join().expect("cancel thread");
        assert_eq!(cancel_result, Err(MainDispatchError::Cancelled));
        rx_task.recv().expect("queued task")();
        assert!(!ran_after_cancel.load(Ordering::SeqCst));

        let running_result = dispatch_and_wait(
            Duration::from_millis(50),
            None,
            |task| {
                thread::spawn(move || {
                    task();
                });
            },
            || {
                thread::sleep(Duration::from_millis(120));
                Ok::<_, String>("completed-while-running")
            },
        );
        assert_eq!(running_result, Ok(Ok("completed-while-running")));

        let ran_after_timeout = Arc::new(AtomicBool::new(false));
        let ran_timeout_clone = Arc::clone(&ran_after_timeout);
        let (tx_late, rx_late) = mpsc::channel::<Box<dyn FnOnce() + Send + 'static>>();
        let timeout_result = dispatch_and_wait(
            Duration::from_millis(40),
            None,
            |task| {
                let _ = tx_late.send(task);
            },
            move || {
                ran_timeout_clone.store(true, Ordering::SeqCst);
                Ok::<_, String>(())
            },
        );
        assert_eq!(timeout_result, Err(MainDispatchError::Timeout));
        rx_late.recv().expect("late task")();
        assert!(!ran_after_timeout.load(Ordering::SeqCst));
    }

    #[test]
    fn background_select_input_source_returns_error_instead_of_fake_ok() {
        let backend = Arc::new(MacOsBackend::new());
        let started = Instant::now();
        let result = thread::spawn(move || {
            backend.select_input_source("com.invalid.disabled.ime")
        })
        .join()
        .expect("background thread join");
        assert!(
            result.is_err(),
            "expected Err for invalid input source on background thread, got {result:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "select_input_source should finish promptly, took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn stop_monitoring_from_background_thread_does_not_deadlock_when_main_queue_is_blocked() {
        use block2::RcBlock;
        use objc2_app_kit::{NSWorkspace, NSWorkspaceDidActivateApplicationNotification};
        use objc2_foundation::NSNotification;
        use std::ptr::NonNull;

        let backend = MacOsBackend::new();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let worker_stop = Arc::clone(&stop_flag);
        let worker_thread = thread::spawn(move || {
            while !worker_stop.load(Ordering::SeqCst) {
                let _ = rx.recv_timeout(Duration::from_millis(50));
            }
        });

        let workspace = NSWorkspace::sharedWorkspace();
        let center = workspace.notificationCenter();
        let block = RcBlock::new(|_notification: NonNull<NSNotification>| {});
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceDidActivateApplicationNotification),
                None,
                None,
                &block,
            )
        };
        let observer_context = Box::into_raw(Box::new(InputSourceObserverContext {
            tx,
            stop_flag: Arc::clone(&stop_flag),
        })) as usize;

        *backend.active_stop.lock().expect("active_stop lock") = Some(Arc::clone(&stop_flag));
        *backend.handles.lock().expect("handles lock") = Some(MonitorHandles {
            observer: Some(ObserverToken(token)),
            input_source_observer: Some(observer_context),
            event_tap: None,
            ax_focus: None,
            worker_thread: Some(worker_thread),
            stop_flag: Arc::clone(&stop_flag),
        });
        backend.monitoring.store(true, Ordering::SeqCst);

        let started = Instant::now();
        backend.stop_monitoring();
        assert!(!backend.is_monitoring());
        assert!(stop_flag.load(Ordering::SeqCst));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "stop_monitoring must not block waiting on main queue, took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn request_permission_opens_input_monitoring_settings_only_when_not_granted() {
        use objc2_foundation::{NSString, NSURL};

        let url_str = NSString::from_str(INPUT_MONITORING_SETTINGS_URL);
        assert!(
            NSURL::URLWithString(&url_str).is_some(),
            "settings deep link must parse as valid NSURL"
        );

        let mut opened = false;
        let denied = request_permission_with(
            || false,
            || {
                opened = true;
            },
        );
        assert!(!denied);
        assert!(opened);

        let mut opened_when_granted = false;
        let granted = request_permission_with(
            || true,
            || {
                opened_when_granted = true;
            },
        );
        assert!(granted);
        assert!(!opened_when_granted);
    }

    #[test]
    fn should_ignore_focus_app_filters_system_agents_and_allows_launchers() {
        use objc2_app_kit::NSApplicationActivationPolicy;

        assert!(should_ignore_focus_app(
            NSApplicationActivationPolicy::Prohibited,
            Some("com.example.App"),
            Some("/Applications/App.app"),
        ));
        assert!(should_ignore_focus_app(
            NSApplicationActivationPolicy::Regular,
            Some("com.tencent.inputmethod.wetype"),
            Some("/Library/Input Methods/WeType.app"),
        ));
        for bundle_path in [
            "/System/Library/Frameworks/Example.framework/XPCServices/Helper.xpc",
            "/Applications/Example.app/Contents/PlugIns/Extension.appex",
        ] {
            assert!(should_ignore_focus_app(
                NSApplicationActivationPolicy::Regular,
                Some("com.example.Helper"),
                Some(bundle_path),
            ));
        }
        for bundle_id in [
            "com.apple.TextInputMenuAgent",
            "com.apple.TextInputSwitcher",
            "com.apple.PressAndHold",
            "com.apple.dock",
            "com.apple.systemuiserver",
            "com.apple.controlcenter",
            "com.apple.notificationcenterui",
        ] {
            assert!(should_ignore_focus_app(
                NSApplicationActivationPolicy::Accessory,
                Some(bundle_id),
                Some("/System/Library/CoreServices/SystemApp.app"),
            ));
        }

        assert!(!should_ignore_focus_app(
            NSApplicationActivationPolicy::Regular,
            Some("com.apple.TextEdit"),
            Some("/System/Applications/TextEdit.app"),
        ));
        assert!(!should_ignore_focus_app(
            NSApplicationActivationPolicy::Accessory,
            Some("com.abueammar.tinycast"),
            Some("/Applications/Tinycast.app"),
        ));
        assert!(!should_ignore_focus_app(
            NSApplicationActivationPolicy::Accessory,
            Some("com.apple.Spotlight"),
            Some("/System/Library/CoreServices/Spotlight.app"),
        ));
        assert!(!should_ignore_focus_app(
            NSApplicationActivationPolicy::Accessory,
            Some("com.raycast.macos"),
            Some("/Applications/Raycast.app"),
        ));
    }

    #[test]
    fn handle_focused_pid_sample_emits_switches_and_preserves_last_active_pid() {
        let make_entry = |pid: i32| AppEntry {
            id: format!("com.example.app{pid}"),
            name: format!("App {pid}"),
            use_count: 0,
            last_used_ms: 0,
            icon_uri: None,
            is_running: true,
        };
        let last_active_pid = AtomicI32::new(100);
        let stop_flag = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();

        handle_focused_pid_sample(
            Some(100),
            &last_active_pid,
            &stop_flag,
            |_| panic!("lookup should not run for unchanged pid"),
            &tx,
        );
        assert!(rx.try_recv().is_err());

        let mut lookup_calls = 0;
        handle_focused_pid_sample(
            Some(200),
            &last_active_pid,
            &stop_flag,
            |pid| {
                lookup_calls += 1;
                Some(make_entry(pid))
            },
            &tx,
        );
        assert_eq!(lookup_calls, 1);
        assert_eq!(last_active_pid.load(Ordering::SeqCst), 200);
        match rx.try_recv().expect("launcher activation") {
            PlatformEvent::AppActivated(entry) => {
                assert_eq!(entry.id, "com.example.app200");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        handle_focused_pid_sample(
            Some(200),
            &last_active_pid,
            &stop_flag,
            |_| {
                lookup_calls += 1;
                Some(make_entry(200))
            },
            &tx,
        );
        assert_eq!(lookup_calls, 1);
        assert!(rx.try_recv().is_err());

        handle_focused_pid_sample(
            None,
            &last_active_pid,
            &stop_flag,
            |_| -> Option<AppEntry> { panic!("lookup should not run without focused pid") },
            &tx,
        );
        assert_eq!(last_active_pid.load(Ordering::SeqCst), 200);
        assert!(rx.try_recv().is_err());

        handle_focused_pid_sample(
            Some(300),
            &last_active_pid,
            &stop_flag,
            |_| None,
            &tx,
        );
        assert_eq!(last_active_pid.load(Ordering::SeqCst), 200);
        assert!(rx.try_recv().is_err());

        handle_focused_pid_sample(
            Some(100),
            &last_active_pid,
            &stop_flag,
            |pid| Some(make_entry(pid)),
            &tx,
        );
        assert_eq!(last_active_pid.load(Ordering::SeqCst), 100);
        match rx.try_recv().expect("return to regular app") {
            PlatformEvent::AppActivated(entry) => {
                assert_eq!(entry.id, "com.example.app100");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn request_accessibility_permission_opens_settings_only_when_not_granted() {
        use objc2_foundation::{NSString, NSURL};

        let url_str = NSString::from_str(ACCESSIBILITY_SETTINGS_URL);
        assert!(
            NSURL::URLWithString(&url_str).is_some(),
            "accessibility settings deep link must parse as valid NSURL"
        );

        let mut opened = false;
        let denied = request_permission_with(
            || false,
            || {
                opened = true;
            },
        );
        assert!(!denied);
        assert!(opened);

        let mut opened_when_granted = false;
        let granted = request_permission_with(
            || true,
            || {
                opened_when_granted = true;
            },
        );
        assert!(granted);
        assert!(!opened_when_granted);
    }
}
