//! Finds the taskbar's Widgets (weather) button, and on a taskbar at the side
//! of the screen also where the Start and app buttons are. They are drawn by
//! XAML inside the taskbar and have no windows of their own, so we ask UI
//! Automation.
//!
//! This runs on its own background thread, never on the thread that owns the
//! strip. A UI Automation query is answered by Explorer's taskbar thread, and
//! that same thread sometimes has to wait for our strip (it's a child window
//! of the taskbar). Asking from the strip's thread made the two wait on each
//! other at sign-in, until Windows killed Explorer as hung.

use std::ffi::c_void;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{BSTR, VARIANT};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement, TreeScope_Descendants,
    UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId,
};
use windows_sys::w;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect, PostMessageW};

/// Latest Widgets button rectangle (left, top, right, bottom) in screen
/// pixels, or None when widgets are off or not found yet. Written by the worker, read by the app.
pub static EDGES: Mutex<Option<Edges>> = Mutex::new(None);

/// left, top, right, bottom.
pub type Edges = (i32, i32, i32, i32);

/// On a vertical taskbar: the rectangle around the Start button and all app
/// buttons, so the strip can stay clear of them. None on a horizontal one.
pub static APPS: Mutex<Option<Edges>> = Mutex::new(None);

struct Widgets {
    uia: IUIAutomation,
    is_widgets: IUIAutomationCondition,
    /// The Start button or an app button.
    is_app: IUIAutomationCondition,
}

impl Widgets {
    fn new() -> Option<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
            let id = VARIANT::from(BSTR::from("WidgetsButton"));
            let is_widgets = uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &id).ok()?;
            let start = VARIANT::from(BSTR::from("StartButton"));
            let app = VARIANT::from(BSTR::from("Taskbar.TaskListButtonAutomationPeer"));
            let is_app = uia
                .CreateOrCondition(
                    &uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &start).ok()?,
                    &uia.CreatePropertyCondition(UIA_ClassNamePropertyId, &app).ok()?,
                )
                .ok()?;
            Some(Widgets { uia, is_widgets, is_app })
        }
    }

    /// Searches the taskbar for the button (slow: walks Explorer's UI tree).
    fn find(&self, taskbar: *mut c_void) -> Option<IUIAutomationElement> {
        unsafe {
            let root = self.uia.ElementFromHandle(HWND(taskbar)).ok()?;
            root.FindFirst(TreeScope_Descendants, &self.is_widgets).ok()
        }
    }

    /// The rectangle around the Start and app buttons, or None if none found.
    fn apps(&self, taskbar: *mut c_void) -> Option<Edges> {
        unsafe {
            let root = self.uia.ElementFromHandle(HWND(taskbar)).ok()?;
            let all = root.FindAll(TreeScope_Descendants, &self.is_app).ok()?;
            let mut span: Option<Edges> = None;
            for i in 0..all.Length().ok()? {
                let Some((l, t, r, b)) = all.GetElement(i).ok().as_ref().and_then(edges_of) else { continue };
                span = Some(match span {
                    None => (l, t, r, b),
                    Some((sl, st, sr, sb)) => (sl.min(l), st.min(t), sr.max(r), sb.max(b)),
                });
            }
            span
        }
    }
}

/// The button's rectangle (quick: one property read). None if it's gone or empty.
fn edges_of(button: &IUIAutomationElement) -> Option<Edges> {
    let r = unsafe { button.CurrentBoundingRectangle() }.ok()?;
    (r.right > r.left && r.bottom > r.top).then_some((r.left, r.top, r.right, r.bottom))
}

/// Starts the worker. It keeps the button it found and reads its edges every
/// 250 ms, so the strip follows at once when the button grows (the weather
/// text appearing after sign-in) or shrinks. It searches for the button
/// again every 5 s (every 2 s while not found in the first 90 s), when the
/// old one stops answering, or right away when woken through the channel.
/// While an auto-hiding taskbar is hidden it does nothing and keeps the last
/// edges, and searches right away once the taskbar is fully back on screen.
/// It posts `refresh_msg` to `host` whenever the edges change, and ends when
/// the sender is dropped.
pub fn spawn_worker(host: isize, refresh_msg: u32, wake: Receiver<()>) {
    std::thread::spawn(move || {
        let Some(widgets) = Widgets::new() else { return };
        let started = Instant::now();
        let mut button: Option<IUIAutomationElement> = None;
        let mut searched: Option<Instant> = None;
        let mut last = None;
        let mut was_hidden = false;
        let mut apps_checked: Option<Instant> = None;
        let mut last_apps: Option<Edges> = None;
        loop {
            let taskbar = unsafe { FindWindowW(w!("Shell_TrayWnd"), std::ptr::null()) };
            // An auto-hiding taskbar that's hidden or sliding reports no
            // Widgets button: keep the last position (don't jump to "Widgets
            // off") and look again the moment it's fully back on screen.
            if !taskbar.is_null() && !fully_on_screen(taskbar) {
                was_hidden = true;
            } else {
                if was_hidden {
                    was_hidden = false;
                    if button.as_ref().and_then(edges_of).is_none() {
                        searched = None;
                    }
                }
                tick(&widgets, taskbar, started, &mut button, &mut searched, &mut last, host, refresh_msg);
                // Where the apps are, once a second, only on a vertical
                // taskbar (there's room for the strip beside them otherwise).
                let vertical = !taskbar.is_null() && is_vertical(taskbar);
                if apps_checked.map_or(true, |t| t.elapsed() >= Duration::from_secs(1)) || !vertical {
                    let apps = if vertical { widgets.apps(taskbar) } else { None };
                    apps_checked = Some(Instant::now());
                    if apps != last_apps {
                        last_apps = apps;
                        *APPS.lock().unwrap_or_else(|e| e.into_inner()) = apps;
                        unsafe { PostMessageW(host as _, refresh_msg, 0, 0) };
                    }
                }
            }
            match wake.recv_timeout(Duration::from_millis(250)) {
                Err(RecvTimeoutError::Disconnected) => return,
                Ok(()) => searched = None,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    });
}

fn is_vertical(hwnd: *mut c_void) -> bool {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetWindowRect(hwnd, &mut r) };
    r.right - r.left < r.bottom - r.top
}

/// Whether the window lies entirely on its monitor (an auto-hidden taskbar
/// sits mostly off the screen edge).
fn fully_on_screen(hwnd: *mut c_void) -> bool {
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut r) == 0 {
            return true;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi) == 0 {
            return true;
        }
        let m = mi.rcMonitor;
        r.left >= m.left && r.top >= m.top && r.right <= m.right && r.bottom <= m.bottom
    }
}

/// One round of the worker while the taskbar is on screen.
#[allow(clippy::too_many_arguments)]
fn tick(
    widgets: &Widgets,
    taskbar: *mut c_void,
    started: Instant,
    button: &mut Option<IUIAutomationElement>,
    searched: &mut Option<Instant>,
    last: &mut Option<Edges>,
    host: isize,
    refresh_msg: u32,
) {
    let search_every = if button.is_none() && started.elapsed() < Duration::from_secs(90) { 2 } else { 5 };
    if searched.map_or(true, |t| t.elapsed() >= Duration::from_secs(search_every)) {
        *button = if taskbar.is_null() { None } else { widgets.find(taskbar) };
        *searched = Some(Instant::now());
    }
    let edges = button.as_ref().and_then(edges_of);
    // The button stopped answering or is briefly empty while being
    // rebuilt (Explorer restarted?): keep the old edges and search
    // again on the next round. A real removal shows up then.
    let lost = edges.is_none() && button.is_some();
    if lost {
        *button = None;
        *searched = None;
    }
    if edges != *last && !lost {
        *last = edges;
        *EDGES.lock().unwrap_or_else(|e| e.into_inner()) = edges;
        unsafe { PostMessageW(host as _, refresh_msg, 0, 0) };
    }
}

/// The latest known Widgets button rectangle.
pub fn edges() -> Option<Edges> {
    *EDGES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The latest known Start-and-apps rectangle (vertical taskbar only).
pub fn apps() -> Option<Edges> {
    *APPS.lock().unwrap_or_else(|e| e.into_inner())
}
