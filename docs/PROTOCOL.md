# Turing Smart Screen 3.5" protocol notes

Notes on the protocol of the Turing Smart Screen 3.5" (the vendor app calls it "revision A"):
how it was recovered and what was measured on a real unit.

## Device

| Property | Value |
| --- | --- |
| USB ID | `1A86:5722` (WCH), serial `USB35INCHIPSV2`, product string "UsbMonitor" |
| Interface | USB CDC-ACM (Windows `usbser.sys`), shows up as a COM port |
| USB speed | Full speed, 64-byte bulk packets |
| Panel | 320 x 480, portrait native, RGB565 |
| HELLO reply | None (this is how the original Turing 3.5" is identified) |

## Where this comes from

**Static analysis (REA).** The vendor app, Turing System Monitor 3.9.7, is a PyInstaller build
(Python 3.13) of the open-source project turing-smart-screen-python. REA inventoried
`main.exe`, extracted its bytecode and decoded the code objects listed below. No vendor code is
copied into this repository; only protocol facts are used.

| What | Artifact | REA evidence |
| --- | --- | --- |
| Executable inventory | `main.exe`, sha256 `205c365585c85dc03b2a04fc0018d240ef6b885328308602e8ae31bb704c52e6` | `ev_7bf84162824522c6b27985aedb440a8362f89efe0204f1c6efbf2f48a5cb0d55`, extraction `ev_bd51ca6211fa124e0019fd6a60796e3777f8dfe5626ef0efc39492815abc7cfb` |
| Command IDs, header packing, orientation, brightness | `library/lcd/lcd_comm_rev_a.pyc` | `ev_4362fadb6c7715f7692e3cb6e016c4ec5027039e25e0fbc8a7b6900d13aafd54`, code objects `ev_02d9c1172171a09c49bba9b6337e74544e63afca832cc698c1d274396e9b1a40` |
| Serial settings, write queue | `library/lcd/lcd_comm.pyc` | `ev_6e560e2deb3e5ded2a8a7b6b7acf0b5bcdc204c13922926c9daaa9771b756f3c`, view `ev_06febeebcfa349f6acda406a806793803f7b7508de6cf5eb0c07957f20ffcdcc` |
| RGB565 conversion | `library/lcd/serialize.pyc` | `ev_0658d28d4f07d3abc2cfa8b7218f34986343ddfb257ba7fbd3dddf713d5cf184`, view `ev_fd3248807c39a6eee68be8fc00ba71e5e0b8726a5723d165c661f6effad0c3c9` |
| Update scheduling | `library/scheduler.pyc` | `ev_4c84b0952c339036e93cd50caa29e055ca9678fdc33373f2ec82c8a69fbc2df9`, view `ev_8f8d8bd58036d5a627a541cd5df0ecb819726d0b46f7908de7b2d6560af93d27` |
| Start-up order | `library/display.pyc` | `ev_f7c2831358e1678e821500aa03d207b1cb80ac8ba46860305d46d2e57a647303`, view `ev_410a4bbbdfd55359098ea6b692f1a48129c24f68f68639304ecd6ff84eda65c3` |

**Measurements.** Everything under "Measured" below was observed on the real panel with this
repository's `bench` command and small probe scripts.

## Serial settings

The vendor opens the port at 115200 baud with RTS/CTS handshaking and DTR on. Baud rate does not
matter for CDC. The panel never asserts CTS, yet writes complete, so the driver uses no flow
control and simply asserts DTR and RTS.

## Command header

Every command starts with 6 bytes: four 10-bit coordinates, then the command byte.

```
b0 = x >> 2
b1 = (x & 3) << 6 | y >> 4
b2 = (y & 15) << 4 | ex >> 6
b3 = (ex & 63) << 2 | ey >> 8
b4 = ey & 255
b5 = command
```

| Command | Byte | Notes |
| --- | --- | --- |
| HELLO | 69 | Sent as six 69s. The original Turing 3.5" does not reply. Other models reply with six 1s (UsbMonitor 3.5"), 2s (5") or 3s (7"). |
| RESET | 101 | Reboots the panel (verified: drops off USB, back on the same COM port after ~2-3 s). |
| CLEAR | 102 | Fills white. The vendor switches to portrait first because it misbehaves otherwise. |
| TO_BLACK | 103 | Fills black. The vendor marks it untested, but it works, and like CLEAR keeps the panel busy for 715 ms. |
| SCREEN_OFF / SCREEN_ON | 108 / 109 | Turns the panel dark, and on again. It takes commands and pictures while it is off. |
| SET_BRIGHTNESS | 110 | Level in the x field, inverted: 0 is brightest, 255 darkest. The vendor sends `(100 - percent) * 255 / 100`. |
| SET_ORIENTATION | 121 | 16 bytes: header, `100 + orientation`, width (big-endian u16), height (big-endian u16), 5 zero bytes. Orientation: 0 portrait, 1 reverse portrait, 2 landscape, 3 reverse landscape. |
| SET_MIRROR, DISPLAY_PIXELS | 122, 195 | For newer "UsbMonitor" panels; not used here. |
| DISPLAY_BITMAP | 197 | Header with `(x, y)` and inclusive end `(ex, ey)`, then `(ex-x+1)*(ey-y+1)` pixels. |

Pixels are RGB565 little-endian, row-major, converted exactly as the vendor does:
`(r >> 3) << 11 | (g >> 2) << 5 | b >> 3`.

Example: a full portrait frame is `00 00 04 FD DF C5` followed by 307,200 pixel bytes.

Vendor start-up order: optional RESET, HELLO, SCREEN_ON, SET_BRIGHTNESS, SET_ORIENTATION.

## Measured

| Test | Result |
| --- | --- |
| Full frame (307,206 bytes) in one write | 2,400 ms every time, a fixed ~125 KiB/s (two 64-byte packets per millisecond) |
| Full frame sent the vendor's way (header, then 2,560-byte chunks) | 2,532 ms |
| One small write (38 bytes) | ~0.45 ms, the round trip of one USB write |
| 24x32 blit (a digit) | 12 ms, 83 updates per second, exactly what its pixel count predicts |
| Two bitmaps in one write, the second header 6 bytes into a 64-byte packet | 1,766 ms (twice) instead of the 2,400 ms its pixel count needs |
| Header and pixels in the same write (photo of the panel) | Every image drawn about 29 pixels too far left, the cut-off part wrapped to the right edge |
| Dashboard, header and pixels in separate writes sent back to back | Firmware locked up after 48.8 s (7,078 writes) |
| Dashboard, writes at least 1 ms apart, pixels in 2,560-byte writes | Ran 2 minutes (14,693 writes), stopped cleanly; restarted at once, it locked up after 11 s (1,644 writes) |
| `turing-screen stress --size 16x4`: 16x4 bitmaps at 263 per second, 1 ms gaps | Locked up after 29 s (7,711 bitmaps) |
| Same with a 10 ms rest after each bitmap (78 per second) | Locked up after 30 s (2,328 bitmaps) |
| `stress --size 32x32`: 2 KB bitmaps at 53 per second | Locked up after 242 s (12,955 bitmaps) |
| `stress --size 16x4` again, same conditions as the first run | Locked up after 156 s (41,146 bitmaps) |
| `stress --size 64x32`: 4 KB bitmaps at 28 per second | Locked up after 51 s (1,442 bitmaps) |
| `stress --size 16x4 --pause-ms 1000`: one bitmap per second | Locked up after 464 s (463 bitmaps) |
| Port cycle (`IOCTL_USB_HUB_CYCLE_PORT`) on a locked-up panel, as administrator | Back on USB after 0.4 s and working, every time (7 times) |
| Dashboard at about 55 bitmaps per second (13 updates per second, 24 KB/s), 5 minutes | No lock-up |
| Dashboard at 8 bitmaps per second (1.2 updates per second, 50 KB/s), 12 minutes, with the replug task, starting on a locked-up panel | Locked up 213 s and 64 s after connecting, then ran the last 7 minutes. Recovered all three times without a prompt, drawing again 4 to 5 s after each lock-up |
| Dashboard at about 57 bitmaps per second (13 updates per second, 27 KB/s), 5 minutes, with the replug task, starting on a locked-up panel | Locked up 187 s after connecting. Recovered both times without a prompt, drawing again 4 to 5 s later |
| CTS, DSR and DCD while a full frame is sent | Always low; with RTS/CTS handshaking the frame takes the same 2.4 s |
| CLEAR and TO_BLACK | The next command waits 715 ms, every time. After an unknown command (104) it does not wait |
| SCREEN_OFF, 60 ms later SCREEN_ON and a 64x64 bitmap, 60 times | No error. Bitmaps take the same 70 ms while the panel is off |
| A command padded with zeros to a 64-byte packet, alone and as the second packet of a write | Obeyed |
| A bitmap cut short (at 4,096 and 4,100 of its 8,192 bytes, at 1,000 and 30,719 of 30,720), then padded commands | Taken as pixels until the bitmap was complete, then obeyed, every time |
| Port cycle in the middle of a bitmap | The panel still waits for the rest of it: the cycle resets its USB, not its firmware |

The intake rate is the panel's own limit. It is the reason a full repaint is always visible as a
top-to-bottom wipe, whatever the host does.

## Framing: the header gets a packet of its own

The firmware reads a command from the first bytes of a 64-byte USB packet. Two rules follow:

1. **A command must start a packet.** A header in the middle of a packet is not parsed. In the
   two-bitmaps test the second header was lost and the remaining bytes were not drawn as an
   image, so the write finished early.
2. **Pixel data must start in the packet after the header.** Pixel bytes in the header's own
   packet are not drawn. With the header and pixels in one write, a photo of the running panel
   showed the whole picture shifted left by about 29 pixels, the 58 bytes that fit after the
   header, with the left edge wrapped round to the right and every updated area garbled.

Each write on Windows starts a new USB transfer and so a new packet. A host must therefore send
a bitmap as two writes, the header and then the pixels, and every other command as a write of
its own. That is exactly what the vendor app does, which is why it never hits either rule.
Timing tests cannot catch a mistake here, because a misdrawn bitmap takes as long as a correct
one; only looking at the panel does.

Correct framing does not prevent the lock-ups described under hazard 2, and neither does the
vendor's pacing (one write per 1 ms tick, pixels in 2,560-byte pieces), which this driver also
uses (`--gap-ms`, default 1).

## Turning it off

The panel runs on USB power, which stays on while the PC sleeps and, on many PCs, while it is
off. So the driver turns the panel off itself:

1. SET_BRIGHTNESS 0 and SCREEN_OFF, each twice. That takes 5 ms.
2. SET_ORIENTATION portrait and TO_BLACK. The fill runs on inside the panel for 0.7 s, so that no
   stale picture shows when the panel is lit again.

The panel obeys none of this before the bitmap it is receiving is complete, and a full frame
takes 2.4 s, longer than the 2 s or so that Windows waits before a sleep. The link therefore
sends large rectangles in strips of at most 30,720 bytes, a quarter of a second each, and can
stop after any of them.

After a broken connection the panel may still be waiting for the rest of a strip. Rebooting it
(hazard 1) would take seconds and light it up. Instead the driver sends 484 packets,
SET_BRIGHTNESS 0 and SCREEN_OFF in turn, each padded with zeros to 64 bytes: the panel takes
them as pixels until the strip is complete, and obeys the next ones. This turned it off 0.3 s
after its connection broke. When its USB has locked up (hazard 2) a port cycle comes first. That
should add up to about 0.8 s, but there has been no lock-up yet to test it with.

## Why the vendor app looks slow

The vendor app redraws every widget as a whole image on a fixed interval (CPU load every second,
temperatures and clocks every few seconds). Each redraw is a rectangle written top to bottom at
125 KiB/s, which is the scan line you see. Its update queue is drained one item per 1 ms
scheduler tick, so when the panel is busy, stale images queue up behind each other.

## Hazards found while testing

1. **An interrupted bitmap poisons the stream.** If a process stops in the middle of a
   bitmap, the firmware keeps treating later bytes as pixels until the announced count has
   arrived. Closing and reopening the port does not reset it. Recovery that works from any state
   (verified): stream RESET bytes (`0x65`). They are consumed as pixels until the pending bitmap
   is complete; the next packet then starts with six of them, which is a RESET. Recovery from a
   panel left waiting for 207,200 pixel bytes took 4.9 s. This driver writes a session marker
   file and runs this recovery automatically when the previous session did not end cleanly.
2. **The panel's USB locks up while SignalRGB runs** (see the trigger below). What happens:
   * The panel stops answering on USB about 2 ms into the descriptor request: the host's
     transfers to it fail with transaction errors (`STATUS_UNSUCCESSFUL`, USBD status
     `0xC0000011`, `USBD_STATUS_XACT_ERROR`), the pending read on its bulk IN pipe first.
   * A write fails with "A device attached to the system is not functioning" (Windows error
     31), and so does every later write and every attempt to open the port, from any process.
   * The panel stays enumerated and keeps its last picture, but stops answering on USB: a
     GET_DESCRIPTOR (string) request through the hub fails within 0.5 ms, too fast to have
     reached the panel. Windows logs no USB error.
   * Power-cycling its hub port (`IOCTL_USB_HUB_CYCLE_PORT`) brings it back: the panel
     re-enumerates within 0.4 s and works again. Windows grants that request only to
     administrators; otherwise it fails with error 31. Replugging the cable does the same. Once
     the panel also came back by itself, 15 minutes after a lock-up.
   * Ejecting the device (`CM_Request_Device_Eject`), which needs no administrator rights,
     makes things worse: the device then stays "held for eject" until its port is cycled. A
     serial break or DTR/RTS toggling does nothing.
   * After a port cycle the firmware is still inside the bitmap it was receiving, so the
     driver reboots the panel (the recovery of hazard 1) before drawing again.

   **The trigger.** SignalRGB, a lighting app, lists the PC's serial ports about once a second,
   with Qt's `QSerialPortInfo`. For every USB serial device, Qt (`Qt6SerialPort.dll`,
   disassembled) reads three string descriptors through the device's hub
   (`IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION`): the languages (index 0), the maker and the
   product. They reach the panel as three control transfers 2 and 3 ms apart. USB traces (the
   USBXHCI, UCX and USBHUB3 ETW providers) of six lock-ups show each one starting about 2 ms
   after the second or third of these started. The reads take under 1 % of the time, so six out
   of six is no coincidence. With SignalRGB running the panel locked up every 2 minutes on
   average; in the nearly three hours of drawing after it was closed, not once.

   The reads alone do not do it. A test program sent the same three requests 2,866 times, with
   small bitmaps arriving in the middle of them, and read the product string another 2,001 times
   during larger ones, all without a lock-up, with the backlight off and at 100 %. What else
   SignalRGB does at those moments is unknown. A plugin in `Documents\WhirlwindFX\Plugins` that
   replaces SignalRGB's own for this screen (`Plugins\Turzx`) makes no difference, since it is Qt
   that reads the strings. Device and configuration descriptor requests never reach the panel:
   the hub driver answers them from its cache.

   This explains why the lock-ups came at the same rate whatever was sent.

   The rest of this hazard is the history from before the trigger was known. The lock-ups came
   at random times, at the same rate whatever was sent. Stress runs froze after
   29 s to 8 minutes, from 16x4 bitmaps at 263 per second (35 KB/s) to 64x32 bitmaps at 28 per
   second (115 KB/s). One bitmap per second (0.13 KB/s) froze after 464 s, having sent 463
   bitmaps, where other runs sent up to 41,146. Dashboard runs froze after 11 s to 3.5 minutes,
   whether header and pixels shared a write or not, whether writes were 1 ms apart or back to
   back, and whether the dashboard sent 50 to 160 small rectangles per second or 8 larger ones;
   four runs were stopped after 2 to 7 minutes without a lock-up. Over all 18 runs the panel
   locked up once every 3 minutes on average. Counting bitmaps, writes or bytes instead of time
   fits the runs far worse. Then the dashboard ran at sign-in for two hours with 45 lock-ups,
   2.5 minutes apart on average (median 1.5 minutes, 4 s to 13 minutes). The rate was not
   steady: one per 7 minutes until mid-afternoon, then one every 1 to 2 minutes. The dashboard
   now logs the PC's load, GPU temperature and power with each lock-up, to tell whether they
   follow load or heat. Lock-ups came more often while the CPU was busy: eight in eight
   minutes during a compile. The vendor app is not immune:
   its log shows five "Failed to send serial data to device" errors in its first week on this
   unit, 1 to 15 minutes after it started, each followed by COM3 being gone a second later (here
   the port stays). Its later sessions, of unknown length, logged none. The panel never sends
   anything back (0 bytes in every test), so an unread receive buffer is not the cause, and
   Windows' CDC driver ignores RTS/CTS, so the vendor's handshaking setting makes no difference.

   Since sending less does not help, this driver does not throttle the traffic. When the panel
   locks up, it cycles the panel's port through a scheduled task that `turing-screen replug
   --install` sets up, reboots the panel and repaints. In testing it was drawing again 4 to 5 s
   after each lock-up.
3. **SCREEN_OFF is safe.** An early lock-up showed at the dashboard's exit, right after
   SCREEN_OFF, while SignalRGB was running. With SignalRGB closed, turning the panel off and on
   60 times caused none.

## Dashboard on the device

Measured with `turing-screen run --stats` on this unit, paced as above: 11 to 16 updates per
second at 15 to 34 KB/s, about 4 to 5 rectangles per update, the link busy 22 to 44 % of the
time.
Before pacing it sent 15 to 17 updates per second using about 4 % of one CPU core and 65 MB of
memory. While SignalRGB probed it, it locked up every 1 to 7 minutes on average (hazard 2) and,
with the replug task installed, drew again 4 to 5 s later (median 4 s, at most 20 s over 45
lock-ups).

## Open questions

* What it takes, besides string descriptor reads, to lock the panel up (hazard 2).
* Whether bitmaps under 64 pixels (two packets) are safe; the driver widens smaller
  rectangles so it never sends them.
* Whether TO_BLACK and CLEAR accept a sub-rectangle.
