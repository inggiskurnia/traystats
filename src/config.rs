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

// Starting with Windows (always on)
//
// A scheduled task with a sign-in trigger, not the registry Run key: Windows
// holds Run-key programs back after sign-in and starts them one by one (on a
// test laptop TrayStats came up 53 s after the taskbar). A sign-in task starts
// right away. The Run key is only a fallback if the task can't be created.

const RUN_KEY: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: *const u16 = w!("TrayStats");
const TASK_NAME: &str = "TrayStats";

fn set_run_key(on: bool) {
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

/// Runs schtasks.exe without flashing a console window; true if it succeeded.
fn schtasks(args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::var("SystemRoot")
        .map(|r| format!("{r}\\System32\\schtasks.exe"))
        .unwrap_or_else(|_| "schtasks.exe".into());
    std::process::Command::new(exe)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Creates (or replaces) the sign-in task for the current user. It runs at
/// normal priority, also on battery, with no time limit.
fn create_task() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let user = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(d), Ok(u)) => format!("{d}\\{u}"),
        (_, Ok(u)) => u,
        _ => return false,
    };
    let (user, exe) = (xml_escape(&user), xml_escape(&exe.display().to_string()));
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts TrayStats when you sign in.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
  </Settings>
  <Actions Context="Author"><Exec><Command>"{exe}"</Command></Exec></Actions>
</Task>
"#
    );
    // schtasks wants the file in the encoding the XML declares: UTF-16 LE.
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(xml.encode_utf16().flat_map(|c| c.to_le_bytes()));
    let path = std::env::temp_dir().join("traystats-task.xml");
    if std::fs::write(&path, bytes).is_err() {
        return false;
    }
    let ok = schtasks(&["/Create", "/TN", TASK_NAME, "/XML", &path.display().to_string(), "/F"]);
    let _ = std::fs::remove_file(&path);
    ok
}

/// Makes sure TrayStats starts when you sign in. Run on every start: it
/// (re)creates the sign-in task, so the task always points at this exe even
/// if it was moved, and removes the older Run-key entry. If the task can't be
/// created, the Run key is used instead so it still starts.
pub fn ensure_autostart() {
    set_run_key(!create_task());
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
