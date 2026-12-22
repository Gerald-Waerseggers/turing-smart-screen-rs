//! Serial transport to the panel: discovery, start-up sequence, commands and recovery.

use crate::protocol::{self, Command, Orientation, SubRevision};
use anyhow::{Context, Result, bail};
use serialport::{ClearBuffer, SerialPort, SerialPortType};
use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

/// Timeout of one write call. A full frame takes ~2.4 s, so a single call can carry it.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for a HELLO reply (the vendor uses 1 s as well).
const HELLO_TIMEOUT: Duration = Duration::from_millis(1000);
/// Default minimum time between two writes. The vendor app sends one write per tick of a 1 ms
/// scheduler. Back-to-back bursts of small writes locked the firmware up after about 45 s.
pub const DEFAULT_PACE: Duration = Duration::from_millis(1);
/// Pixel data goes out in writes of at most this many bytes, as the vendor app sends it
/// (display width x 8 = 40 full USB packets).
const CHUNK: usize = 2560;
/// Most pixel bytes the link puts in one bitmap: 320 x 48 pixels, a quarter of a second. The
/// panel obeys no command before the bitmap it is receiving is complete, so this bounds how
/// long turning it off can take.
pub const STRIP_BYTES: usize = 30_720;

/// A serial port as seen by the OS.
#[derive(Debug, Clone)]
pub struct PortInfo {
    pub name: String,
    pub usb: Option<(u16, u16)>,
    pub serial: Option<String>,
    pub product: Option<String>,
}

impl PortInfo {
    /// True for the Turing 3.5" (matched like the vendor app: serial number or VID/PID).
    pub fn is_screen(&self) -> bool {
        self.usb == Some((protocol::USB_VID, protocol::USB_PID))
            || self.serial.as_deref() == Some(protocol::USB_SERIAL)
    }
}

pub fn list_ports() -> Result<Vec<PortInfo>> {
    let ports = serialport::available_ports().context("enumerating serial ports")?;
    Ok(ports
        .into_iter()
        .map(|p| match p.port_type {
            SerialPortType::UsbPort(u) => PortInfo {
                name: p.port_name,
                usb: Some((u.vid, u.pid)),
                serial: u.serial_number,
                product: u.product,
            },
            _ => PortInfo { name: p.port_name, usb: None, serial: None, product: None },
        })
        .collect())
}

/// COM port of the first connected screen, if any.
pub fn find_screen_port() -> Result<Option<String>> {
    Ok(list_ports()?.into_iter().find(PortInfo::is_screen).map(|p| p.name))
}

/// Whether the port (or, for `None`, the screen) is currently enumerated.
pub fn port_present(name: Option<&str>) -> bool {
    match name {
        Some(n) => list_ports().is_ok_and(|ports| ports.iter().any(|p| p.name.eq_ignore_ascii_case(n))),
        None => find_screen_port().is_ok_and(|p| p.is_some()),
    }
}

/// Exists while a session is using the panel. If a process dies in the middle of a bitmap,
/// the panel keeps treating everything it receives as pixels; the file tells the next
/// [`Screen::open`] to reboot the panel before using it.
fn session_marker() -> PathBuf {
    std::env::temp_dir().join("turing-screen.session")
}

/// Result of [`Screen::reboot`].
#[derive(Debug)]
pub struct Reboot {
    /// The panel dropped off USB, i.e. it really rebooted.
    pub dropped_off: bool,
    /// Port it came back on, if it did.
    pub port: Option<String>,
}

/// An open connection to the panel.
pub struct Screen {
    port: Box<dyn SerialPort>,
    name: String,
    /// The port was auto-detected, so detect it again after a reboot.
    auto: bool,
    orientation: Orientation,
    sub_revision: Option<SubRevision>,
    bytes_written: u64,
    /// Bytes the panel sent back (drained after every write so its sends never block).
    bytes_read: u64,
    /// Successful write calls.
    writes: u64,
    /// Minimum time between two writes.
    pace: Duration,
    /// Extra rest after each bitmap before the next command.
    settle: Duration,
    last_write: Option<Instant>,
    /// No write before this instant (set after a bitmap when `settle` is non-zero).
    hold_until: Option<Instant>,
    /// A write failed part-way, so the panel may be waiting for pixel bytes.
    poisoned: bool,
    owns_marker: bool,
}

impl Screen {
    /// Opens `port`, or auto-detects the screen when `None`. Reboots the panel first if the
    /// previous session did not end cleanly.
    pub fn open(port: Option<&str>) -> Result<Self> {
        let mut screen = Self::open_port(port)?;
        if session_marker().exists() {
            screen = screen.reboot_and_reopen()?;
        }
        let _ = std::fs::write(session_marker(), std::process::id().to_string());
        screen.owns_marker = true;
        Ok(screen)
    }

    fn open_port(port: Option<&str>) -> Result<Self> {
        let (name, auto) = match port {
            Some(p) => (p.to_string(), false),
            None => (
                find_screen_port()?.context("Turing screen (USB 1A86:5722) not found - is it plugged in?")?,
                true,
            ),
        };
        let opened = serialport::new(&name, protocol::BAUD)
            .flow_control(serialport::FlowControl::None)
            .timeout(WRITE_TIMEOUT)
            .open();
        let mut sp = match opened {
            Ok(sp) => sp,
            Err(e) if e.to_string().contains("Access is denied") => {
                return Err(e).with_context(|| {
                    format!("opening {name}: in use by another program (Turing System Monitor or another dashboard?)")
                });
            }
            Err(e) => return Err(e).with_context(|| format!("opening {name}")),
        };
        // The vendor opens with RTS/CTS handshaking and DTR on. The panel never raises CTS and
        // the CDC driver does not gate on it, so skip flow control and just assert both lines.
        let _ = sp.write_data_terminal_ready(true);
        let _ = sp.write_request_to_send(true);
        Ok(Self {
            port: sp,
            name,
            auto,
            orientation: Orientation::Portrait,
            sub_revision: None,
            bytes_written: 0,
            bytes_read: 0,
            writes: 0,
            pace: DEFAULT_PACE,
            settle: Duration::ZERO,
            last_write: None,
            hold_until: None,
            poisoned: false,
            owns_marker: false,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn orientation(&self) -> Orientation {
        self.orientation
    }

    /// Logical size in the current orientation.
    pub fn size(&self) -> (u16, u16) {
        self.orientation.size()
    }

    pub fn sub_revision(&self) -> Option<SubRevision> {
        self.sub_revision
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    pub fn writes(&self) -> u64 {
        self.writes
    }

    /// Sets the minimum time between two writes (zero sends back to back).
    pub fn set_pace(&mut self, pace: Duration) {
        self.pace = pace;
    }

    /// Sets a rest after each bitmap, before the next command is sent.
    pub fn set_settle(&mut self, settle: Duration) {
        self.settle = settle;
    }

    fn wait_pace(&self) {
        let paced = self.last_write.map(|t| t + self.pace);
        if let Some(until) = paced.max(self.hold_until) {
            let now = Instant::now();
            if until > now {
                thread::sleep(until - now);
            }
        }
    }

    /// Reads and discards whatever the panel has sent. If nobody reads, the driver's receive
    /// buffer fills and a firmware that blocks on sending would stop processing commands.
    pub fn drain_input(&mut self) -> usize {
        let mut total = 0;
        let mut buf = [0u8; 512];
        while let Ok(n) = self.port.bytes_to_read() {
            if n == 0 {
                break;
            }
            let want = (n as usize).min(buf.len());
            match self.port.read(&mut buf[..want]) {
                Ok(k) if k > 0 => total += k,
                _ => break,
            }
        }
        self.bytes_read += total as u64;
        total
    }

    /// Writes all bytes, tolerating partial writes. On failure the screen is marked as
    /// possibly out of sync, so the next session reboots it.
    pub fn send(&mut self, mut data: &[u8]) -> Result<()> {
        self.wait_pace();
        let mut stalls = 0;
        while !data.is_empty() {
            match self.port.write(data) {
                Ok(0) => stalls += 1,
                Ok(n) => {
                    data = &data[n..];
                    self.bytes_written += n as u64;
                    self.writes += 1;
                    stalls = 0;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::TimedOut => stalls += 1,
                Err(e) => {
                    self.poisoned = true;
                    return Err(e).with_context(|| format!("writing to {}", self.name));
                }
            }
            if stalls >= 3 {
                self.poisoned = true;
                bail!("{} stopped accepting data", self.name);
            }
        }
        self.last_write = Some(Instant::now());
        self.drain_input();
        Ok(())
    }

    /// Sends HELLO and identifies the model from the reply. The Turing 3.5" stays silent,
    /// so this takes about a second on that model.
    pub fn hello(&mut self) -> Result<SubRevision> {
        let _ = self.port.clear(ClearBuffer::Input);
        self.send(&protocol::hello())?;
        self.port.set_timeout(HELLO_TIMEOUT)?;
        let mut buf = [0u8; 6];
        let mut n = 0;
        let deadline = Instant::now() + HELLO_TIMEOUT;
        while n < buf.len() && Instant::now() < deadline {
            match self.port.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == ErrorKind::TimedOut => break,
                Err(e) => {
                    let _ = self.port.set_timeout(WRITE_TIMEOUT);
                    return Err(e).context("reading the HELLO reply");
                }
            }
        }
        self.port.set_timeout(WRITE_TIMEOUT)?;
        let _ = self.port.clear(ClearBuffer::Input);
        let rev = protocol::parse_hello(&buf[..n]);
        self.sub_revision = Some(rev);
        Ok(rev)
    }

    /// The vendor's start-up sequence without its optional reset: HELLO, screen on,
    /// brightness, orientation.
    pub fn initialize(&mut self, brightness: u8, orientation: Orientation, hello: bool) -> Result<()> {
        if hello {
            self.hello()?;
        }
        self.screen_on()?;
        self.set_brightness(brightness)?;
        self.set_orientation(orientation)
    }

    pub fn screen_on(&mut self) -> Result<()> {
        self.send(&protocol::simple(Command::ScreenOn))
    }

    pub fn screen_off(&mut self) -> Result<()> {
        self.send(&protocol::simple(Command::ScreenOff))
    }

    /// Turns the panel dark and blanks its picture. Backlight 0 and SCREEN_OFF go out twice, in
    /// case the panel misses one: it is dark within a few milliseconds. The black fill then
    /// runs inside the panel for 0.7 s, so that no stale picture shows when it is lit again.
    pub fn turn_off(&mut self) -> Result<()> {
        for _ in 0..2 {
            self.set_brightness(0)?;
            self.screen_off()?;
        }
        // Like CLEAR, sent in portrait; every session sets its own orientation.
        self.set_orientation(Orientation::Portrait)?;
        self.to_black()
    }

    /// Opens the panel just to turn it dark, whatever state it is in. Unlike [`Screen::open`]
    /// this never reboots it, which would take seconds and light it up. When the previous
    /// session did not end cleanly, the panel may still be waiting for the rest of a bitmap: it
    /// takes the off packets as pixels until that is complete, and obeys the next ones.
    pub fn turn_off_now(port: Option<&str>) -> Result<()> {
        let mut screen = Self::open_port(port)?;
        if session_marker().exists() {
            for chunk in protocol::off_packets(STRIP_BYTES).chunks(CHUNK) {
                screen.send(chunk)?;
            }
        }
        // The session marker stays, so the next session still reboots the panel.
        screen.turn_off()
    }

    pub fn set_brightness(&mut self, percent: u8) -> Result<()> {
        self.send(&protocol::brightness(percent))
    }

    pub fn set_orientation(&mut self, o: Orientation) -> Result<()> {
        self.send(&protocol::orientation(o))?;
        self.orientation = o;
        Ok(())
    }

    /// Firmware clear to white. Like the vendor, switches to portrait first because the
    /// command misbehaves in other orientations.
    pub fn clear_white(&mut self) -> Result<()> {
        let o = self.orientation;
        self.set_orientation(Orientation::Portrait)?;
        self.send(&protocol::simple(Command::Clear))?;
        self.set_orientation(o)
    }

    /// Firmware black fill. It keeps the panel busy for 0.7 s, as CLEAR does.
    pub fn to_black(&mut self) -> Result<()> {
        self.send(&protocol::simple(Command::ToBlack))
    }

    /// Draws a bitmap at `(x, y)`. `pixels_le` holds `w * h` RGB565 pixels, little-endian,
    /// row-major.
    ///
    /// Sent the way the official app sends it: the header in a write of its own, then the
    /// pixels in writes of up to 2,560 bytes, every write paced (see [`Screen::set_pace`]).
    /// The firmware reads a command from the start of a USB packet and does not draw pixel
    /// bytes that share the header's packet: sent in one write, the image is drawn shifted by
    /// the 29 pixels that fit after the header.
    pub fn bitmap(&mut self, x: u16, y: u16, w: u16, h: u16, pixels_le: &[u8]) -> Result<()> {
        assert_eq!(pixels_le.len(), usize::from(w) * usize::from(h) * 2, "pixel byte count mismatch");
        self.send(&protocol::bitmap_header(x, y, w, h))?;
        for chunk in pixels_le.chunks(CHUNK) {
            self.send(chunk)?;
        }
        if !self.settle.is_zero() {
            self.hold_until = Some(Instant::now() + self.settle);
        }
        Ok(())
    }

    /// Draws `pixels` (RGB565, row-major) at `(x, y)`.
    pub fn blit(&mut self, x: u16, y: u16, w: u16, h: u16, pixels: &[u16]) -> Result<()> {
        assert_eq!(pixels.len(), usize::from(w) * usize::from(h), "pixel count mismatch");
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
        self.bitmap(x, y, w, h, &bytes)
    }

    /// Reboots the panel, even when it is stuck in the middle of a bitmap transfer, and
    /// waits for it to come back on USB.
    pub fn reboot(mut self) -> Reboot {
        self.blind_reset();
        let target = (!self.auto).then(|| self.name.clone());
        self.poisoned = false; // the reboot clears whatever state the panel was in
        drop(self);
        wait_for_reboot(target.as_deref())
    }

    /// Streams RESET command bytes. A panel that is in sync reboots on the first six. A panel
    /// stuck in a bitmap consumes them as pixels until the bitmap is complete, and then
    /// parses six of them as a RESET, whatever the alignment.
    fn blind_reset(&mut self) {
        let chunk = [Command::Reset as u8; 4096];
        let limit = usize::from(protocol::NATIVE_WIDTH) * usize::from(protocol::NATIVE_HEIGHT) * 2 + 64;
        if self.port.write(&chunk[..12]).is_err() {
            return;
        }
        thread::sleep(Duration::from_millis(300));
        if !port_present(Some(&self.name)) {
            return;
        }
        let mut sent = 12;
        while sent < limit {
            match self.port.write(&chunk) {
                Ok(n) if n > 0 => sent += n,
                _ => break,
            }
        }
    }

    fn reboot_and_reopen(self) -> Result<Self> {
        let auto = self.auto;
        let name = self.name.clone();
        let back = self.reboot();
        let port = if auto { back.port } else { Some(name) };
        Self::open_port(port.as_deref())
    }
}

/// Waits for the panel to drop off USB and come back. Returns where it came back.
fn wait_for_reboot(name: Option<&str>) -> Reboot {
    let start = Instant::now();
    while port_present(name) && start.elapsed() < Duration::from_secs(3) {
        thread::sleep(Duration::from_millis(100));
    }
    let dropped_off = !port_present(name);
    let start = Instant::now();
    while !port_present(name) && start.elapsed() < Duration::from_secs(15) {
        thread::sleep(Duration::from_millis(200));
    }
    let port = match name {
        Some(n) => port_present(Some(n)).then(|| n.to_string()),
        None => find_screen_port().ok().flatten(),
    };
    // Give the firmware a moment after enumeration before it is sent commands.
    thread::sleep(Duration::from_millis(if dropped_off { 1000 } else { 300 }));
    Reboot { dropped_off, port }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if self.owns_marker && !self.poisoned {
            let _ = std::fs::remove_file(session_marker());
        }
    }
}
