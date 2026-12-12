//! Reading CPU, RAM, disk activity, disk space and network speed.

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::Instant;

use windows_sys::w;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::Performance::*;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::GetSystemTimes;

use crate::wide;

pub const N_METRICS: usize = 5;
pub const CPU: usize = 0;
pub const RAM: usize = 1;
pub const DISK: usize = 2;
pub const SPACE: usize = 3;
pub const NET: usize = 4;

pub struct MetricInfo {
    /// Name in the config file.
    pub key: &'static str,
    /// Name in the menu.
    pub label: &'static str,
    /// Short tag on the taskbar (disk space uses the drive letter instead).
    pub tag: &'static str,
    /// Icon in Segoe Fluent Icons, the font Windows draws its tray icons with.
    pub glyph: u16,
    /// Size the icon is drawn at, in logical px. 16 matches the tray's icons;
    /// a glyph that fills its whole box with dense lines (the globe) looks
    /// bigger than the rest at 16, so it's drawn a little smaller.
    pub icon_px: i32,
}

pub const METRICS: [MetricInfo; N_METRICS] = [
    MetricInfo { key: "cpu", label: "CPU", tag: "CPU", glyph: 0xEEA1, icon_px: 16 },          // processor chip
    MetricInfo { key: "ram", label: "RAM", tag: "RAM", glyph: 0xE964, icon_px: 16 },          // memory stick
    MetricInfo { key: "disk", label: "Disk activity", tag: "DSK", glyph: 0xEC59, icon_px: 16 }, // drive bay
    MetricInfo { key: "space", label: "Disk space", tag: "", glyph: 0xEB05, icon_px: 16 },    // pie chart
    MetricInfo { key: "net", label: "Network speed", tag: "NET", glyph: 0xE774, icon_px: 14 }, // globe
];

/// Text whose width a metric's value always takes at least, in the one-line
/// and icon layouts: room for two digits, so a value moving between one and
/// two digits doesn't push the rest of the strip back and forth.
pub fn reserve_text(i: usize) -> &'static str {
    if is_rate(i) {
        "00 KB/s"
    } else {
        "00%"
    }
}

/// Whether a metric is a speed (bytes per second) rather than a percentage.
pub fn is_rate(i: usize) -> bool {
    i == NET
}

/// The widest value each kind of metric shows, used to size its slot so the
/// text doesn't shift as values change.
pub fn widest_text(i: usize) -> &'static str {
    if is_rate(i) {
        "999 KB/s"
    } else {
        "100%"
    }
}

/// "0 KB/s", "45 KB/s", "1.2 MB/s", "56 MB/s", "1.1 GB/s" (1 KB = 1024 bytes).
pub fn format_rate(bytes_per_sec: f64) -> String {
    let kb = bytes_per_sec / 1024.0;
    if kb < 999.5 {
        return format!("{:.0} KB/s", kb);
    }
    let mb = kb / 1024.0;
    if mb < 9.95 {
        format!("{:.1} MB/s", mb)
    } else if mb < 999.5 {
        format!("{:.0} MB/s", mb)
    } else {
        format!("{:.1} GB/s", mb / 1024.0)
    }
}

#[derive(Default, Clone, Copy)]
pub struct Sample {
    /// Percent for CPU/RAM/disk metrics; bytes per second for NET
    /// (download + upload).
    pub value: [f64; N_METRICS],
    /// The two parts of NET, bytes per second, shown in the menu.
    pub down: f64,
    pub up: f64,
    pub ram_used: u64,
    pub ram_total: u64,
    pub space_used: u64,
    pub space_total: u64,
}

impl Sample {
    /// What the taskbar shows for metric `i`: "61%" or "1.2 MB/s".
    pub fn text(&self, i: usize) -> String {
        if is_rate(i) {
            format_rate(self.value[i])
        } else {
            format!("{:.0}%", self.value[i].clamp(0.0, 100.0))
        }
    }
}

pub struct Sampler {
    last_idle: u64,
    last_total: u64,
    /// Bytes received / sent so far on physical adapters, and when.
    net_last: Option<(u64, u64, Instant)>,
    pdh_query: isize,
    pdh_counter: isize,
    pdh_buf: Vec<u8>,
    drive: Vec<u16>,
    pub drive_label: String,
}

fn ft(f: &FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

impl Sampler {
    pub fn new() -> Self {
        let drive_label = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let mut s = Sampler {
            last_idle: 0,
            last_total: 0,
            net_last: None,
            pdh_query: 0,
            pdh_counter: 0,
            pdh_buf: Vec::new(),
            drive: wide(&format!("{drive_label}\\")),
            drive_label,
        };
        unsafe {
            if PdhOpenQueryW(null(), 0, &mut s.pdh_query) == 0 {
                if PdhAddEnglishCounterW(
                    s.pdh_query,
                    w!("\\PhysicalDisk(*)\\% Idle Time"),
                    0,
                    &mut s.pdh_counter,
                ) != 0
                {
                    s.pdh_counter = 0;
                }
                PdhCollectQueryData(s.pdh_query);
            }
        }
        s.cpu(); // prime the CPU delta
        s.network(); // and the network counters
        s
    }

    /// Total bytes (received, sent) on physical adapters that are up. Leaves
    /// out loopback, virtual switches and VPNs (not hardware) and the filter
    /// drivers stacked on a Wi-Fi adapter (which would count it twice).
    fn net_bytes() -> Option<(u64, u64)> {
        unsafe {
            let mut table: *mut MIB_IF_TABLE2 = null_mut();
            if GetIfTable2(&mut table) != 0 || table.is_null() {
                return None;
            }
            let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
            let (mut rx, mut tx) = (0u64, 0u64);
            for row in rows {
                let flags = row.InterfaceAndOperStatusFlags._bitfield;
                let hardware = flags & 0x1 != 0;
                let filter = flags & 0x2 != 0;
                let up = row.OperStatus == 1; // IfOperStatusUp
                if hardware && !filter && up {
                    rx = rx.wrapping_add(row.InOctets);
                    tx = tx.wrapping_add(row.OutOctets);
                }
            }
            FreeMibTable(table as *const _);
            Some((rx, tx))
        }
    }

    /// Download and upload speed in bytes per second since the last call.
    fn network(&mut self) -> (f64, f64) {
        let Some((rx, tx)) = Self::net_bytes() else { return (0.0, 0.0) };
        let now = Instant::now();
        let rates = match self.net_last {
            Some((prx, ptx, then)) => {
                let secs = now.duration_since(then).as_secs_f64().max(0.001);
                // A counter that went backwards (adapter reset/removed) reads as 0.
                (rx.saturating_sub(prx) as f64 / secs, tx.saturating_sub(ptx) as f64 / secs)
            }
            None => (0.0, 0.0),
        };
        self.net_last = Some((rx, tx, now));
        rates
    }

    fn cpu(&mut self) -> f64 {
        unsafe {
            let (mut idle, mut kernel, mut user) = (zeroed(), zeroed(), zeroed());
            if GetSystemTimes(&mut idle, &mut kernel, &mut user) == 0 {
                return 0.0;
            }
            let idle = ft(&idle);
            let total = ft(&kernel) + ft(&user); // kernel time includes idle
            let (di, dt) = (idle - self.last_idle, total - self.last_total);
            self.last_idle = idle;
            self.last_total = total;
            if dt == 0 {
                0.0
            } else {
                (100.0 * (1.0 - di as f64 / dt as f64)).clamp(0.0, 100.0)
            }
        }
    }

    /// Busiest physical disk's active time (100 - idle), like Task Manager.
    fn disk(&mut self) -> f64 {
        if self.pdh_counter == 0 {
            return 0.0;
        }
        unsafe {
            if PdhCollectQueryData(self.pdh_query) != 0 {
                return 0.0;
            }
            let fmt = PDH_FMT_DOUBLE | 0x8000 /* PDH_FMT_NOCAP100 */;
            let mut size = 0u32;
            let mut count = 0u32;
            let r = PdhGetFormattedCounterArrayW(
                self.pdh_counter,
                fmt,
                &mut size,
                &mut count,
                null_mut(),
            );
            if r != PDH_MORE_DATA as u32 || size == 0 {
                return 0.0;
            }
            if self.pdh_buf.len() < size as usize {
                self.pdh_buf.resize(size as usize, 0);
            }
            let items = self.pdh_buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(self.pdh_counter, fmt, &mut size, &mut count, items)
                != 0
            {
                return 0.0;
            }
            let mut busiest = 0.0f64;
            for i in 0..count as usize {
                let it = &*items.add(i);
                if is_total(it.szName) || it.FmtValue.CStatus != 0 {
                    continue;
                }
                let active = 100.0 - it.FmtValue.Anonymous.doubleValue;
                busiest = busiest.max(active);
            }
            busiest.clamp(0.0, 100.0)
        }
    }

    pub fn sample(&mut self) -> Sample {
        let mut s = Sample::default();
        s.value[CPU] = self.cpu();
        let (down, up) = self.network();
        s.down = down;
        s.up = up;
        s.value[NET] = down + up;
        unsafe {
            let mut m: MEMORYSTATUSEX = zeroed();
            m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut m) != 0 && m.ullTotalPhys > 0 {
                s.ram_total = m.ullTotalPhys;
                s.ram_used = m.ullTotalPhys - m.ullAvailPhys;
                s.value[RAM] = 100.0 * s.ram_used as f64 / s.ram_total as f64;
            }
            let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
            if GetDiskFreeSpaceExW(self.drive.as_ptr(), &mut avail, &mut total, &mut free) != 0
                && total > 0
            {
                s.space_total = total;
                s.space_used = total - free;
                s.value[SPACE] = 100.0 * s.space_used as f64 / total as f64;
            }
        }
        s.value[DISK] = self.disk();
        s
    }
}

unsafe fn is_total(name: *const u16) -> bool {
    if name.is_null() {
        return true;
    }
    let total: Vec<u16> = "_Total".encode_utf16().collect();
    for (i, c) in total.iter().enumerate() {
        if *name.add(i) != *c {
            return false;
        }
    }
    *name.add(total.len()) == 0
}
