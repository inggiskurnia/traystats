//! Settings file (%APPDATA%\TrayStats\config.ini) and the autostart entry.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::w;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::*;

use crate::metrics::{METRICS, N_METRICS};
use crate::wide;

pub const INTERVALS: [(u32, &str); 4] = [(500, "0.5 s"), (1000, "1 s"), (2000, "2 s"), (5000, "5 s")];

/// Where the text sits on the taskbar.
#[derive(Clone, Copy, PartialEq)]
pub enum Position {
    /// Just after the Widgets (weather) button.
    Left,
    /// Just before the notification area's `^`.
    Right,
}

/// How the text is arranged.
#[derive(Clone, Copy, PartialEq)]
pub enum Layout {
    /// Tag on top, percentage underneath, like the clock.
    Stacked,
    /// "CPU 7%  RAM 61%" on one line.
    OneLine,
    /// An icon in the tray's own icon style, then the percentage.
    Icons,
}

pub struct Config {
    pub enabled: [bool; N_METRICS],
    pub interval_ms: u32,
    pub position: Position,
    pub layout: Layout,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            enabled: [true, true, true, false, true],
            interval_ms: 1000,
            position: Position::Left,
            layout: Layout::Stacked,
        }
    }
}

fn config_path() -> Option<std::path::PathBuf> {
    std::env::var_os("APPDATA").map(|a| std::path::Path::new(&a).join("TrayStats").join("config.ini"))
}

impl Config {
    pub fn load() -> Self {
        let mut c = Config::default();
        let Some(text) = config_path().and_then(|p| std::fs::read_to_string(p).ok()) else {
            return c;
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k.trim() {
                "metrics" => {
                    let mut en = [false; N_METRICS];
                    for name in v.split(',') {
                        // Older versions had separate upload/download metrics.
                        let name = match name.trim() {
                            "up" | "down" => "net",
                            n => n,
                        };
                        if let Some(i) = METRICS.iter().position(|m| m.key == name) {
                            en[i] = true;
                        }
                    }
                    if en.iter().any(|&e| e) {
                        c.enabled = en;
                    }
                }
                "position" => c.position = if v.trim() == "right" { Position::Right } else { Position::Left },
                "layout" => {
                    c.layout = match v.trim() {
                        "oneline" => Layout::OneLine,
                        "icons" => Layout::Icons,
                        _ => Layout::Stacked,
                    }
                }
                "interval_ms" => {
                    if let Ok(ms) = v.trim().parse::<u32>() {
                        c.interval_ms = ms.clamp(250, 60_000);
                    }
                }
                _ => {}
            }
        }
        c
    }

    pub fn save(&self) {
        let Some(path) = config_path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let metrics: Vec<&str> =
            (0..N_METRICS).filter(|&i| self.enabled[i]).map(|i| METRICS[i].key).collect();
        let text = format!(
            "metrics={}\ninterval_ms={}\nposition={}\nlayout={}\n",
            metrics.join(","),
            self.interval_ms,
            if self.position == Position::Right { "right" } else { "left" },
            match self.layout {
                Layout::Stacked => "stacked",
                Layout::OneLine => "oneline",
                Layout::Icons => "icons",
            }
        );
        let _ = std::fs::write(path, text);
    }
}

const RUN_KEY: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: *const u16 = w!("TrayStats");

pub fn autostart_enabled() -> bool {
    unsafe {
        let mut size = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size)
            == ERROR_SUCCESS
    }
}

pub fn set_autostart(on: bool) {
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let data = wide(&format!("\"{}\"", exe.display()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_VALUE,
                REG_SZ,
                data.as_ptr() as *const c_void,
                (data.len() * 2) as u32,
            );
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
        }
    }
}

/// Whether the taskbar uses the light theme (dark text) rather than dark.
pub fn taskbar_is_light() -> bool {
    unsafe {
        let mut v = 0u32;
        let mut size = 4u32;
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut v as *mut u32 as *mut c_void,
            &mut size,
        ) == ERROR_SUCCESS
            && v != 0
    }
}
