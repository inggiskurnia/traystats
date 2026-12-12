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
    CUIAutomation, IUIAutomation, IUIAutomationCondition, TreeScope_Descendants, UIA_AutomationIdPropertyId,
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

    fn edges(&self, taskbar: *mut c_void) -> Option<(i32, i32)> {
        unsafe {
            let root = self.uia.ElementFromHandle(HWND(taskbar)).ok()?;
            let button = root.FindFirst(TreeScope_Descendants, &self.is_widgets).ok()?;
            let r = button.CurrentBoundingRectangle().ok()?;
            (r.right > r.left).then_some((r.left, r.right))
        }
    }
}

/// Starts the worker. It looks up the button every 5 s (every 2 s while it
/// hasn't been found in the first 90 s, while the taskbar is still loading),
/// or right away when woken through the channel, and posts `refresh_msg` to
/// `host` whenever the answer changes. It ends when the sender is dropped.
pub fn spawn_worker(host: isize, refresh_msg: u32, wake: Receiver<()>) {
    std::thread::spawn(move || {
        let Some(widgets) = Widgets::new() else { return };
        let started = Instant::now();
        let mut last = None;
        loop {
            let taskbar = unsafe { FindWindowW(w!("Shell_TrayWnd"), std::ptr::null()) };
            let edges = if taskbar.is_null() { None } else { widgets.edges(taskbar) };
            if edges != last {
                last = edges;
                *EDGES.lock().unwrap_or_else(|e| e.into_inner()) = edges;
                unsafe { PostMessageW(host as _, refresh_msg, 0, 0) };
            }
            let wait = if edges.is_none() && started.elapsed() < Duration::from_secs(90) { 2 } else { 5 };
            match wake.recv_timeout(Duration::from_secs(wait)) {
                Err(RecvTimeoutError::Disconnected) => return,
                _ => {}
            }
        }
    });
}

/// The latest known edges.
pub fn edges() -> Option<(i32, i32)> {
    *EDGES.lock().unwrap_or_else(|e| e.into_inner())
}
