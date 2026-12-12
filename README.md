# TrayStats

A tiny Windows 11 resource monitor written in Rust. It shows your stats right on the taskbar, after the Widgets
(weather) button, or, if you choose, just left of the `^`:

![TrayStats on the taskbar, icons layout](docs/layout-icons.png)

It's a single 400 KB exe that uses about 7 MB of memory, and it stays visible when Start, search or quick
settings open, just like the clock and battery.

## Layouts

Pick one from the right-click menu.

| Layout | On the taskbar |
|---|---|
| **Icons** (like Wi-Fi and battery) | ![Icons layout](docs/layout-icons.png) |
| **Stacked** (like the clock) | ![Stacked layout](docs/layout-stacked.png) |
| **One line** | ![One line layout](docs/layout-oneline.png) |

- **Icons:** a 16 px icon from Segoe Fluent Icons, the font Windows 11 draws its tray icons with, then the
  value in the taskbar's 12 px text, spaced like the battery indicator.
- **Stacked:** a large value (Segoe UI Variable Display, 16 px semibold) with a small, dimmer caption above it.
- **One line:** `CPU 11%  RAM 69%` in the clock's 12 px text.

The text follows the taskbar's colour: white on a dark taskbar, black on a light one. It has no background.

### Taskbar on the left or right

<img src="docs/layout-vertical.png" alt="Column on a side taskbar" align="right">

On a taskbar at the side of the screen the metrics go in a column, each icon with its value underneath, like
the battery there. A speed goes on two lines (`1.2` over `MB/s`) to fit the 48 px width. The layout setting
doesn't apply here, and **Position** becomes **Top, below Widgets** or **Bottom, above tray icons**.

<br clear="right">

### Many apps open

Windows doesn't know TrayStats is on the taskbar: it's a small window on top, not part of it, and Windows 11
gives programs no way to reserve taskbar space. So Windows doesn't keep app buttons clear of it. TrayStats
watches them instead. If the apps reach the spot you chose, it moves to the other spot (after Widgets, or before
the tray). If neither has room, it hides until apps close. It never covers app buttons.

## Metrics

- **CPU**: total CPU usage
- **RAM**: physical memory in use
- **DSK**: active time of the busiest physical disk (like Task Manager)
- **C:**: used space on the system drive (off by default)
- **NET**: network speed, download and upload together, such as `45 KB/s` or `1.2 MB/s` (1 KB = 1024 bytes).
  The right-click menu shows the two parts separately. The speed is summed over the physical network adapters that are connected. Loopback, VPN and virtual
  switches (Hyper-V, WSL) are left out, and so are the filter drivers that would count Wi-Fi twice.

## Use

Download `traystats.exe` from the [latest release](https://github.com/inggiskurnia/traystats/releases/latest) and run it,
or build it yourself (see below). Right-click the text to:

- see RAM and disk-space totals in GB
- tick which metrics are shown (at least one stays on)
- set the update interval (0.5 / 1 / 2 / 5 s)
- choose the **Layout** (see above; Stacked is the default)
- choose the **Position**: **Left, after Widgets** (default) or **Right, before tray icons** (on a side
  taskbar: top or bottom)
- open Task Manager

There's no Exit: like the battery indicator, it's part of the taskbar.

Double-click the text to open Task Manager. Settings are saved in `%APPDATA%\TrayStats\config.ini`.

TrayStats always starts when you sign in: every time it runs, it registers a `TrayStats` task in Task Scheduler
with a sign-in trigger. It uses a task rather than the registry `Run` key because Windows holds `Run`-key programs
back after sign-in and starts them one by one. On a test laptop that put TrayStats 53 s behind the taskbar,
while the task starts it right away. To stop it starting, uninstall (below).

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
- It hides and comes back together with the taskbar (full-screen apps, games, auto-hide), with no delay.
- It only appears on the primary monitor's taskbar, and only when the taskbar is horizontal.
- It can cover taskbar buttons if they are left-aligned or reach that far.

## Install

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

This copies `dist\traystats.exe` to `%LOCALAPPDATA%\Programs\TrayStats\`, registers the sign-in task, and starts
it. Run it again after a rebuild to update.

To uninstall, run `install.ps1 -Uninstall`. It stops TrayStats, removes the exe and the task, and keeps your
settings. (If you only delete the exe, the task is left behind and fails silently at sign-in.)

## Build

```powershell
cargo build --release
New-Item -ItemType Directory -Force dist; Copy-Item target\release\traystats.exe dist\
```

The second line puts the exe where `install.ps1` looks for it (`dist\` isn't in git).

If the build fails with "never executed", the folder path is too long: set `CARGO_TARGET_DIR` to a short path
such as `C:\t`.

`traystats.exe --dump out.txt [seconds]` writes one line of readings per second, for checking the numbers.

`traystats.exe --preview out.bmp [RRGGBB]` renders sample strips (dark/light, 100%/150% scale) over a background
colour, without touching the taskbar.
