//! Wire protocol of the Turing Smart Screen 3.5" (USB `1A86:5722`, serial `USB35INCHIPSV2`,
//! product string "UsbMonitor"), called "revision A" by the vendor's Python application.
//!
//! The command set, header packing, pixel format and serial settings were recovered with REA
//! from the vendor application's shipped bytecode (`library/lcd/lcd_comm_rev_a.pyc`,
//! `lcd_comm.pyc`, `serialize.pyc`); see `docs/PROTOCOL.md` for the evidence trail. The silent
//! HELLO and the link throughput were measured on the real device.

/// USB vendor ID of the screen (WCH).
pub const USB_VID: u16 = 0x1A86;
/// USB product ID of the screen.
pub const USB_PID: u16 = 0x5722;
/// USB serial number the vendor app uses for auto-detection.
pub const USB_SERIAL: &str = "USB35INCHIPSV2";

/// Panel width in its native (portrait) orientation.
pub const NATIVE_WIDTH: u16 = 320;
/// Panel height in its native (portrait) orientation.
pub const NATIVE_HEIGHT: u16 = 480;

/// Baud rate the vendor opens the port with. The link is USB CDC, so it does not limit speed.
pub const BAUD: u32 = 115_200;
/// Bytes in one USB packet. The panel reads a command from the start of a packet.
pub const PACKET: usize = 64;

/// Measured intake rate of the panel (two 64-byte USB packets per millisecond).
/// A full 320x480 frame (307,206 bytes) therefore takes about 2.4 s.
pub const MEASURED_BYTES_PER_SEC: u32 = 128_000;

/// Command byte, sent as the 6th byte of every command header.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Asks the model; the original Turing 3.5" does not answer.
    Hello = 69,
    /// Reboots the panel; it re-enumerates on USB.
    Reset = 101,
    /// Clears to white (only works while in portrait).
    Clear = 102,
    /// Black fill (listed by the vendor as untested).
    ToBlack = 103,
    ScreenOff = 108,
    ScreenOn = 109,
    SetBrightness = 110,
    /// 16-byte command carrying orientation and logical size.
    SetOrientation = 121,
    /// Next-generation "UsbMonitor" panels only.
    SetMirror = 122,
    /// Next-generation "UsbMonitor" panels only.
    DisplayPixels = 195,
    /// Header followed by `w*h` RGB565 little-endian pixels, row-major.
    DisplayBitmap = 197,
}

/// Panel orientation as encoded by the firmware (`100 + value` in SET_ORIENTATION).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Orientation {
    #[default]
    Portrait = 0,
    ReversePortrait = 1,
    Landscape = 2,
    ReverseLandscape = 3,
}

impl Orientation {
    pub fn is_landscape(self) -> bool {
        matches!(self, Orientation::Landscape | Orientation::ReverseLandscape)
    }

    /// Logical `(width, height)` in this orientation.
    pub fn size(self) -> (u16, u16) {
        if self.is_landscape() {
            (NATIVE_HEIGHT, NATIVE_WIDTH)
        } else {
            (NATIVE_WIDTH, NATIVE_HEIGHT)
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().replace(['_', ' '], "-").as_str() {
            "portrait" => Some(Self::Portrait),
            "reverse-portrait" | "portrait-reverse" => Some(Self::ReversePortrait),
            "landscape" => Some(Self::Landscape),
            "reverse-landscape" | "landscape-reverse" => Some(Self::ReverseLandscape),
            _ => None,
        }
    }
}

/// Packs a 6-byte command header: four 10-bit coordinates followed by the command byte.
///
/// Layout (bits): `x[9:2] | x[1:0] y[9:4] | y[3:0] ex[9:6] | ex[5:0] ey[9:8] | ey[7:0] | cmd`.
pub fn header(cmd: Command, x: u16, y: u16, ex: u16, ey: u16) -> [u8; 6] {
    debug_assert!(x < 1024 && y < 1024 && ex < 1024 && ey < 1024);
    [
        (x >> 2) as u8,
        (((x & 3) << 6) | (y >> 4)) as u8,
        (((y & 15) << 4) | (ex >> 6)) as u8,
        (((ex & 63) << 2) | (ey >> 8)) as u8,
        (ey & 255) as u8,
        cmd as u8,
    ]
}

/// A command without parameters.
pub fn simple(cmd: Command) -> [u8; 6] {
    header(cmd, 0, 0, 0, 0)
}

/// HELLO probe: six times the HELLO byte.
pub fn hello() -> [u8; 6] {
    [Command::Hello as u8; 6]
}

/// Backlight level in percent. The Turing 3.5" firmware is inverted: raw 0 is the brightest
/// and raw 255 the darkest, so 100 % maps to 0.
pub fn brightness(percent: u8) -> [u8; 6] {
    let p = u16::from(percent.min(100));
    let raw = (100 - p) * 255 / 100;
    header(Command::SetBrightness, raw, 0, 0, 0)
}

/// 16-byte SET_ORIENTATION command: header, `100 + orientation`, logical width and height
/// (big-endian), zero padding.
pub fn orientation(o: Orientation) -> [u8; 16] {
    let (w, h) = o.size();
    let mut b = [0u8; 16];
    b[..6].copy_from_slice(&simple(Command::SetOrientation));
    b[6] = 100 + o as u8;
    b[7..9].copy_from_slice(&w.to_be_bytes());
    b[9..11].copy_from_slice(&h.to_be_bytes());
    b
}

/// Commands that turn the panel dark even while it waits for up to `pending` more bytes of a
/// bitmap: backlight 0 and SCREEN_OFF in turn, each in a USB packet of its own, padded with
/// zeros. The panel takes packets as pixels until the bitmap is complete and obeys the next
/// ones. Write them in multiples of 64 bytes, so that each command starts a packet.
pub fn off_packets(pending: usize) -> Vec<u8> {
    let mut pair = [0u8; 2 * PACKET];
    pair[..6].copy_from_slice(&brightness(0));
    pair[PACKET..PACKET + 6].copy_from_slice(&simple(Command::ScreenOff));
    pair.repeat(pending.div_ceil(pair.len()) + 2)
}

/// Header announcing a `w` x `h` bitmap at `(x, y)` (end coordinates are inclusive).
pub fn bitmap_header(x: u16, y: u16, w: u16, h: u16) -> [u8; 6] {
    debug_assert!(w > 0 && h > 0);
    header(Command::DisplayBitmap, x, y, x + w - 1, y + h - 1)
}

/// RGB888 to RGB565 exactly as the vendor serializer does (`r>>3<<11 | g>>2<<5 | b>>3`).
#[inline]
pub fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    ((u16::from(r) >> 3) << 11) | ((u16::from(g) >> 2) << 5) | (u16::from(b) >> 3)
}

/// Model variants that share the revision A protocol, told apart by the HELLO reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubRevision {
    /// Original Turing Smart Screen 3.5" (no reply).
    Turing35,
    UsbMonitor35,
    UsbMonitor5,
    UsbMonitor7,
    Unknown,
}

impl SubRevision {
    pub fn describe(self) -> &'static str {
        match self {
            SubRevision::Turing35 => "Turing Smart Screen 3.5\" (no HELLO reply)",
            SubRevision::UsbMonitor35 => "UsbPCMonitor 3.5\"",
            SubRevision::UsbMonitor5 => "UsbPCMonitor 5\"",
            SubRevision::UsbMonitor7 => "UsbPCMonitor 7\"",
            SubRevision::Unknown => "unknown (unexpected HELLO reply)",
        }
    }
}

/// Interprets the reply to [`hello`].
pub fn parse_hello(reply: &[u8]) -> SubRevision {
    let all = |v: u8| reply.len() == 6 && reply.iter().all(|&b| b == v);
    if reply.is_empty() {
        SubRevision::Turing35
    } else if all(1) {
        SubRevision::UsbMonitor35
    } else if all(2) {
        SubRevision::UsbMonitor5
    } else if all(3) {
        SubRevision::UsbMonitor7
    } else {
        SubRevision::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unpack(h: [u8; 6]) -> (u16, u16, u16, u16, u8) {
        let b = h.map(u16::from);
        let x = (b[0] << 2) | (b[1] >> 6);
        let y = ((b[1] & 63) << 4) | (b[2] >> 4);
        let ex = ((b[2] & 15) << 6) | (b[3] >> 2);
        let ey = ((b[3] & 3) << 8) | b[4];
        (x, y, ex, ey, h[5])
    }

    #[test]
    fn full_frame_header_matches_device_capture() {
        // Observed while probing the real panel.
        assert_eq!(bitmap_header(0, 0, 320, 480), [0x00, 0x00, 0x04, 0xFD, 0xDF, 0xC5]);
    }

    #[test]
    fn header_roundtrips_all_coordinate_bits() {
        for &(x, y, ex, ey) in &[(0, 0, 0, 0), (1023, 1023, 1023, 1023), (319, 479, 5, 77), (513, 2, 700, 1000)] {
            assert_eq!(unpack(header(Command::DisplayBitmap, x, y, ex, ey)), (x, y, ex, ey, 197));
        }
    }

    #[test]
    fn off_packets_outlast_a_pending_bitmap() {
        for pending in [0, 1, 64, 128, 4092, 30_719, 30_720] {
            let bytes = off_packets(pending);
            assert_eq!(bytes.len() % PACKET, 0);
            // Whatever part of a packet the bitmap still takes, both commands follow whole.
            let rest = &bytes[pending.div_ceil(PACKET) * PACKET..];
            let commands: Vec<u8> = rest.chunks(PACKET).map(|p| p[5]).collect();
            assert!(commands.contains(&(Command::SetBrightness as u8)) && commands.contains(&(Command::ScreenOff as u8)));
            assert!(rest.chunks(PACKET).all(|p| p[6..].iter().all(|&b| b == 0)));
        }
    }

    #[test]
    fn orientation_command_layout() {
        assert_eq!(orientation(Orientation::Portrait), [0, 0, 0, 0, 0, 121, 100, 1, 64, 1, 224, 0, 0, 0, 0, 0]);
        assert_eq!(&orientation(Orientation::Landscape)[6..11], &[102, 1, 224, 1, 64]);
    }

    #[test]
    fn brightness_is_inverted() {
        assert_eq!(unpack(brightness(100)).0, 0);
        assert_eq!(unpack(brightness(0)).0, 255);
        assert_eq!(unpack(brightness(50)).0, 127);
        assert_eq!(brightness(100)[5], 110);
    }

    #[test]
    fn rgb565_matches_vendor_serializer() {
        assert_eq!(rgb565(255, 255, 255), 0xFFFF);
        assert_eq!(rgb565(255, 0, 0), 0xF800);
        assert_eq!(rgb565(0, 255, 0), 0x07E0);
        assert_eq!(rgb565(0, 0, 255), 0x001F);
        assert_eq!(rgb565(255, 122, 0), (31 << 11) | (30 << 5));
    }

    #[test]
    fn hello_reply_parsing() {
        assert_eq!(parse_hello(&[]), SubRevision::Turing35);
        assert_eq!(parse_hello(&[1; 6]), SubRevision::UsbMonitor35);
        assert_eq!(parse_hello(&[3; 6]), SubRevision::UsbMonitor7);
        assert_eq!(parse_hello(&[9, 9]), SubRevision::Unknown);
    }
}
