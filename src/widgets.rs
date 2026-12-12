//! Finds the taskbar's Widgets (weather) button. It is drawn by XAML inside
//! the taskbar and has no window of its own, so we ask UI Automation.

use std::ffi::c_void;

use windows::core::{BSTR, VARIANT};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCondition, TreeScope_Descendants, UIA_AutomationIdPropertyId,
};

pub struct Widgets {
    uia: IUIAutomation,
    is_widgets: IUIAutomationCondition,
}

impl Widgets {
    pub fn new() -> Option<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
            let id = VARIANT::from(BSTR::from("WidgetsButton"));
            let is_widgets = uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &id).ok()?;
            Some(Widgets { uia, is_widgets })
        }
    }

    /// Left and right edges of the Widgets button in screen pixels, or None
    /// when widgets are turned off.
    pub fn edges(&self, taskbar: *mut c_void) -> Option<(i32, i32)> {
        unsafe {
            let root = self.uia.ElementFromHandle(HWND(taskbar)).ok()?;
            let button = root.FindFirst(TreeScope_Descendants, &self.is_widgets).ok()?;
            let r = button.CurrentBoundingRectangle().ok()?;
            (r.right > r.left).then_some((r.left, r.right))
        }
    }
}
