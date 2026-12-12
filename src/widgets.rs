//! Finds the taskbar's Widgets (weather) button. It is drawn by XAML inside
//! the taskbar and has no window of its own, so we ask UI Automation.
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
    UIA_AutomationIdPropertyId,
};
use windows_sys::w;
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};

/// Latest Widgets button edges (left, right) in screen pixels, or None when
/// widgets are off or not found yet. Written by the worker, read by the app.
pub static EDGES: Mutex<Option<(i32, i32)>> = Mutex::new(None);

struct Widgets {
    uia: IUIAutomation,
    is_widgets: IUIAutomationCondition,
}

impl Widgets {
    fn new() -> Option<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
            let id = VARIANT::from(BSTR::from("WidgetsButton"));
            let is_widgets = uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &id).ok()?;
            Some(Widgets { uia, is_widgets })
        }
    }

    /// Searches the taskbar for the button (slow: walks Explorer's UI tree).
    fn find(&self, taskbar: *mut c_void) -> Option<IUIAutomationElement> {
        unsafe {
            let root = self.uia.ElementFromHandle(HWND(taskbar)).ok()?;
            root.FindFirst(TreeScope_Descendants, &self.is_widgets).ok()
        }
    }
}

/// The button's edges (quick: one property read). None if it's gone or empty.
fn edges_of(button: &IUIAutomationElement) -> Option<(i32, i32)> {
    let r = unsafe { button.CurrentBoundingRectangle() }.ok()?;
    (r.right > r.left).then_some((r.left, r.right))
}

/// Starts the worker. It keeps the button it found and reads its edges every
/// 250 ms, so the strip follows at once when the button grows (the weather
/// text appearing after sign-in) or shrinks. It searches for the button
/// again every 5 s (every 2 s while not found in the first 90 s), when the
/// old one stops answering, or right away when woken through the channel.
/// It posts `refresh_msg` to `host` whenever the edges change, and ends when
/// the sender is dropped.
pub fn spawn_worker(host: isize, refresh_msg: u32, wake: Receiver<()>) {
    std::thread::spawn(move || {
        let Some(widgets) = Widgets::new() else { return };
        let started = Instant::now();
        let mut button: Option<IUIAutomationElement> = None;
        let mut searched: Option<Instant> = None;
        let mut last = None;
        loop {
            let search_every = if button.is_none() && started.elapsed() < Duration::from_secs(90) { 2 } else { 5 };
            if searched.map_or(true, |t| t.elapsed() >= Duration::from_secs(search_every)) {
                let taskbar = unsafe { FindWindowW(w!("Shell_TrayWnd"), std::ptr::null()) };
                button = if taskbar.is_null() { None } else { widgets.find(taskbar) };
                searched = Some(Instant::now());
            }
            let edges = button.as_ref().and_then(edges_of);
            // The button stopped answering or is briefly empty while being
            // rebuilt (Explorer restarted?): keep the old edges and search
            // again on the next round. A real removal shows up then.
            let lost = edges.is_none() && button.is_some();
            if lost {
                button = None;
                searched = None;
            }
            if edges != last && !lost {
                last = edges;
                *EDGES.lock().unwrap_or_else(|e| e.into_inner()) = edges;
                unsafe { PostMessageW(host as _, refresh_msg, 0, 0) };
            }
            match wake.recv_timeout(Duration::from_millis(250)) {
                Err(RecvTimeoutError::Disconnected) => return,
                Ok(()) => searched = None,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    });
}

/// The latest known edges.
pub fn edges() -> Option<(i32, i32)> {
    *EDGES.lock().unwrap_or_else(|e| e.into_inner())
}
