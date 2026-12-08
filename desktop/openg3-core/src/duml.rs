// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! Flip the goggles from their stock USB layout (RNDIS + mass storage + DUML
//! bulk interface) to ADB mode, over the DUML bulk interface itself.
//!
//! The command sent is the one WMS ADB-enable message, proven on firmware
//! 01.00.1600: target 0x1B (WMS), cmd_set 0x07, cmd_id 0x64, payload 0x01.
//! No other cmd_id is probed — the goggles are not swept.
//!
//! The device-facing framing (sync byte, length, CRC-8 header, CRC-16 trailer)
//! and the two CRC tables are facts about the DUML protocol: any tool that
//! speaks DUML uses the same numbers, including DJI's own.
//!
//! Interface 4 must be bound to WinUSB first (see [`crate::usb::check_zadig`]
//! and [`crate::usb::install_winusb_iface4`]); otherwise the claim is refused.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use crate::usb::{DUML_IFACE, PID, VID};

// DUML CRC-8 lookup table (initial value 0x77).
const T8: [u8; 256] = [
    0x00, 0x5E, 0xBC, 0xE2, 0x61, 0x3F, 0xDD, 0x83, 0xC2, 0x9C, 0x7E, 0x20, 0xA3, 0xFD, 0x1F, 0x41,
    0x9D, 0xC3, 0x21, 0x7F, 0xFC, 0xA2, 0x40, 0x1E, 0x5F, 0x01, 0xE3, 0xBD, 0x3E, 0x60, 0x82, 0xDC,
    0x23, 0x7D, 0x9F, 0xC1, 0x42, 0x1C, 0xFE, 0xA0, 0xE1, 0xBF, 0x5D, 0x03, 0x80, 0xDE, 0x3C, 0x62,
    0xBE, 0xE0, 0x02, 0x5C, 0xDF, 0x81, 0x63, 0x3D, 0x7C, 0x22, 0xC0, 0x9E, 0x1D, 0x43, 0xA1, 0xFF,
    0x46, 0x18, 0xFA, 0xA4, 0x27, 0x79, 0x9B, 0xC5, 0x84, 0xDA, 0x38, 0x66, 0xE5, 0xBB, 0x59, 0x07,
    0xDB, 0x85, 0x67, 0x39, 0xBA, 0xE4, 0x06, 0x58, 0x19, 0x47, 0xA5, 0xFB, 0x78, 0x26, 0xC4, 0x9A,
    0x65, 0x3B, 0xD9, 0x87, 0x04, 0x5A, 0xB8, 0xE6, 0xA7, 0xF9, 0x1B, 0x45, 0xC6, 0x98, 0x7A, 0x24,
    0xF8, 0xA6, 0x44, 0x1A, 0x99, 0xC7, 0x25, 0x7B, 0x3A, 0x64, 0x86, 0xD8, 0x5B, 0x05, 0xE7, 0xB9,
    0x8C, 0xD2, 0x30, 0x6E, 0xED, 0xB3, 0x51, 0x0F, 0x4E, 0x10, 0xF2, 0xAC, 0x2F, 0x71, 0x93, 0xCD,
    0x11, 0x4F, 0xAD, 0xF3, 0x70, 0x2E, 0xCC, 0x92, 0xD3, 0x8D, 0x6F, 0x31, 0xB2, 0xEC, 0x0E, 0x50,
    0xAF, 0xF1, 0x13, 0x4D, 0xCE, 0x90, 0x72, 0x2C, 0x6D, 0x33, 0xD1, 0x8F, 0x0C, 0x52, 0xB0, 0xEE,
    0x32, 0x6C, 0x8E, 0xD0, 0x53, 0x0D, 0xEF, 0xB1, 0xF0, 0xAE, 0x4C, 0x12, 0x91, 0xCF, 0x2D, 0x73,
    0xCA, 0x94, 0x76, 0x28, 0xAB, 0xF5, 0x17, 0x49, 0x08, 0x56, 0xB4, 0xEA, 0x69, 0x37, 0xD5, 0x8B,
    0x57, 0x09, 0xEB, 0xB5, 0x36, 0x68, 0x8A, 0xD4, 0x95, 0xCB, 0x29, 0x77, 0xF4, 0xAA, 0x48, 0x16,
    0xE9, 0xB7, 0x55, 0x0B, 0x88, 0xD6, 0x34, 0x6A, 0x2B, 0x75, 0x97, 0xC9, 0x4A, 0x14, 0xF6, 0xA8,
    0x74, 0x2A, 0xC8, 0x96, 0x15, 0x4B, 0xA9, 0xF7, 0xB6, 0xE8, 0x0A, 0x54, 0xD7, 0x89, 0x6B, 0x35,
];

// DUML CRC-16 lookup table (initial value 0x3692).
const T16: [u16; 256] = [
    0x0000, 0x1189, 0x2312, 0x329B, 0x4624, 0x57AD, 0x6536, 0x74BF, 0x8C48, 0x9DC1, 0xAF5A, 0xBED3,
    0xCA6C, 0xDBE5, 0xE97E, 0xF8F7, 0x1081, 0x0108, 0x3393, 0x221A, 0x56A5, 0x472C, 0x75B7, 0x643E,
    0x9CC9, 0x8D40, 0xBFDB, 0xAE52, 0xDAED, 0xCB64, 0xF9FF, 0xE876, 0x2102, 0x308B, 0x0210, 0x1399,
    0x6726, 0x76AF, 0x4434, 0x55BD, 0xAD4A, 0xBCC3, 0x8E58, 0x9FD1, 0xEB6E, 0xFAE7, 0xC87C, 0xD9F5,
    0x3183, 0x200A, 0x1291, 0x0318, 0x77A7, 0x662E, 0x54B5, 0x453C, 0xBDCB, 0xAC42, 0x9ED9, 0x8F50,
    0xFBEF, 0xEA66, 0xD8FD, 0xC974, 0x4204, 0x538D, 0x6116, 0x709F, 0x0420, 0x15A9, 0x2732, 0x36BB,
    0xCE4C, 0xDFC5, 0xED5E, 0xFCD7, 0x8868, 0x99E1, 0xAB7A, 0xBAF3, 0x5285, 0x430C, 0x7197, 0x601E,
    0x14A1, 0x0528, 0x37B3, 0x263A, 0xDECD, 0xCF44, 0xFDDF, 0xEC56, 0x98E9, 0x8960, 0xBBFB, 0xAA72,
    0x6306, 0x728F, 0x4014, 0x519D, 0x2522, 0x34AB, 0x0630, 0x17B9, 0xEF4E, 0xFEC7, 0xCC5C, 0xDDD5,
    0xA96A, 0xB8E3, 0x8A78, 0x9BF1, 0x7387, 0x620E, 0x5095, 0x411C, 0x35A3, 0x242A, 0x16B1, 0x0738,
    0xFFCF, 0xEE46, 0xDCDD, 0xCD54, 0xB9EB, 0xA862, 0x9AF9, 0x8B70, 0x8408, 0x9581, 0xA71A, 0xB693,
    0xC22C, 0xD3A5, 0xE13E, 0xF0B7, 0x0840, 0x19C9, 0x2B52, 0x3ADB, 0x4E64, 0x5FED, 0x6D76, 0x7CFF,
    0x9489, 0x8500, 0xB79B, 0xA612, 0xD2AD, 0xC324, 0xF1BF, 0xE036, 0x18C1, 0x0948, 0x3BD3, 0x2A5A,
    0x5EE5, 0x4F6C, 0x7DF7, 0x6C7E, 0xA50A, 0xB483, 0x8618, 0x9791, 0xE32E, 0xF2A7, 0xC03C, 0xD1B5,
    0x2942, 0x38CB, 0x0A50, 0x1BD9, 0x6F66, 0x7EEF, 0x4C74, 0x5DFD, 0xB58B, 0xA402, 0x9699, 0x8710,
    0xF3AF, 0xE226, 0xD0BD, 0xC134, 0x39C3, 0x284A, 0x1AD1, 0x0B58, 0x7FE7, 0x6E6E, 0x5CF5, 0x4D7C,
    0xC60C, 0xD785, 0xE51E, 0xF497, 0x8028, 0x91A1, 0xA33A, 0xB2B3, 0x4A44, 0x5BCD, 0x6956, 0x78DF,
    0x0C60, 0x1DE9, 0x2F72, 0x3EFB, 0xD68D, 0xC704, 0xF59F, 0xE416, 0x90A9, 0x8120, 0xB3BB, 0xA232,
    0x5AC5, 0x4B4C, 0x79D7, 0x685E, 0x1CE1, 0x0D68, 0x3FF3, 0x2E7A, 0xE70E, 0xF687, 0xC41C, 0xD595,
    0xA12A, 0xB0A3, 0x8238, 0x93B1, 0x6B46, 0x7ACF, 0x4854, 0x59DD, 0x2D62, 0x3CEB, 0x0E70, 0x1FF9,
    0xF78F, 0xE606, 0xD49D, 0xC514, 0xB1AB, 0xA022, 0x92B9, 0x8330, 0x7BC7, 0x6A4E, 0x58D5, 0x495C,
    0x3DE3, 0x2C6A, 0x1EF1, 0x0F78,
];

// DUML endpoint and command constants.
const HOST: u8 = 0x2A;
const WMS: u8 = 0x1B;
const CMDSET_WMS: u8 = 0x07;
const ADB_ENABLE_CMD_ID: u8 = 0x64;
const EP_OUT: u8 = 0x04;
const EP_IN: u8 = 0x85;

fn crc8(data: &[u8]) -> u8 {
    let mut c: u8 = 0x77;
    for &b in data {
        c = T8[(c ^ b) as usize];
    }
    c
}

fn crc16(data: &[u8]) -> u16 {
    let mut c: u16 = 0x3692;
    for &b in data {
        c = T16[((c ^ b as u16) & 0xFF) as usize] ^ (c >> 8);
    }
    c
}

fn frame(body: &[u8]) -> Vec<u8> {
    let n = body.len() + 6;
    let mut f = vec![0x55u8, (n & 0xFF) as u8, (((n >> 8) & 3) | 4) as u8];
    f.push(crc8(&f));
    f.extend_from_slice(body);
    let crc = crc16(&f);
    f.push((crc & 0xFF) as u8);
    f.push((crc >> 8) as u8);
    f
}

fn make_pkt(dst: u8, cmd_set: u8, cmd_id: u8, payload: &[u8], seq: u16) -> Vec<u8> {
    let mut body = vec![HOST, dst, (seq & 0xFF) as u8, (seq >> 8) as u8, 0x40, cmd_set, cmd_id];
    body.extend_from_slice(payload);
    frame(&body)
}

/// The DUML identify handshake: four init packets then twenty-four probes.
/// The goggles answer with a `</dji>`-closed XML identifier.
fn handshake_packets() -> Vec<Vec<u8>> {
    let init: [&[u8]; 4] = [
        &[0x2A, 0x1F, 0x10, 0x27, 0x40, 0x00, 0x01],
        &[0x2A, 0x5C, 0x11, 0x27, 0x40, 0x00, 0x51, 0x04],
        &[0x2A, 0x9C, 0x12, 0x27, 0x42, 0x00, 0x32, 0x00],
        &[0x2A, 0x9C, 0x13, 0x27, 0x42, 0x00, 0x32, 0x31, 0x31, 0x00, 0x00, 0x00],
    ];
    let mut v: Vec<Vec<u8>> = init.iter().map(|b| frame(b)).collect();
    for i in 0u16..24 {
        let body = [
            0x2A, 0xBC, (0x14 + i) as u8, 0x27, 0x40, 0x00, 0x4F, 0x01, 0x00, i as u8, 0x00, 0x00,
            0xE8, 0x03, 0x00, 0x00,
        ];
        v.push(frame(&body));
    }
    v
}

enum In {
    Data(Vec<u8>),
    Timeout,
    Closed,
}

struct Delay {
    fired: Arc<AtomicBool>,
    armed: bool,
    dur: Duration,
}

impl Future for Delay {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.fired.load(Ordering::Acquire) {
            return Poll::Ready(());
        }
        if !self.armed {
            self.armed = true;
            let fired = self.fired.clone();
            let waker = cx.waker().clone();
            let dur = self.dur;
            std::thread::spawn(move || {
                std::thread::sleep(dur);
                fired.store(true, Ordering::Release);
                waker.wake();
            });
        }
        Poll::Pending
    }
}

fn block_on_timeout<T>(fut: impl Future<Output = T>, ms: u64) -> Option<T> {
    pollster::block_on(async {
        let mut fut = std::pin::pin!(fut);
        let mut delay = std::pin::pin!(Delay {
            fired: Arc::new(AtomicBool::new(false)),
            armed: false,
            dur: Duration::from_millis(ms),
        });
        std::future::poll_fn(|cx| {
            if let Poll::Ready(v) = fut.as_mut().poll(cx) {
                return Poll::Ready(Some(v));
            }
            match delay.as_mut().poll(cx) {
                Poll::Ready(()) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            }
        })
        .await
    })
}

fn bulk_out(iface: &nusb::Interface, data: &[u8]) -> Result<(), String> {
    let fut = async { iface.bulk_out(EP_OUT, data.to_vec()).await.into_result() };
    match block_on_timeout(fut, 2000) {
        Some(Ok(_)) => Ok(()),
        Some(Err(e)) => Err(format!("the goggles did not take the command ({e}) — still starting?")),
        None => Err("the goggles did not take the command (timed out) — still starting?".into()),
    }
}

fn bulk_in(iface: &nusb::Interface, max: usize, ms: u64) -> In {
    let fut = async {
        iface
            .bulk_in(EP_IN, nusb::transfer::RequestBuffer::new(max))
            .await
            .into_result()
    };
    match block_on_timeout(fut, ms) {
        Some(Ok(d)) => In::Data(d),
        Some(Err(_)) => In::Closed,
        None => In::Timeout,
    }
}

fn drain(iface: &nusb::Interface) {
    for _ in 0..15 {
        if !matches!(bulk_in(iface, 65536, 200), In::Data(_)) {
            break;
        }
    }
}

fn contains(h: &[u8], n: &[u8]) -> bool {
    h.windows(n.len()).any(|w| w == n)
}

fn reassemble(blob: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= blob.len() {
        if blob[i] != 0x55 {
            i += 1;
            continue;
        }
        let len = blob[i + 1] as usize | (((blob[i + 2] & 0x03) as usize) << 8);
        if len < 6 || i + len > blob.len() {
            i += 1;
            continue;
        }
        out.extend_from_slice(&blob[i + 4..i + len - 2]);
        i += len;
    }
    out
}

fn attr(s: &str, key: &str) -> Option<String> {
    let i = s.find(key)? + key.len();
    let rest = &s[i..];
    let v = rest[..rest.find('"')?].trim();
    (!v.is_empty()).then(|| v.to_string())
}

fn device_version(blob: &[u8]) -> Option<String> {
    let text: String = reassemble(blob)
        .iter()
        .map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { ' ' })
        .collect();
    let id = attr(&text, "id=\"");
    let fw = attr(&text, "formal=\"").or_else(|| attr(&text, "version=\""));
    match (id, fw) {
        (Some(d), Some(f)) => Some(format!("{d} fw {f}")),
        (Some(d), None) => Some(d),
        (None, Some(f)) => Some(format!("fw {f}")),
        _ => None,
    }
}

/// A line of progress to report during the flip.
pub type Log<'a> = &'a dyn Fn(String);

/// Switch the goggles from stock USB mode to ADB mode (both apps). On Windows,
/// installs the WinUSB driver on interface 4 first if it is not already bound
/// (one UAC prompt). Then runs [`enable_adb`]. Returns once the goggles drop off
/// the bus to re-enumerate — ADB comes up on its own a couple of seconds later.
pub fn switch_to_adb(log: Log<'_>) -> Result<(), String> {
    use crate::usb::{self, Mode};
    // 1. the goggles must be present, and in normal USB mode (interface 4).
    match usb::scan().mode {
        Mode::Normal => {}
        Mode::Adb => {
            log("Goggles already in ADB mode — nothing to do.".into());
            return Ok(());
        }
        Mode::Absent => return Err("goggles not plugged in".into()),
        Mode::Other => return Err("goggles present but not in normal mode (booting, re-enumerating?)".into()),
    }
    // 2. interface 4 must be bound to WinUSB (Windows only).
    #[cfg(windows)]
    if matches!(usb::check_zadig(), usb::Zadig::Missing(_)) {
        usb::install_winusb_iface4(log)?;
        // give Windows a moment to bind the newly-installed driver.
        std::thread::sleep(Duration::from_secs(2));
    }
    // 3. the DUML flip itself. No fallback probe: the one known command only.
    enable_adb(log)
}

/// Run the DUML identify handshake on interface 4 and send the one WMS
/// ADB-enable command. Returns once the goggles drop off the bus (they
/// re-enumerate as an Android ADB device). No other command is tried.
pub fn enable_adb(log: Log<'_>) -> Result<(), String> {
    let info = nusb::list_devices()
        .map_err(|e| format!("USB list: {e}"))?
        .find(|d| d.vendor_id() == VID && d.product_id() == PID)
        .ok_or("goggles not found on USB")?;
    let dev = info.open().map_err(|e| format!("USB open: {e}"))?;
    let iface = dev
        .claim_interface(DUML_IFACE)
        .map_err(|e| {
            if cfg!(windows) {
                format!("interface 4 not available ({e}). WinUSB driver missing, or DJI Assistant holding it?")
            } else {
                format!("interface 4 not available ({e}). Is DJI Assistant (or another app) holding the goggles?")
            }
        })?;

    drain(&iface);
    log("DUML handshake…".into());
    let mut blob = Vec::new();
    let mut ok = false;
    for (i, pkt) in handshake_packets().iter().enumerate() {
        bulk_out(&iface, pkt)?;
        std::thread::sleep(Duration::from_millis(if i < 4 { 50 } else { 60 }));
        if let In::Data(d) = bulk_in(&iface, 65536, 300) {
            blob.extend_from_slice(&d);
            if contains(&blob, b"</dji>") {
                ok = true;
                break;
            }
        }
    }
    if !ok {
        for _ in 0..20 {
            if let In::Data(d) = bulk_in(&iface, 65536, 300) {
                blob.extend_from_slice(&d);
                if contains(&blob, b"</dji>") {
                    ok = true;
                    break;
                }
            }
        }
    }
    if !ok {
        return Err("the goggles did not answer the DUML handshake (no </dji>)".into());
    }
    match device_version(&blob) {
        Some(v) => log(format!("Goggles: {v}")),
        None => log("Handshake OK".into()),
    }

    std::thread::sleep(Duration::from_millis(200));
    drain(&iface);
    log(format!("Sending the ADB-enable command (cmd_id 0x{ADB_ENABLE_CMD_ID:02x})…"));
    let pkt = make_pkt(WMS, CMDSET_WMS, ADB_ENABLE_CMD_ID, &[0x01], 0x2711);
    if bulk_out(&iface, &pkt).is_err() {
        return Ok(()); // already gone: the switch took
    }
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if let In::Closed = bulk_in(&iface, 1024, 150) {
            return Ok(());
        }
    }
    Err("the goggles did not switch to ADB mode (no USB disconnect). \
         No other command is tried, by design."
        .into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn enable_packet_matches_known_bytes() {
        // the one command the goggles answer on fw 01.00.1600.
        let p = super::make_pkt(0x1b, 0x07, 0x64, &[0x01], 0x2711);
        let hex: String = p.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "550e04662a1b112740076401349d");
    }
}
