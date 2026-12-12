//! TrayStats — a tiny Windows resource monitor that lives on the taskbar.
//!
//! Shows plain text such as `CPU 7%   RAM 61%   DSK 3%` just left of the
//! notification area, in the taskbar's own font, size and text colour.
//! Right-click the text to choose metrics, the update interval and autostart.

#![windows_subsystem = "windows"]

mod config;
mod metrics;
mod widgets;

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};

use windows_sys::core::PCWSTR;
use windows_sys::w;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use config::{ensure_autostart, taskbar_is_light, Config, Layout, Position, INTERVALS};
use metrics::*;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// `v` device-independent pixels at `dpi`.
fn px(v: i32, dpi: u32) -> i32 {
    (v * dpi as i32 + 48) / 96
}

// ---------------------------------------------------------------------------
// Text rendering
// ---------------------------------------------------------------------------

/// The Windows 11 taskbar draws its text (clock, "ENG", battery %) in
/// Segoe UI Variable at 12 px. One-line layout uses exactly that; the stacked
/// layout uses a small caption for the tag and a larger, semibold percentage.
const TEXT_FACE: &str = "Segoe UI Variable Text";
const DISPLAY_FACE: &str = "Segoe UI Variable Display";
const FONT_PX: i32 = 12;
const CAPTION_PX: i32 = 11;
const VALUE_PX: i32 = 16;
/// Caption lines are drawn at this brightness, so they read as secondary.
const CAPTION_GRAY: u32 = 0xB8;

unsafe fn make_font(face: &str, size: i32, weight: u32, dpi: u32) -> HFONT {
    let mut lf: LOGFONTW = zeroed();
    lf.lfHeight = -px(size, dpi);
    lf.lfWeight = weight as i32;
    lf.lfQuality = CLEARTYPE_QUALITY as _;
    let face = utf16(face);
    lf.lfFaceName[..face.len()].copy_from_slice(&face);
    CreateFontIndirectW(&lf)
}

/// Width of `s` in the font currently selected into `dc`.
unsafe fn text_width(dc: HDC, s: &[u16]) -> i32 {
    let mut sz: SIZE = zeroed();
    GetTextExtentPoint32W(dc, s.as_ptr(), s.len() as i32, &mut sz);
    sz.cx
}

/// Segoe Fluent Icons is the font Windows 11 draws its tray icons (Wi-Fi,
/// volume, battery) with, at 16 px. Windows 10 has the older MDL2 Assets.
const ICON_FACES: [&str; 2] = ["Segoe Fluent Icons", "Segoe MDL2 Assets"];
const ICON_PX: i32 = 16;

/// The first installed icon font (GDI silently substitutes a text font for a
/// missing face, which would draw boxes instead of icons).
unsafe fn make_icon_font(dc: HDC, size: i32, dpi: u32) -> HFONT {
    for face in ICON_FACES {
        let font = make_font(face, size, FW_NORMAL, dpi);
        let old = SelectObject(dc, font);
        let mut got = [0u16; 64];
        let n = GetTextFaceW(dc, got.len() as i32, got.as_mut_ptr());
        SelectObject(dc, old);
        if n > 0 && String::from_utf16_lossy(&got[..(n as usize - 1).min(63)]) == face {
            return font;
        }
        DeleteObject(font);
    }
    make_font(ICON_FACES[0], size, FW_NORMAL, dpi)
}

/// The distinct icon sizes the items use, largest first (at least one).
fn icon_sizes(items: &[Item]) -> Vec<i32> {
    let mut sizes: Vec<i32> = items.iter().map(|i| i.icon_px).collect();
    sizes.push(ICON_PX);
    sizes.sort_unstable_by(|a, b| b.cmp(a));
    sizes.dedup();
    sizes
}

/// What one metric shows.
#[derive(Debug)]
struct Item {
    tag: String,
    value: String,
    glyph: u16,
    /// Size the icon is drawn at (logical px), from `MetricInfo::icon_px`.
    icon_px: i32,
    /// The value always takes at least this text's width (one-line and icon
    /// layouts); "" for none.
    reserve: &'static str,
    /// The widest value this metric can show ("100%" or "999 KB/s"); its
    /// slot is sized for it so the strip doesn't jiggle as values change.
    widest: &'static str,
}

/// One piece of text to draw: its box, font (index into the font list),
/// alignment and brightness.
struct Run {
    rect: RECT,
    text: Vec<u16>,
    font: usize,
    align: u32,
    gray: u32,
}

/// Renders the strip: returns its width and premultiplied BGRA pixels
/// (top-down, `width * height`). Each metric gets a fixed-width slot sized
/// for "100%", so the text never shifts as values change.
///
/// `Stacked` puts a small caption tag above a larger percentage, centred in
/// a column. `OneLine` writes "CPU 7%  RAM 61%" in the taskbar's 12 px font.
/// `Icons` draws each metric like the battery: a tray-style icon, then "61%".
unsafe fn render(items: &[Item], height: i32, dpi: u32, light: bool, layout: Layout) -> (i32, Vec<u32>) {
    let dc = CreateCompatibleDC(null_mut());
    let fonts: Vec<HFONT> = match layout {
        Layout::Stacked => vec![
            make_font(TEXT_FACE, CAPTION_PX, FW_NORMAL, dpi),
            make_font(DISPLAY_FACE, VALUE_PX, FW_SEMIBOLD, dpi),
        ],
        Layout::OneLine => vec![make_font(TEXT_FACE, FONT_PX, FW_NORMAL, dpi)],
        // Text font, then one icon font per icon size in use (font index
        // 1 + position in `icon_sizes`).
        Layout::Icons => {
            let mut f = vec![make_font(TEXT_FACE, FONT_PX, FW_NORMAL, dpi)];
            for &size in &icon_sizes(items) {
                f.push(make_icon_font(dc, size, dpi));
            }
            f
        }
    };
    let old_font = SelectObject(dc, fonts[0]);
    let pad = px(4, dpi);
    let mut x = pad;
    let mut runs: Vec<Run> = Vec::new();
    let gap = match layout {
        Layout::Stacked => {
            let gap = px(12, dpi);
            let (cap_line, val_line) = (px(14, dpi), px(20, dpi));
            let top = ((height - cap_line - val_line) / 2).max(0);
            for Item { tag, value, widest, .. } in items {
                SelectObject(dc, fonts[1]);
                let slot = text_width(dc, &utf16(widest));
                let t = utf16(tag);
                SelectObject(dc, fonts[0]);
                let col = text_width(dc, &t).max(slot);
                let upper = RECT { left: x, top, right: x + col, bottom: top + cap_line };
                let lower = RECT { top: top + cap_line, bottom: top + cap_line + val_line, ..upper };
                runs.push(Run { rect: upper, text: t, font: 0, align: DT_CENTER, gray: CAPTION_GRAY });
                runs.push(Run { rect: lower, text: utf16(value), font: 1, align: DT_CENTER, gray: 0xFF });
                x += col + gap;
            }
            gap
        }
        Layout::OneLine => {
            let gap = px(8, dpi);
            let space = text_width(dc, &utf16(" "));
            // Like Icons: each value takes its own width so gaps are equal.
            for Item { tag, value, reserve, .. } in items {
                let slot = text_width(dc, &utf16(value)).max(text_width(dc, &utf16(reserve)));
                let t = utf16(tag);
                let tw = text_width(dc, &t);
                let row = RECT { left: x, top: 0, right: x + tw + space + slot, bottom: height };
                runs.push(Run { rect: row, text: t, font: 0, align: DT_LEFT, gray: 0xFF });
                let value_box = RECT { left: x + tw + space, ..row };
                runs.push(Run { rect: value_box, text: utf16(value), font: 0, align: DT_LEFT, gray: 0xFF });
                x += tw + space + slot + gap;
            }
            gap
        }
        // Measured against the tray's battery indicator ("[battery] 92%"):
        // 16 px icon, 3 px between icon and digits, ~12 px between items,
        // icon centred 1 px above the taskbar's middle and the 12 px digits
        // centred on the icon.
        Layout::Icons => {
            let gap = px(11, dpi);
            let sizes = icon_sizes(items);
            let icon_gap = px(3, dpi);
            let icon_lift = px(1, dpi);
            let text_lift = px(2, dpi);
            // Each value takes exactly its own width, so every gap between
            // metrics is the same (like the tray's battery "92%"); items after
            // a value shift a little when it gains or loses a digit.
            for Item { value, glyph, icon_px, reserve, .. } in items {
                let min_value = text_width(dc, &utf16(reserve));
                // The icon's box is as wide as the icon, so the gaps around a
                // smaller icon stay the same as around the others.
                let icon = px(*icon_px, dpi);
                let font = 1 + sizes.iter().position(|s| s == icon_px).unwrap_or(0);
                let icon_box = RECT { left: x, top: -icon_lift, right: x + icon, bottom: height - icon_lift };
                runs.push(Run { rect: icon_box, text: vec![*glyph], font, align: DT_CENTER, gray: 0xFF });
                let v = utf16(value);
                let vw = text_width(dc, &v).max(min_value);
                let vx = x + icon + icon_gap;
                let value_box = RECT { left: vx, top: -text_lift, right: vx + vw, bottom: height - text_lift };
                runs.push(Run { rect: value_box, text: v, font: 0, align: DT_LEFT, gray: 0xFF });
                x = vx + vw + gap;
            }
            gap
        }
    };
    let width = (x - gap + pad).max(1);
    (width, paint(dc, fonts, old_font, &runs, width, height, light))
}

/// Draws `runs` onto a `width` x `height` canvas and returns premultiplied
/// pixels in the taskbar's text colour. Frees `dc` and `fonts`.
unsafe fn paint(
    dc: HDC,
    fonts: Vec<HFONT>,
    old_font: HGDIOBJ,
    runs: &[Run],
    width: i32,
    height: i32,
    light: bool,
) -> Vec<u32> {
    let mut bmi: BITMAPINFO = zeroed();
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = width;
    bmi.bmiHeader.biHeight = -height;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    let mut bits: *mut c_void = null_mut();
    let dib = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    let old_bmp = SelectObject(dc, dib);
    let n = (width * height) as usize;
    let canvas = std::slice::from_raw_parts_mut(bits as *mut u32, n);
    canvas.fill(0);

    // White on black: each channel's brightness is the text's coverage.
    SetBkMode(dc, TRANSPARENT as _);
    for run in runs {
        SelectObject(dc, fonts[run.font]);
        SetTextColor(dc, run.gray * 0x0001_0101);
        let mut rc = run.rect;
        DrawTextW(dc, run.text.as_ptr(), run.text.len() as i32, &mut rc, run.align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    }
    GdiFlush();

    let mut out = Vec::with_capacity(n);
    for &p in canvas.iter() {
        let (r, g, b) = ((p >> 16) & 0xFF, (p >> 8) & 0xFF, p & 0xFF);
        let a = (r + g + b) / 3;
        // Alpha 1 instead of 0 keeps the whole strip clickable but invisible.
        out.push(match (a, light) {
            (0, _) => 0x0100_0000,
            (a, false) => (a << 24) | (a << 16) | (a << 8) | a, // white text
            (a, true) => a << 24,                              // black text
        });
    }

    SelectObject(dc, old_bmp);
    SelectObject(dc, old_font);
    DeleteObject(dib);
    for font in fonts {
        DeleteObject(font);
    }
    DeleteDC(dc);
    out
}

/// Renders the strip for a taskbar on the left or right of the screen: the
/// metrics in a column `width` wide, each its icon with the value centred
/// underneath (like the battery there: icon above "100%"). A rate such as
/// "1.2 MB/s" is too wide, so it goes on two lines, "1.2" over "MB/s".
/// Returns the height and the pixels. The layout setting doesn't apply here.
unsafe fn render_column(items: &[Item], width: i32, dpi: u32, light: bool) -> (i32, Vec<u32>) {
    let dc = CreateCompatibleDC(null_mut());
    let mut fonts = vec![make_font(TEXT_FACE, FONT_PX, FW_NORMAL, dpi)];
    let sizes = icon_sizes(items);
    for &size in &sizes {
        fonts.push(make_icon_font(dc, size, dpi));
    }
    let old_font = SelectObject(dc, fonts[0]);
    let pad = px(6, dpi);
    let icon_line = px(20, dpi);
    let text_line = px(15, dpi);
    let gap = px(10, dpi);
    let mut y = pad;
    let mut runs: Vec<Run> = Vec::new();
    for Item { value, glyph, icon_px, .. } in items {
        let font = 1 + sizes.iter().position(|s| s == icon_px).unwrap_or(0);
        let icon_box = RECT { left: 0, top: y, right: width, bottom: y + icon_line };
        runs.push(Run { rect: icon_box, text: vec![*glyph], font, align: DT_CENTER, gray: 0xFF });
        y += icon_line;
        let lines: Vec<&str> = match value.rsplit_once(' ') {
            Some((number, unit)) => vec![number, unit],
            None => vec![value.as_str()],
        };
        for line in lines {
            let line_box = RECT { left: 0, top: y, right: width, bottom: y + text_line };
            runs.push(Run { rect: line_box, text: utf16(line), font: 0, align: DT_CENTER, gray: 0xFF });
            y += text_line;
        }
        y += gap;
    }
    let height = (y - gap + pad).max(1);
    (height, paint(dc, fonts, old_font, &runs, width, height, light))
}

/// Puts premultiplied pixels on the layered window (which stays where it is).
unsafe fn present(hwnd: HWND, w: i32, h: i32, pixels: &[u32]) {
    let dc = CreateCompatibleDC(null_mut());
    let mut bmi: BITMAPINFO = zeroed();
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    let mut bits: *mut c_void = null_mut();
    let dib = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u32, pixels.len());
    let old = SelectObject(dc, dib);
    let size = SIZE { cx: w, cy: h };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    UpdateLayeredWindow(hwnd, null_mut(), null(), &size, dc, &src, 0, &blend, ULW_ALPHA);
    SelectObject(dc, old);
    DeleteObject(dib);
    DeleteDC(dc);
}

// ---------------------------------------------------------------------------
// Finding our spot on the taskbar
// ---------------------------------------------------------------------------

struct Spot {
    taskbar: HWND,
    /// The taskbar's edges.
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
    /// On the left or right of the screen instead of the bottom or top.
    vertical: bool,
    /// Where the notification area (the `^` button) starts: its left edge,
    /// or on a vertical taskbar its top edge.
    tray_start: i32,
    dpi: u32,
}

fn rect_of(hwnd: HWND) -> RECT {
    let mut r: RECT = unsafe { zeroed() };
    unsafe { GetWindowRect(hwnd, &mut r) };
    r
}

/// Where the strip goes on the primary taskbar, or None when there is no
/// taskbar.
///
/// Full screen, auto-hide and the like need no checks here: the strip is a
/// child of the taskbar, so it disappears and comes back together with it,
/// in the same frame. (Hiding it ourselves made it lag behind the taskbar
/// until the next tick.)
unsafe fn find_spot() -> Option<Spot> {
    let taskbar = FindWindowW(w!("Shell_TrayWnd"), null());
    if taskbar.is_null() {
        return None;
    }
    let tb = rect_of(taskbar);
    let vertical = tb.right - tb.left < tb.bottom - tb.top;

    let dpi = match GetDpiForWindow(taskbar) {
        0 => 96,
        d => d,
    };
    let tray = FindWindowExW(taskbar, null_mut(), w!("TrayNotifyWnd"), null());
    let r = if tray.is_null() { zeroed() } else { rect_of(tray) };
    let found = r.right > r.left && r.bottom > r.top;
    let tray_start = match (vertical, found) {
        (false, true) => r.left,
        (false, false) => tb.right - px(200, dpi),
        (true, true) => r.top,
        (true, false) => tb.bottom - px(250, dpi),
    };
    Some(Spot { taskbar, left: tb.left, right: tb.right, top: tb.top, bottom: tb.bottom, vertical, tray_start, dpi })
}

/// Where a strip `len` long goes along the taskbar: at `first` (the spot the
/// user chose) if it stays within `bounds` and at least `gap` clear of every
/// obstacle (the app buttons, the Widgets button), else at `second` on the
/// same terms, else nowhere. Windows doesn't know about the strip, so it lets
/// app buttons run under it; rather than cover them, the strip moves or hides.
fn place(first: i32, second: i32, len: i32, gap: i32, bounds: (i32, i32), obstacles: &[(i32, i32)]) -> Option<i32> {
    let fits = |pos: i32| {
        pos >= bounds.0
            && pos + len <= bounds.1
            && obstacles.iter().all(|&(a, b)| pos + len + gap <= a || pos >= b + gap)
    };
    [first, second].into_iter().find(|&pos| fits(pos))
}

#[cfg(test)]
mod tests {
    use super::place;

    // A bottom taskbar 1920 wide: Widgets 6..158, tray from 1676, a strip
    // 220 long. Left spot = 158 + 8 = 166, right spot = 1676 - 220 - 2 = 1454.
    const WIDGETS: (i32, i32) = (6, 158);
    const BOUNDS: (i32, i32) = (0, 1676);

    #[test]
    fn chosen_spot_when_apps_are_clear() {
        let apps = (700, 1220);
        assert_eq!(place(166, 1454, 220, 8, BOUNDS, &[apps, WIDGETS]), Some(166));
        assert_eq!(place(1454, 166, 220, 8, BOUNDS, &[apps, WIDGETS]), Some(1454));
    }

    #[test]
    fn other_spot_when_apps_reach_the_chosen_one() {
        // Apps reach left to 380: the left spot (166..386) would cover them.
        let apps = (380, 1100);
        assert_eq!(place(166, 1454, 220, 8, BOUNDS, &[apps, WIDGETS]), Some(1454));
        // And the other way round.
        let apps = (800, 1450);
        assert_eq!(place(1454, 166, 220, 8, BOUNDS, &[apps, WIDGETS]), Some(166));
    }

    #[test]
    fn hidden_when_neither_spot_is_clear() {
        let apps = (380, 1450);
        assert_eq!(place(166, 1454, 220, 8, BOUNDS, &[apps, WIDGETS]), None);
    }

    #[test]
    fn gap_must_stay_clear() {
        // The strip ends at 386; apps from 393 leave 7 px, less than the 8 px gap.
        assert_eq!(place(166, 166, 220, 8, BOUNDS, &[(393, 900)]), None);
        assert_eq!(place(166, 166, 220, 8, BOUNDS, &[(394, 900)]), Some(166));
    }

    #[test]
    fn not_over_the_widgets_button() {
        // Left-aligned taskbar: Widgets moved next to the tray, 1500..1646;
        // the spot before the tray would cover it, the one before Widgets not.
        let widgets = (1500, 1646);
        assert_eq!(place(1454, 1272, 220, 8, BOUNDS, &[(0, 600), widgets]), Some(1272));
    }

    #[test]
    fn side_taskbar_column() {
        // Left taskbar 1080 tall: Widgets 10..54, apps 408..673, tray from 836,
        // column 197 tall. Top spot 62; bottom spot 836 - 197 - 4 = 635.
        let (widgets, bounds) = ((10, 54), (0, 836));
        // Bottom chosen but only 163 px free: goes to the top.
        assert_eq!(place(635, 62, 197, 8, bounds, &[(408, 673), widgets]), Some(62));
        // A 137 px column fits at the bottom (836 - 137 - 4 = 695).
        assert_eq!(place(695, 62, 137, 8, bounds, &[(408, 673), widgets]), Some(695));
        // Many apps (100..800): nowhere.
        assert_eq!(place(635, 62, 197, 8, bounds, &[(100, 800), widgets]), None);
    }

    #[test]
    fn no_apps_known() {
        assert_eq!(place(166, 1454, 220, 8, BOUNDS, &[WIDGETS]), Some(166));
        assert_eq!(place(166, 1454, 220, 8, BOUNDS, &[]), Some(166));
    }
}

// ---------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------

const TIMER_ID: usize = 1;
const WM_REFRESH: u32 = WM_APP + 2;
const STRIP_CLASS: PCWSTR = w!("TrayStatsStrip");
const HOST_CLASS: PCWSTR = w!("TrayStatsHost");
const CMD_METRIC: u32 = 100;
const CMD_INTERVAL: u32 = 300;
const CMD_POSITION: u32 = 350;
const CMD_LAYOUT: u32 = 360;
const CMD_TASKMGR: u32 = 401;

/// The hidden host window, for the foreground hook to post to.
static HOST: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Two windows:
/// - `hwnd`, a hidden top-level window that owns the timer and the menu and
///   hears system broadcasts (settings changes, Explorer restarting);
/// - `strip`, the visible text, a child window *inside the taskbar*. Being
///   part of the taskbar keeps it in the taskbar's layer: when Start, search
///   or the quick settings open, Windows lifts the taskbar above every
///   always-on-top window, and a separate window would end up under it.
///   A child is destroyed with its parent, so it's recreated whenever the
///   taskbar is a new window (Explorer restarted).
///
/// Because Explorer's taskbar thread sometimes waits for our strip, this
/// thread must never block on anything slow: the UI Automation lookup of the
/// Widgets button and registering the startup task run on background
/// threads. (Doing them here hung Explorer at sign-in.)
struct App {
    hwnd: HWND,
    strip: HWND,
    cfg: Config,
    sampler: Sampler,
    last: Sample,
    light: bool,
    /// What is on screen now; we redraw only when this changes.
    drawn: String,
    shown: bool,
    taskbar_created: u32,
    hook: HWINEVENTHOOK,
    /// Wakes the Widgets worker for an immediate lookup.
    widgets_wake: std::sync::mpsc::Sender<()>,
    /// Hidden because neither spot has room without covering apps.
    parked: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` on the app state. Win32 calls such as SetWindowPos send messages
/// straight back into wndproc while we are still inside `f`; those nested
/// calls get None and fall through to default handling.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f))
}

fn gb(b: u64) -> f64 {
    b as f64 / (1024.0 * 1024.0 * 1024.0)
}

impl App {
    fn items(&self) -> Vec<Item> {
        (0..N_METRICS)
            .filter(|&i| self.cfg.enabled[i])
            .map(|i| {
                let tag = if i == SPACE { self.sampler.drive_label.clone() } else { METRICS[i].tag.to_string() };
                Item {
                    tag,
                    value: self.last.text(i),
                    glyph: METRICS[i].glyph,
                    icon_px: METRICS[i].icon_px,
                    reserve: reserve_text(i),
                    widest: widest_text(i),
                }
            })
            .collect()
    }

    fn tick(&mut self) {
        self.last = self.sampler.sample();
        self.update();
    }

    fn hide(&mut self) {
        if self.shown {
            unsafe { ShowWindow(self.strip, SW_HIDE) };
            self.shown = false;
        }
    }

    /// Makes sure the strip exists as a child of `taskbar` (the taskbar is a
    /// new window after Explorer restarts, and our old child died with the
    /// old one).
    fn ensure_strip(&mut self, taskbar: HWND) -> bool {
        unsafe {
            if !self.strip.is_null() && IsWindow(self.strip) != 0 {
                if GetParent(self.strip) == taskbar {
                    return true;
                }
                DestroyWindow(self.strip);
            }
            // Attach only to a taskbar that's answering: while Explorer is
            // still busy loading, try again next tick rather than wait.
            let mut res = 0usize;
            if SendMessageTimeoutW(taskbar, WM_NULL, 0, 0, SMTO_ABORTIFHUNG, 200, &mut res) == 0 {
                return false;
            }
            // NOPARENTNOTIFY: creating it doesn't send the taskbar a message
            // we'd have to wait on.
            self.strip = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY,
                STRIP_CLASS,
                w!("TrayStats"),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                0,
                0,
                taskbar,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            self.drawn.clear();
            self.shown = false;
            !self.strip.is_null()
        }
    }

    /// Redraws and repositions the strip if anything changed, and keeps it
    /// on top of the taskbar's own content.
    fn update(&mut self) {
        let Some(spot) = (unsafe { find_spot() }) else {
            self.hide();
            return;
        };
        if !self.ensure_strip(spot.taskbar) {
            return;
        }
        // Looked up by the background worker (see widgets.rs).
        let widget_edges = widgets::edges();
        let apps = widgets::apps();
        let items = self.items();
        let key = format!(
            "{items:?}|{}|{}|{:?}|{:?}|{}|{}|{}|{}|{}|{}|{}|{}",
            spot.dpi,
            self.light,
            widget_edges,
            apps,
            spot.tray_start,
            spot.left,
            spot.top,
            spot.right,
            spot.bottom,
            spot.vertical,
            self.cfg.position as u8,
            self.cfg.layout as u8
        );
        unsafe {
            if key != self.drawn || (!self.shown && !self.parked) {
                let gap = px(8, spot.dpi);
                let (w, h, pixels) = if spot.vertical {
                    let w = spot.right - spot.left;
                    let (h, pixels) = render_column(&items, w, spot.dpi, self.light);
                    (w, h, pixels)
                } else {
                    let h = spot.bottom - spot.top;
                    let (w, pixels) = render(&items, h, spot.dpi, self.light, self.cfg.layout);
                    (w, h, pixels)
                };
                // Everything below runs along the taskbar: x on a horizontal
                // one, y on a vertical one.
                let along = |(l, t, r, b): widgets::Edges| if spot.vertical { (t, b) } else { (l, r) };
                let (start, end) = if spot.vertical { (spot.top, spot.bottom) } else { (spot.left, spot.right) };
                let len = if spot.vertical { h } else { w };
                let mid = (start + end) / 2;
                let widgets_span = widget_edges.map(along);
                // The two spots: after Widgets (or near the start when it's
                // off), and just before the tray.
                let near_widgets = match widgets_span {
                    // Widgets near the start (centred taskbar): just after it.
                    Some((_, wend)) if wend < mid => wend + gap,
                    // Widgets near the tray (left-aligned taskbar): just before it.
                    Some((wstart, _)) => wstart - len - gap,
                    // Widgets turned off: near the start of the taskbar.
                    None => start + px(12, spot.dpi),
                };
                let near_tray = spot.tray_start - len - px(if spot.vertical { 4 } else { 2 }, spot.dpi);
                let (first, second) =
                    if self.cfg.position == Position::Right { (near_tray, near_widgets) } else { (near_widgets, near_tray) };
                let obstacles: Vec<(i32, i32)> = apps.map(along).into_iter().chain(widgets_span).collect();
                self.parked = false;
                match place(first, second, len, gap, (start, spot.tray_start), &obstacles) {
                    Some(pos) => {
                        let (x, y) = if spot.vertical { (spot.left, pos) } else { (pos, spot.top) };
                        // Child windows are placed in the taskbar's own coordinates.
                        let mut pt = POINT { x, y };
                        ScreenToClient(spot.taskbar, &mut pt);
                        SetWindowPos(self.strip, HWND_TOP, pt.x, pt.y, w, h, SWP_NOACTIVATE);
                        present(self.strip, w, h, &pixels);
                    }
                    // No room anywhere without covering apps: hide until
                    // something changes (apps close, a metric is turned off).
                    None => self.parked = true,
                }
                self.drawn = key;
            }
            if self.parked {
                self.hide();
                return;
            }
            // Stay above the taskbar's own content (its XAML layer is a
            // sibling child window).
            SetWindowPos(
                self.strip,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        self.shown = true;
    }

    fn build_menu(&self) -> HMENU {
        unsafe {
            let menu = CreatePopupMenu();
            let add = |m: HMENU, flags: u32, id: u32, text: &str| {
                let t = wide(text);
                AppendMenuW(m, flags, id as usize, t.as_ptr());
            };
            let s = &self.last;
            add(menu, MF_STRING | MF_GRAYED, 0, &format!("RAM  {:.1} / {:.1} GB", gb(s.ram_used), gb(s.ram_total)));
            add(
                menu,
                MF_STRING | MF_GRAYED,
                0,
                &format!("{}  {:.0} / {:.0} GB used", self.sampler.drive_label, gb(s.space_used), gb(s.space_total)),
            );
            add(
                menu,
                MF_STRING | MF_GRAYED,
                0,
                &format!("Network  ↓ {}   ↑ {}", format_rate(s.down), format_rate(s.up)),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());

            let count = self.cfg.enabled.iter().filter(|&&e| e).count();
            for i in 0..N_METRICS {
                let on = self.cfg.enabled[i];
                let mut flags = MF_STRING;
                if on {
                    flags |= MF_CHECKED;
                    if count == 1 {
                        flags |= MF_GRAYED; // keep at least one metric
                    }
                }
                let label = if i == SPACE {
                    format!("{} ({})", METRICS[i].label, self.sampler.drive_label)
                } else {
                    METRICS[i].label.to_string()
                };
                add(menu, flags, CMD_METRIC + i as u32, &label);
            }
            AppendMenuW(menu, MF_SEPARATOR, 0, null());

            let interval = CreatePopupMenu();
            for (j, (ms, name)) in INTERVALS.iter().enumerate() {
                let f = MF_STRING | if self.cfg.interval_ms == *ms { MF_CHECKED } else { 0 };
                add(interval, f, CMD_INTERVAL + j as u32, name);
            }
            let t = wide("Update every");
            AppendMenuW(menu, MF_POPUP, interval as usize, t.as_ptr());

            // On a taskbar at the side of the screen, Left and Right become
            // top and bottom, and only the column layout fits.
            let vertical = find_spot().is_some_and(|s| s.vertical);
            let names = if vertical {
                [(Position::Left, "Top, below Widgets"), (Position::Right, "Bottom, above tray icons")]
            } else {
                [(Position::Left, "Left, after Widgets"), (Position::Right, "Right, before tray icons")]
            };
            let position = CreatePopupMenu();
            for (j, (p, name)) in names.iter().enumerate() {
                let f = MF_STRING | if self.cfg.position == *p { MF_CHECKED } else { 0 };
                add(position, f, CMD_POSITION + j as u32, name);
            }
            let t = wide("Position");
            AppendMenuW(menu, MF_POPUP, position as usize, t.as_ptr());

            let layout = CreatePopupMenu();
            for (j, (l, name)) in [
                (Layout::Stacked, "Stacked (like the clock)"),
                (Layout::OneLine, "One line"),
                (Layout::Icons, "Icons (like Wi-Fi and battery)"),
            ]
            .iter()
            .enumerate()
            {
                let f = MF_STRING | if self.cfg.layout == *l { MF_CHECKED } else { 0 };
                add(layout, f, CMD_LAYOUT + j as u32, name);
            }
            let t = wide(if vertical { "Layout (bottom or top taskbar)" } else { "Layout" });
            AppendMenuW(menu, MF_POPUP | if vertical { MF_GRAYED } else { 0 }, layout as usize, t.as_ptr());

            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            // No Exit: like the battery indicator, it's part of the taskbar.
            add(menu, MF_STRING, CMD_TASKMGR, "Open Task Manager");
            menu
        }
    }

    fn command(&mut self, cmd: u32) {
        match cmd {
            c if (CMD_METRIC..CMD_METRIC + N_METRICS as u32).contains(&c) => {
                let i = (c - CMD_METRIC) as usize;
                let count = self.cfg.enabled.iter().filter(|&&e| e).count();
                if !(self.cfg.enabled[i] && count == 1) {
                    self.cfg.enabled[i] = !self.cfg.enabled[i];
                }
            }
            c if (CMD_INTERVAL..CMD_INTERVAL + INTERVALS.len() as u32).contains(&c) => {
                self.cfg.interval_ms = INTERVALS[(c - CMD_INTERVAL) as usize].0;
                unsafe { SetTimer(self.hwnd, TIMER_ID, self.cfg.interval_ms, None) };
            }
            c if c == CMD_POSITION || c == CMD_POSITION + 1 => {
                self.cfg.position = if c == CMD_POSITION { Position::Left } else { Position::Right };
                let _ = self.widgets_wake.send(());
            }
            c if (CMD_LAYOUT..CMD_LAYOUT + 3).contains(&c) => {
                self.cfg.layout = [Layout::Stacked, Layout::OneLine, Layout::Icons][(c - CMD_LAYOUT) as usize];
            }
            _ => return,
        }
        self.cfg.save();
        self.update();
    }
}

unsafe fn open_taskmgr() {
    ShellExecuteW(null_mut(), w!("open"), w!("taskmgr.exe"), null(), null(), SW_SHOWNORMAL);
}

unsafe fn show_menu(hwnd: HWND) {
    // Build the menu, then release the borrow: TrackPopupMenu runs a modal
    // loop that keeps delivering WM_TIMER to us while the menu is open.
    let Some(menu) = with_app(|a| a.build_menu()) else { return };
    let mut pt: POINT = zeroed();
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        hwnd,
        null(),
    );
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
    // Task Manager runs outside the borrow: it can re-enter wndproc.
    match cmd as u32 {
        0 => {}
        CMD_TASKMGR => open_taskmgr(),
        c => {
            with_app(|a| a.command(c));
        }
    }
}

/// Any window coming to the front (the taskbar included, or a game going
/// full screen) may change whether and where we should be shown.
unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    let hwnd = HOST.load(Ordering::Relaxed);
    if !hwnd.is_null() {
        PostMessageW(hwnd, WM_REFRESH, 0, 0);
    }
}

/// The visible strip inside the taskbar: only handles the mouse.
unsafe extern "system" fn strip_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_RBUTTONUP => {
            show_menu(HOST.load(Ordering::Relaxed));
            0
        }
        WM_LBUTTONDBLCLK => {
            open_taskmgr();
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// The hidden host window: timer, menu commands and system broadcasts.
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            with_app(|a| a.tick());
            0
        }
        WM_REFRESH => {
            with_app(|a| a.update());
            0
        }
        WM_SETTINGCHANGE | WM_DISPLAYCHANGE | WM_DPICHANGED => {
            with_app(|a| {
                a.light = taskbar_is_light();
                a.drawn.clear();
                let _ = a.widgets_wake.send(());
                a.update();
            });
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_DESTROY => {
            with_app(|a| {
                if !a.hook.is_null() {
                    UnhookWinEvent(a.hook);
                }
                // Our child lives in Explorer's taskbar: take it out.
                if !a.strip.is_null() && IsWindow(a.strip) != 0 {
                    DestroyWindow(a.strip);
                }
            });
            PostQuitMessage(0);
            0
        }
        _ => {
            let tc = with_app(|a| a.taskbar_created).unwrap_or(0);
            if tc != 0 && msg == tc {
                // Explorer restarted: the taskbar is a new window.
                with_app(|a| {
                    a.drawn.clear();
                    a.update();
                });
                return 0;
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
    }
}

/// `traystats --preview out.bmp RRGGBB`: renders sample strips over the given
/// background colour (dark text and light text, 100% and 150% scale) so the
/// drawing can be checked without touching the taskbar.
unsafe fn preview(path: &str, bg_hex: &str) {
    let bg = u32::from_str_radix(bg_hex, 16).unwrap_or(0x202020);
    let mut sample = Sample::default();
    sample.value = [5.0, 66.0, 2.0, 71.0, 2.0 * 1024.0];
    let items: Vec<Item> = ["CPU", "RAM", "DSK", "C:", "NET"]
        .iter()
        .enumerate()
        .map(|(i, tag)| Item {
            tag: tag.to_string(),
            value: sample.text(i),
            glyph: METRICS[i].glyph,
            icon_px: METRICS[i].icon_px,
            reserve: reserve_text(i),
            widest: widest_text(i),
        })
        .collect();
    let mut strips = Vec::new();
    // The three 100%-scale dark strips first (48 px each), then the rest.
    for (dpi, light, layout) in [
        (96, false, Layout::Stacked),
        (96, false, Layout::OneLine),
        (96, false, Layout::Icons),
        (144, false, Layout::Stacked),
        (96, true, Layout::Stacked),
        (144, false, Layout::Icons),
        (96, true, Layout::Icons),
    ] {
        let h = px(48, dpi);
        let (w, p) = render(&items, h, dpi, light, layout);
        strips.push((w, h, light, p));
    }
    let width = strips.iter().map(|s| s.0).max().unwrap_or(1);
    let height: i32 = strips.iter().map(|s| s.1).sum();
    let mut sheet = vec![0u32; (width * height) as usize];
    let mut y0 = 0;
    for (w, h, light, p) in strips {
        let back = if light { 0xF3F3F3 } else { bg };
        for y in 0..h {
            for x in 0..width {
                let s = if x < w { p[(y * w + x) as usize] } else { 0 };
                let a = s >> 24;
                let blend = |shift: u32| {
                    let src = (s >> shift) & 0xFF; // premultiplied
                    let dst = (back >> shift) & 0xFF;
                    (src + dst * (255 - a) / 255).min(255) << shift
                };
                sheet[((y0 + y) * width + x) as usize] = 0xFF00_0000 | blend(16) | blend(8) | blend(0);
            }
        }
        y0 += h;
    }
    let data_len = (width * height * 4) as u32;
    let mut f = Vec::with_capacity(54 + data_len as usize);
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&(54 + data_len).to_le_bytes());
    f.extend_from_slice(&0u32.to_le_bytes());
    f.extend_from_slice(&54u32.to_le_bytes());
    f.extend_from_slice(&40u32.to_le_bytes());
    f.extend_from_slice(&width.to_le_bytes());
    f.extend_from_slice(&(-height).to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&32u16.to_le_bytes());
    f.extend_from_slice(&[0u8; 24]);
    for p in sheet {
        f.extend_from_slice(&p.to_le_bytes());
    }
    let _ = std::fs::write(path, f);
}

fn main() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let args: Vec<String> = std::env::args().collect();
        // `--dump out.txt [seconds]`: write one line of readings per second,
        // for checking the numbers without the taskbar.
        if args.len() >= 3 && args[1] == "--dump" {
            let secs: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(5);
            let mut sampler = Sampler::new();
            let mut out = String::new();
            for _ in 0..secs {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let s = sampler.sample();
                let line: Vec<String> = (0..N_METRICS).map(|i| format!("{}={}", METRICS[i].key, s.text(i))).collect();
                out += &format!("{}  rx_Bps={:.0} tx_Bps={:.0}\n", line.join(" "), s.down, s.up);
            }
            let _ = std::fs::write(&args[2], out);
            return;
        }
        if args.len() >= 3 && args[1] == "--preview" {
            preview(&args[2], args.get(3).map(|s| s.as_str()).unwrap_or("202020"));
            return;
        }

        // One instance only.
        CreateMutexW(null(), 0, w!("Local\\TrayStats.SingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }

        let hinst = GetModuleHandleW(null());
        let mut wc: WNDCLASSW = zeroed();
        wc.hInstance = hinst;
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        // The strip: a layered child of the taskbar; per-pixel alpha lets
        // the text sit directly on the taskbar's own background.
        wc.style = CS_DBLCLKS;
        wc.lpfnWndProc = Some(strip_proc);
        wc.lpszClassName = STRIP_CLASS;
        RegisterClassW(&wc);
        // The host: hidden, never shown.
        wc.style = 0;
        wc.lpfnWndProc = Some(wndproc);
        wc.lpszClassName = HOST_CLASS;
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            HOST_CLASS,
            w!("TrayStats"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            return;
        }
        HOST.store(hwnd, Ordering::Relaxed);

        let cfg = Config::load();
        let interval = cfg.interval_ms;
        let (widgets_wake, wake_rx) = std::sync::mpsc::channel();
        widgets::spawn_worker(hwnd as isize, WM_REFRESH, wake_rx);
        let hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            null_mut(),
            Some(on_foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let app = App {
            hwnd,
            strip: null_mut(),
            cfg,
            sampler: Sampler::new(),
            last: Sample::default(),
            light: taskbar_is_light(),
            drawn: String::new(),
            shown: false,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            hook,
            widgets_wake,
            parked: false,
        };
        APP.with(|a| *a.borrow_mut() = Some(app));
        with_app(|a| a.tick());
        SetTimer(hwnd, TIMER_ID, interval, None);
        // Always start at sign-in. On a background thread (it runs
        // schtasks.exe), and a minute in, so it stays out of the way while
        // Windows is still busy signing in.
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(60));
            ensure_autostart();
        });

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        APP.with(|a| a.borrow_mut().take());
    }
}
