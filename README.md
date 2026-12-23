# turing-screen

A fast Rust driver and system monitor for the **Turing Smart Screen 3.5"** (USB `1A86:5722`).
It replaces the vendor's Turing System Monitor. The protocol was reverse engineered from the
vendor app with REA and measured on the device; see [docs/PROTOCOL.md](docs/PROTOCOL.md).

![Dashboard preview](preview.png)

## Why it is faster

The panel accepts only about 125 KiB/s, so a full repaint always takes 2.4 s and shows as a
top-to-bottom wipe. The vendor app redraws whole widgets on fixed intervals (CPU load once a
second), so every update is one of those wipes.

This program renders the whole dashboard in memory 20 times a second and compares it with what
the panel shows. It then sends only the pixels that changed:

* **Small updates.** A changed digit is a few hundred bytes. A typical update is 1 to 12 KB,
  i.e. 10 to 95 ms on the wire, instead of a repaint.
* **No backlog.** When the panel is busy, intermediate frames are skipped and the newest frame
  goes next, so what you see is never more than one update old.
* **Designed for the link.** Digits have fixed widths so only changed digits redraw.
  Animations land exactly on their targets. Network graphs sweep like an oscilloscope instead
  of scrolling, so each new sample touches a few columns.
* **Low load.** On this PC the dashboard sends 11 to 16 updates per second at 15 to 34 KB/s,
  about a quarter of what the panel can take.
* **Framed like the vendor app.** Every image is sent as a header write followed by pixel
  writes, at least 1 ms apart. The panel misdraws images otherwise; see
  [docs/PROTOCOL.md](docs/PROTOCOL.md).

It also recovers by itself: it reconnects when the screen is unplugged, reboots the panel when
a previous session died in the middle of a transfer, and power-cycles the screen's USB port when
the panel locks up (see [When the screen freezes](#when-the-screen-freezes)). When the PC sleeps
or shuts down it turns the screen off, and after a sleep it keeps it off until somebody is back.

## Build

Needs Rust (stable) on Windows.

```powershell
cargo build --release
```

This builds, in `target\release`:

* `turing-screen.exe`, the command line;
* `turing-screen-bg.exe`, the same dashboard without a console window;
* `turing-screen-settings.exe`, the settings window (see [Settings, designs and themes](#settings-designs-and-themes));
* `turing-screen-replug.exe`, the helper behind `turing-screen replug --install`.

## Use

Only one program can use the COM port: close Turing System Monitor first, and stop the
dashboard if it starts at sign-in (see [Start at sign-in](#start-at-sign-in)).

| Command | What it does |
| --- | --- |
| `turing-screen` | Run the dashboard (same as `turing-screen run`). Ctrl+C stops it cleanly. |
| `turing-screen run --design focus --theme arctic --brightness 60 --stats` | Dashboard options; see `turing-screen run --help`. |
| `turing-screen list` | List serial ports and mark the screen. |
| `turing-screen info` | Identify the connected screen. |
| `turing-screen bench` | Measure the panel's throughput and update latency. |
| `turing-screen demo` | Animated demo of partial updates. |
| `turing-screen image photo.jpg [--fill]` | Show an image. |
| `turing-screen fill ff7a00` | Fill with a color. |
| `turing-screen brightness 50`, `off`, `on` | Set the brightness, or turn the screen off and on. |
| `turing-screen reset` | Reboot the panel, which also unsticks it. |
| `turing-screen replug` | Power-cycle the screen's USB port, like unplugging and replugging it. `--install`, `--status`, `--uninstall`: see below. |
| `turing-screen cpu-temp [--install\|--uninstall]` | Show the CPU temperature, or set up the helper that reads it: see [Sensors](#sensors). |
| `turing-screen sensors [--watch] [--adl-dump]` | Show the sensor readings. |
| `turing-screen fps [--events]` | Show the frame rate the Gaming design shows, what is in front on the main screen and whether it counts as a game, and every program presenting frames; see [Gaming](#gaming-the-frame-rate). |
| `turing-screen preview out.png [--design history] [--theme neon] [--simulate 30]` | Render the dashboard to a PNG and estimate the link load, no screen needed. |
| `turing-screen stress --size 16x4` | Diagnostic: send bitmaps of one size until the panel locks up. |

The screen is found by its USB ID; add `--port COM3` to choose a port. The settings window's
**Advanced** tab has these tools too (see [Advanced tools](#advanced-tools)).

## Start at sign-in

`turing-screen-bg.exe` is the dashboard without a console window. It takes the same options as
`run` and logs to `turing-screen-bg.log` next to itself. On sign-out or shutdown it finishes the
bitmap in flight and turns the screen off. It does the same before the PC sleeps, and draws again
a few seconds after somebody wakes the PC (see [Notes](#notes)). To start it whenever you sign in:

```powershell
pwsh -File scripts\autostart.ps1
```

This copies it, the settings window and the replug helper to `%LOCALAPPDATA%\Programs\turing-screen`, so that
rebuilding does not collide with the running dashboard, and adds **Turing Screen Settings** to
the Start menu. It creates the scheduled task `Turing Screen Dashboard`, which starts the
dashboard at your sign-in with your normal rights, and starts it now. It also disables the
vendor app's own sign-in task (`turing system monitor python`), which would take the COM port.
That task runs with administrator rights, so Windows asks for them to change it, once.

In the background the dashboard uses about 3.5% of one CPU core (0.2% of this PC's 16 threads)
and 15 to 35 KB/s of USB traffic. It commits about 52 MB of memory, of which Windows keeps about
10 MB in RAM once the dashboard has run for a while.

* Dashboard options go in `-Arguments`, for example `-Arguments "--port COM4"`. A setting given
  there, such as `--brightness 60`, stays fixed: the settings window cannot change it.
* After rebuilding, run the script again to update the copies.
* Other commands that use the screen (`run`, `bench`, `image`, ...) need the dashboard stopped
  first: `Stop-ScheduledTask "Turing Screen Dashboard"`, and `Start-ScheduledTask` to restart it.
  The settings window's tools need not: they pause the dashboard (see [Advanced tools](#advanced-tools)).
* `pwsh -File scripts\autostart.ps1 -Uninstall` stops the dashboard, removes the task, the
  Start menu entry and the copies, and enables the vendor app's sign-in task again if the script
  had disabled it. Your settings stay in `%APPDATA%\turing-screen`.

## Settings, designs and themes

**Turing Screen Settings** (`turing-screen-settings.exe`) shows the dashboard with the settings
you pick, drawn by the dashboard's own code from this PC's sensors, so you see a design before
you use it.

![Settings window](docs/settings.png)

The **Design** tab picks the layout, from live miniatures, and its color theme:

| Design | What it shows |
| --- | --- |
| Classic | Gauges for the CPU and GPU, with memory, disk and network: the original layout |
| Focus | CPU and GPU load in numbers you can read across the room |
| History | Graphs of the last minutes of CPU, GPU and network activity |
| Cores | The load of every processor thread, with the GPU and memory |
| Clock | A large clock and date, with small CPU, GPU and memory gauges |
| Gaming | The frame rate of the game on the main screen, with its average and 1% and 0.1% lows, then the GPU, CPU and memory, and a frame-time graph. While no game is in front, the screen shows Classic; see [Gaming](#gaming-the-frame-rate) |

Each design keeps its own theme: Ember (the original orange), Arctic, Phosphor, Neon, Crimson,
Graphite or Paper, a light one. **Save picture...** writes the preview to a PNG at the screen's
resolution.

The **Screen** tab has the brightness (the preview dims to match), upright or upside down, the
animation frame rate, how often the sensors are read, what the screen does while the PC is asleep
or off, and whether the dashboard recovers from freezes by itself.

**Apply** (Ctrl+S) saves the settings to `%APPDATA%\turing-screen\settings.toml`. A running
dashboard checks that file twice a second and applies changes at once. A new design or theme
repaints the whole screen, which takes 2.4 s. The bottom line of the window says whether the
dashboard is running, with a button that starts its scheduled task when it is not.

Options given on the command line override the file and stay fixed while the dashboard runs.
`--settings FILE` uses another file (the settings window takes it too) and `--no-settings`
ignores it. The file is plain TOML, and every line is optional:

```toml
design = "focus"           # classic, focus, history, cores, clock or gaming
brightness = 80
orientation = "portrait"   # or "reverse-portrait"
fps = 20
sample-ms = 500
on-exit = "off"            # or "keep" the last picture lit
replug = true

[themes]                   # a design not listed here uses its own theme
focus = "crimson"
classic = "paper"
```

The designs' own themes are Ember for Classic, Arctic for Focus, Phosphor for History, Neon for
Cores, Graphite for Clock and Crimson for Gaming. `--theme` on the command line holds for every design, and a
`theme = "..."` line from an older version counts as Classic's theme.

### Advanced tools

The **Advanced** tab has the command line's tools, with their output below them:

* **Screen**: brightness, screen on and off, fill with a color, and show an image (browse
  for it or drop it on the window), whole or cropped to fill, in any orientation.
* **Device**: the port the tools use, identify the panel, list the serial ports, reboot the panel.
* **Freeze recovery**: replug the screen now, check its USB connection, and install or remove the
  replug helper (see [When the screen freezes](#when-the-screen-freezes)). It also says when
  SignalRGB is running.
* **Diagnostics**: the benchmark, the demo, the stress test, a test run of the dashboard with
  other link settings, and a simulation of the link load without the screen.
* **Sensors**: the live readings, and every sensor AMD's driver reports.
* **Dashboard log**: the background dashboard's log, or only its freezes and recoveries.

A tool that uses the screen first pauses a running dashboard, which lets go of the COM port. The
dashboard stays paused, so the tool's picture stays on the screen, until **Resume** at the bottom
of the window, or until the window closes. Long tools have a **Stop** button.

## When the screen freezes

**SignalRGB froze it.** SignalRGB, a lighting app, lists the PC's serial ports about once a second,
and for that reads three text strings from every USB serial device, this screen included. While
it ran, the test unit's USB locked up every 2 minutes on average, from 4 seconds to half an hour
apart, more often while the CPU was busy. USB traces of six lock-ups showed each start 2 ms after
one of SignalRGB's reads reached the screen. In the nearly three hours of drawing after SignalRGB
was closed there was none.

No setting or plugin of SignalRGB stops those reads. Close it (right-click its tray icon), and keep
it from starting with Windows (Task Manager, **Startup apps**). The dashboard's log says so when
SignalRGB is running, and so does the settings window, under **Advanced** > **Freeze recovery**.

**Whatever else freezes it** is undone by power-cycling its USB port. When the panel locks up,
the screen keeps its last picture and every write fails with "A device attached to the system is
not functioning". Nothing sent over the serial port brings it back. Power-cycling its USB port
does, which is what replugging the cable does too. `turing-screen replug` does it in software:
it finds the hub port that holds the screen, checks that the hub reports the screen's USB ID on
it, and cycles that port. The screen is back on USB within half a second.

Windows lets only administrators cycle a USB port, so set it up once:

```powershell
.\target\release\turing-screen.exe replug --install
```

This asks for administrator rights once; the settings window's **Install...** button, in
**Advanced** > **Freeze recovery**, does the same. It copies `turing-screen-replug.exe` to
`C:\Program Files\turing-screen`, where only administrators can change it, and creates the
scheduled task `turing-screen replug`, which runs it with administrator rights when started. The
task has no schedule and the helper takes no input: all it can do is cycle the screen's port.
Afterwards `turing-screen replug` needs no administrator rights, and the dashboard replugs the
screen by itself when it locks up. The picture then freezes for 4 to 5 seconds while the panel
reboots, and the dashboard repaints it, which takes another 2.5 seconds. Add `--no-replug` to
`run` to turn this off.

* `turing-screen replug --status` shows the screen's port, whether its USB responds and
  whether the task is set up.
* `turing-screen replug --uninstall` removes the task and the helper.
* Without the task, run `turing-screen replug` in a terminal opened as administrator, or unplug
  and replug the cable.
* The dashboard logs each lock-up with what the PC was doing: CPU and GPU load, GPU temperature
  and power, and disk traffic. Over a day this shows whether they follow load or heat.

## Sensors

No administrator rights are needed. CPU and GPU load, clocks, VRAM, network and disk come from
Windows performance counters. GPU temperature, clock, fan and board power come from AMD's
display library (`atiadlxx.dll`). The Gaming design's frame rate needs one permission; see below.

**CPU temperature** is the exception: Windows gives it to administrators only, and only through a
driver. On AMD Zen CPUs, install [PawnIO](https://pawnio.eu) (FanControl brings it along) and run
`turing-screen cpu-temp --install` once. That sets up a small helper with administrator rights,
which reads that one value once a second while the dashboard runs. Without it, the designs show
the thread loads instead.

## Gaming: the frame rate

The Gaming design measures frames the way PresentMon and the Xbox Game Bar do: from the
*present* events that Windows' graphics stack writes to Event Tracing for Windows. Nothing is
injected into the game, so anti-cheat has nothing to object to, and no overlay program has to
run.

* **What counts as a game.** A program in front on the main (primary) screen: the window at
  its centre, or the foreground window if it is on the main screen. It must draw frames
  non-stop, as games do: two seconds without a gap of a quarter second. Other programs draw
  only when something changes. And it must fill the screen (full screen or borderless), or be
  in the list of games Windows keeps for the Xbox Game Bar and Game Mode
  (`HKCU\System\GameConfigStore`), so a game Windows knows counts in a window too. Windows'
  desktop, lock screen, Game Bar and screenshot overlay never count, nor do video players such
  as VLC. Browsers and Electron apps draw their windows from a second process, so they don't
  either. The game's window title names it in the header, with how long it has been running.
* **No game, Classic.** While no game is in front, the screen shows the Classic design, in the
  theme chosen for Classic. A game stays the game while it is in front, through loading screens,
  menus and cutscenes. It stops being the game once it has been out of the front for 3 seconds,
  has drawn nothing for 10 seconds, or has closed. The Alt+Tab switcher or the Game Bar over it
  for a moment doesn't count as out of the front. Each switch redraws most of the screen, which
  takes about two seconds.
* **Which events.** Direct3D 10, 11 and 12 (DXGI) and Direct3D 9 log one event per `Present`
  call. Vulkan and OpenGL games log neither, so for them the graphics kernel's `Present` event
  is counted. On this PC it came exactly once per frame, both for DXGI programs and for an
  OpenGL test window.
* **The numbers.** FPS covers the last second. AVG, 1% LOW and 0.1% LOW cover the last 30
  seconds: a low is the average frame rate of the slowest 1% or 0.1% of frames, so stutters pull
  it down. A gap of more than a second, such as a loading screen or the game in the background,
  is a pause, not a frame. The gauge is full at the screen's refresh rate. In the frame-time
  graph, each column is the slowest frame since the previous sensor reading, so a stutter shows
  as a spike.
* **The permission.** A trace session needs administrator rights or membership of the built-in
  *Performance Log Users* group. The Game Bar's FPS widget adds you to that group when you
  allow it. Otherwise run this once in a PowerShell opened as administrator, then sign out and
  back in:

  ```powershell
  Add-LocalGroupMember -SID S-1-5-32-559 -Member $env:USERNAME
  ```

  Without it the design shows **NO ACCESS** and why.
* **Only while chosen.** The trace session runs only while Gaming is the chosen design, Classic
  standing in for it included. It stops when the dashboard stops or pauses, or the PC sleeps.
  `turing-screen fps` prints the same numbers every second, what is in front on the main screen
  and why it does or doesn't count as a game. `--events` also counts each program's present
  events, to check a game the design doesn't pick up.

## Notes

* **Brightness.** The vendor's config used 100 %. The upstream project warns that the 3.5"
  panel can get hot at full brightness, so consider `--brightness 50` to 70.
* **Sleep and shutdown.** The screen runs on USB power, which stays on while the PC sleeps and,
  on many PCs, while it is off. So the dashboard turns the screen off itself when Windows
  announces a sleep, a sign-out or a shutdown, and when you stop it (`--on-exit keep` leaves the
  last picture lit instead). That takes a quarter of a second at most, or about a second when the
  screen's USB connection has just failed. The log says how long it took.
* **After a sleep** the screen stays off until somebody uses the PC. A network card can wake a PC
  every few minutes all night, and Windows keeps the monitors off then too. The log says when the
  PC woke up by itself, and `powercfg /lastwake` names what woke it last.
* **Without a warning** the dashboard can do nothing: when the PC loses power, or is switched off
  by holding its power button, the screen keeps its last picture for as long as its USB port has
  power. Some BIOSes can cut that power while the PC is off; look for a setting called ErP.
* **Freezes** stop when SignalRGB is closed. Any others are recovered automatically once
  `turing-screen replug --install` has run; see
  [When the screen freezes](#when-the-screen-freezes) and hazard 2 in
  [docs/PROTOCOL.md](docs/PROTOCOL.md).

## Layout

| File | Purpose |
| --- | --- |
| `src/protocol.rs` | Wire format: command IDs, header packing, RGB565 |
| `src/device.rs` | Serial port, commands, session marker and recovery |
| `src/diff.rs` | Changed-rectangle detection with a byte cost model |
| `src/link.rs` | Background sender: newest frame wins, reconnects, replugs after lock-ups |
| `src/cputemp.rs` | The CPU temperature: the PawnIO helper, its scheduled task and the reading |
| `src/replug.rs` | USB port power-cycle and the scheduled task that allows it without a UAC prompt |
| `src/signalrgb.rs` | Tells whether SignalRGB, which freezes the screen, is running |
| `src/canvas.rs` | Anti-aliased drawing and cached glyphs |
| `src/dashboard/` | The 320x480 designs: `mod.rs` keeps the readings, animation and shared drawing, and each design has its own file |
| `src/app.rs` | The dashboard loop, with pausing for the settings window; the benchmark, demo and simulation |
| `src/tools.rs` | The other tools, shared by the command line and the settings window |
| `src/theme.rs` | The color themes |
| `src/settings.rs` | The settings file, shared with the settings window |
| `src/sensors/` | PDH, Win32 and AMD ADL bindings, and the frame-rate trace (`fps.rs`, ETW) |
| `src/shutdown.rs` | Clean exit on Ctrl+C, console close, logoff and shutdown; sleep, wake-up and whether somebody is there |
| `src/bin/turing-screen-bg.rs` | The dashboard without a console window |
| `src/bin/turing-screen-cputemp.rs` | The helper that reads the CPU temperature |
| `src/bin/turing-screen-replug.rs` | The helper the replug task runs |
| `src/bin/turing-screen-settings/` | The settings window (egui): `main.rs` the Design and Screen tabs with the live preview, `advanced.rs` the Advanced tab, `dialog.rs` the Windows file dialogs |
| `assets/`, `build.rs` | The icon, embedded in the executables when the Windows SDK is installed |
| `scripts/autostart.ps1` | Starts the dashboard at sign-in, or undoes that |
