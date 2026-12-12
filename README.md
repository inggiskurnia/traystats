# TrayStats

A tiny Windows 11 resource monitor written in Rust. It shows plain text on the taskbar, right after the Widgets
(weather) button, or, if you choose, just left of the `^`:

```
CPU  RAM  DSK
 7%  61%   3%
```

Each percentage is the large line (Segoe UI Variable Display, 16 px semibold). Its tag sits above it as a
small, slightly dimmer caption (11 px).
**Layout → One line** gives `CPU 7%  RAM 61%  DSK 3%` instead.

The text uses the taskbar's own font family (Segoe UI Variable, scaled for DPI; one-line layout uses the clock's 12 px) and its text colour: white on
a dark taskbar, black on a light one. There are no icons or backgrounds.

- **CPU**: total CPU usage
- **RAM**: physical memory in use
- **DSK**: active time of the busiest physical disk (like Task Manager)
- **C:**: used space on the system drive (off by default)
- **NET**: network speed, download and upload together, such as `45 KB/s` or `1.2 MB/s` (1 KB = 1024 bytes).
  The right-click menu shows the two parts separately. The speed is summed over the physical network adapters that are connected. Loopback, VPN and virtual
  switches (Hyper-V, WSL) are left out, and so are the filter drivers that would count Wi-Fi twice.

## Use

Run `dist\traystats.exe`. Right-click the text to:

- see RAM and disk-space totals in GB
- tick which metrics are shown (at least one stays on)
- set the update interval (0.5 / 1 / 2 / 5 s)
- choose the **Layout**: **Stacked (like the clock)** (default), **One line**, or **Icons (like Wi-Fi and battery)**.
  Icons draws a processor, memory-stick, drive-bay or pie icon before each percentage, laid out like the tray's
  battery indicator: a 16 px icon from Segoe Fluent Icons (the font Windows 11 draws its tray icons with;
  Segoe MDL2 Assets on Windows 10), 3 px of space, then the percentage in the taskbar's 12 px text.
- choose the **Position**: **Left, after Widgets** (default) or **Right, before tray icons**
- turn on **Start with Windows** (HKCU Run key)
- open Task Manager, or exit

Double-click the text to open Task Manager. Settings are saved in `%APPDATA%\TrayStats\config.ini`.

## How it sits on the taskbar

Windows 11 doesn't let apps add text to the taskbar (deskbands were removed), and tray icons are fixed
16×16 squares. So TrayStats places a small transparent window *inside* the taskbar, as a child window of
`Shell_TrayWnd`, lined up with either the Widgets button or the notification area (`TrayNotifyWnd`).

Being part of the taskbar matters: when Start, search or quick settings open, Windows lifts the taskbar above
every always-on-top window, so a separate window would disappear under it. As a child it moves with the
taskbar and stays visible, just like the battery and clock. Layered (see-through) child windows need a
Windows 8+ app manifest, which `build.rs` embeds with the `embed-manifest` crate. A hidden top-level window
runs the timer and menu, and recreates the strip if Explorer restarts (which destroys the taskbar's children).

The Widgets button has no window of its own, so its position comes from UI Automation (the `windows` crate),
checked every 5 s and whenever settings change. Everything else uses `windows-sys`.

- If Widgets is turned off, the text sits at the left end of the taskbar.
- If the taskbar is left-aligned, which moves Widgets to the right, the text sits just before the Widgets button.

- It follows the tray or Widgets button when it moves, and comes back after Explorer restarts.
- It hides while the taskbar is auto-hidden, or while a full-screen app, game or presentation is running.
- It only appears on the primary monitor's taskbar, and only when the taskbar is horizontal.
- It can cover taskbar buttons if they are left-aligned or reach that far.

## Install (start with Windows)

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

This copies the exe to `%LOCALAPPDATA%\Programs\TrayStats\`, adds a `TrayStats` entry under
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, and starts it. Run it again after a rebuild to update.
`install.ps1 -Uninstall` removes both. You can also turn startup off and on with **Start with Windows** in the
right-click menu, or in Settings → Apps → Startup.

## Build

```powershell
cargo build --release
```

If the build fails with "never executed", the folder path is too long: set `CARGO_TARGET_DIR` to a short path
such as `C:\t`.

`traystats.exe --dump out.txt [seconds]` writes one line of readings per second, for checking the numbers.

`traystats.exe --preview out.bmp [RRGGBB]` renders sample strips (dark/light, 100%/150% scale) over a background
colour, without touching the taskbar.
