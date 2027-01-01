//! A bridge to OpenRGB: when its SDK server is running (OpenRGB > SDK Server > Start, or
//! `openrgb --server`), every device it knows shows up in halo too: RAM, GPUs, Gigabyte and MSI
//! boards, keyboards... halo still renders the effects; OpenRGB only passes the colors on.
//!
//! Protocol version 0 of the OpenRGB SDK, little endian. Every packet: "ORGB", device index,
//! packet id and payload size (u32 each), then the payload. Devices halo drives itself are
//! skipped by their /dev/hidraw location so two programs don't fight over one device.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{Driver, Shape, ZoneInfo};
use crate::color::Rgb;

pub const PORT: u16 = 6742;

const REQUEST_CONTROLLER_COUNT: u32 = 0;
const REQUEST_CONTROLLER_DATA: u32 = 1;
const SET_CLIENT_NAME: u32 = 50;
const UPDATE_ZONE_LEDS: u32 = 1051;
const SET_CUSTOM_MODE: u32 = 1100;
const UPDATE_MODE: u32 = 1101;

type Conn = Arc<Mutex<TcpStream>>;

fn send(s: &mut TcpStream, dev: u32, id: u32, payload: &[u8]) -> io::Result<()> {
    let mut p = Vec::with_capacity(16 + payload.len());
    p.extend_from_slice(b"ORGB");
    p.extend_from_slice(&dev.to_le_bytes());
    p.extend_from_slice(&id.to_le_bytes());
    p.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    p.extend_from_slice(payload);
    s.write_all(&p)
}

/// The next packet with id `want`, skipping notifications.
fn recv(s: &mut TcpStream, want: u32) -> io::Result<Vec<u8>> {
    for _ in 0..32 {
        let mut h = [0u8; 16];
        s.read_exact(&mut h)?;
        if &h[..4] != b"ORGB" {
            return Err(io::Error::other("not an OpenRGB server"));
        }
        let id = u32::from_le_bytes(h[8..12].try_into().unwrap());
        let len = u32::from_le_bytes(h[12..16].try_into().unwrap()) as usize;
        if len > 16 << 20 {
            return Err(io::Error::other("oversized packet"));
        }
        let mut body = vec![0u8; len];
        s.read_exact(&mut body)?;
        if id == want {
            return Ok(body);
        }
    }
    Err(io::Error::other("no answer from OpenRGB"))
}

/// Throws away the notifications the server pushes, so the socket doesn't fill up.
fn drain(s: &mut TcpStream) -> io::Result<()> {
    s.set_nonblocking(true)?;
    let mut junk = [0u8; 4096];
    let result = loop {
        match s.read(&mut junk) {
            Ok(0) => break Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the OpenRGB server closed the connection")),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break Ok(()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => break Err(e),
        }
    };
    s.set_nonblocking(false)?;
    result
}

/// Reads the fields of a controller description.
struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn take(&mut self, n: usize) -> io::Result<&[u8]> {
        let s = self.b.get(self.at..self.at + n).ok_or_else(|| io::Error::other("short controller data"))?;
        self.at += n;
        Ok(s)
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn string(&mut self) -> io::Result<String> {
        let n = self.u16()? as usize;
        let raw = self.take(n)?;
        Ok(String::from_utf8_lossy(raw).trim_end_matches('\0').to_owned())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Controller {
    pub kind: u32,
    pub name: String,
    pub serial: String,
    pub location: String,
    /// (name, type, leds)
    pub zones: Vec<(String, u32, usize)>,
    pub custom: Option<(u32, Vec<u8>)>,
}

impl Controller {
    /// Gigabyte GPUs keep their own effect until the mode is written to them.
    fn mode_packet(&self) -> Option<Vec<u8>> {
        let (index, mode) = self.custom.as_ref()?;
        let mut p = Vec::with_capacity(8 + mode.len());
        p.extend_from_slice(&(8 + mode.len() as u32).to_le_bytes());
        p.extend_from_slice(&index.to_le_bytes());
        p.extend_from_slice(mode);
        Some(p)
    }

    fn mode_saved(&self) -> bool {
        const AUTOMATIC_SAVE: u32 = 1 << 9;
        self.custom.as_ref().is_some_and(|(_, mode)| {
            let mut c = Cursor { b: mode, at: 0 };
            c.string().and_then(|_| c.u32()).and_then(|_| c.u32()).is_ok_and(|flags| flags & AUTOMATIC_SAVE != 0)
        })
    }
}

fn enter_direct(s: &mut TcpStream, index: u32, c: &Controller) -> io::Result<()> {
    send(s, index, SET_CUSTOM_MODE, &[])?;
    c.mode_packet().map_or(Ok(()), |m| send(s, index, UPDATE_MODE, &m))
}

/// Parses a REQUEST_CONTROLLER_DATA answer (protocol 0).
pub fn parse(body: &[u8]) -> io::Result<Controller> {
    let mut c = Cursor { b: body, at: 0 };
    let _size = c.u32()?;
    let kind = c.u32()?;
    let name = c.string()?;
    let _description = c.string()?;
    let _version = c.string()?;
    let serial = c.string()?;
    let location = c.string()?;
    let modes = c.u16()?;
    let _active = c.u32()?;
    let rank = |n: &str| ["Direct", "Custom", "Static"].iter().position(|m| *m == n);
    let mut custom: Option<(usize, u32, Vec<u8>)> = None;
    for i in 0..modes {
        let start = c.at;
        let mname = c.string()?;
        // value, flags, speed min/max, colors min/max, speed, direction, color mode
        c.take(9 * 4)?;
        let colors = c.u16()? as usize;
        c.take(colors * 4)?;
        if let Some(k) = rank(&mname) {
            if custom.as_ref().is_none_or(|(best, ..)| k < *best) {
                custom = Some((k, i as u32, body[start..c.at].to_vec()));
            }
        }
    }
    let nzones = c.u16()?;
    let mut zones = Vec::new();
    for _ in 0..nzones {
        let zname = c.string()?;
        let ztype = c.u32()?;
        let _min = c.u32()?;
        let _max = c.u32()?;
        let count = c.u32()? as usize;
        let matrix = c.u16()? as usize;
        c.take(matrix)?;
        zones.push((zname, ztype, count));
    }
    Ok(Controller { kind, name, serial, location, zones, custom: custom.map(|(_, i, m)| (i, m)) })
}

pub fn same_device(location: &str, own: &str) -> bool {
    // /dev/hidraw1 isn't /dev/hidraw10
    !own.is_empty() && location.match_indices(own).any(|(at, _)| !location[at + own.len()..].starts_with(|c: char| c.is_ascii_alphanumeric()))
}

pub struct Bridged {
    conn: Conn,
    index: u32,
    c: Controller,
}

/// Devices from a running OpenRGB server, minus those at `skip` locations (/dev/hidrawN) and
/// keys already open. Nothing (and no error) when no server is running.
pub fn detect(skip_locations: &[String], open: &[String]) -> Vec<Box<dyn Driver>> {
    let addr: SocketAddr = ([127, 0, 0, 1], PORT).into();
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(150)) else { return Vec::new() };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = s.set_nodelay(true);
    let mut found: Vec<(u32, Controller)> = Vec::new();
    let result = (|| -> io::Result<()> {
        send(&mut s, 0, SET_CLIENT_NAME, b"halo\0")?;
        send(&mut s, 0, REQUEST_CONTROLLER_COUNT, &[])?;
        let n = recv(&mut s, REQUEST_CONTROLLER_COUNT)?;
        let count = u32::from_le_bytes(n.get(..4).ok_or_else(|| io::Error::other("bad count"))?.try_into().unwrap());
        for i in 0..count.min(64) {
            send(&mut s, i, REQUEST_CONTROLLER_DATA, &[])?;
            let c = parse(&recv(&mut s, REQUEST_CONTROLLER_DATA)?)?;
            found.push((i, c));
        }
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!("halo: OpenRGB: {e}");
        return Vec::new();
    }
    let conn: Conn = Arc::new(Mutex::new(s));
    let mut out: Vec<Box<dyn Driver>> = Vec::new();
    for (index, c) in found {
        let dup = skip_locations.iter().any(|p| same_device(&c.location, p));
        let b = Bridged { conn: conn.clone(), index, c };
        if dup || open.contains(&b.key()) || b.c.zones.iter().all(|z| z.2 == 0) {
            continue;
        }
        let ok = enter_direct(&mut conn.lock().unwrap(), index, &b.c);
        if ok.is_ok() {
            out.push(Box::new(b));
        }
    }
    out
}

impl Driver for Bridged {
    fn name(&self) -> String {
        self.c.name.clone()
    }
    fn key(&self) -> String {
        let id = if self.c.serial.is_empty() { &self.c.location } else { &self.c.serial };
        format!("openrgb:{}:{}", self.c.name, id)
    }
    fn detail(&self) -> String {
        "through OpenRGB".into()
    }
    fn location(&self) -> String {
        self.c.location.clone()
    }
    /// EVision keyboards (Redragon and others) blink on every write, even of the same colors.
    fn refresh_interval(&self) -> Option<Duration> {
        None
    }

    fn zones(&self) -> Vec<ZoneInfo> {
        self.c
            .zones
            .iter()
            .map(|(name, kind, leds)| ZoneInfo {
                name: name.clone(),
                shape: if *kind == 0 || *leds <= 6 { Shape::Spots } else { Shape::Strip },
                leds: *leds,
                // sizes are set in OpenRGB
                configurable: false,
                max_leds: *leds,
            })
            .collect()
    }

    fn set_zone(&mut self, zone: usize, colors: &[Rgb]) -> io::Result<()> {
        let n = colors.len().min(self.c.zones.get(zone).map_or(0, |z| z.2));
        let mut p = Vec::with_capacity(10 + n * 4);
        let size = (4 + 4 + 2 + n * 4) as u32;
        p.extend_from_slice(&size.to_le_bytes());
        p.extend_from_slice(&(zone as u32).to_le_bytes());
        p.extend_from_slice(&(n as u16).to_le_bytes());
        for c in &colors[..n] {
            p.extend_from_slice(&[c.0, c.1, c.2, 0]);
        }
        let mut s = self.conn.lock().unwrap();
        send(&mut s, self.index, UPDATE_ZONE_LEDS, &p)?;
        drain(&mut s)
    }

    /// Gigabyte GPUs ignore colors after a suspend until the mode is written again.
    fn woke(&mut self) {
        if !self.c.mode_saved() {
            // a dead connection shows up in `keepalive`
            let _ = enter_direct(&mut self.conn.lock().unwrap(), self.index, &self.c);
        }
    }

    /// How a restarted server gets noticed while nothing is written.
    fn keepalive(&mut self) -> io::Result<()> {
        drain(&mut self.conn.lock().unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(out: &mut Vec<u8>, v: &str) {
        out.extend_from_slice(&((v.len() + 1) as u16).to_le_bytes());
        out.extend_from_slice(v.as_bytes());
        out.push(0);
    }

    #[test]
    fn mode_goes_out_again_after_a_suspend_unless_stored() {
        // flags as OpenRGB reports them for an RTX 4060 and a Redragon K582
        for (flags, sent) in [(0x130u32, true), (0x230, false)] {
            let mut mode = Vec::new();
            s(&mut mode, "Direct");
            mode.extend_from_slice(&1u32.to_le_bytes());
            mode.extend_from_slice(&flags.to_le_bytes());
            mode.extend_from_slice(&[0u8; 28 + 2]);
            let c = Controller { kind: 2, name: "x".into(), serial: String::new(), location: String::new(), zones: Vec::new(), custom: Some((0, mode)) };
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let conn = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            let (mut peer, _) = server.accept().unwrap();
            let mut b = Bridged { conn: Arc::new(Mutex::new(conn)), index: 3, c };
            b.woke();
            let expected = b.c.mode_packet().unwrap();
            drop(b);
            let mut got = Vec::new();
            peer.read_to_end(&mut got).unwrap();
            assert_eq!(!got.is_empty(), sent);
            if sent {
                assert_eq!(got[8..12], SET_CUSTOM_MODE.to_le_bytes());
                assert_eq!(got[24..28], UPDATE_MODE.to_le_bytes());
                assert_eq!(got[32..], expected);
            }
        }
    }

    #[test]
    fn tells_devices_apart() {
        assert!(same_device("HID: /dev/hidraw1", "/dev/hidraw1"));
        assert!(!same_device("HID: /dev/hidraw10", "/dev/hidraw1"));
        assert!(same_device("I2C: /dev/i2c-1, address 0x58", "/dev/i2c-1, address 0x58"));
        assert!(!same_device("I2C: /dev/i2c-3, address 0x55", ""));
    }

    #[test]
    fn notices_a_closed_server() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        let (mut peer, _) = server.accept().unwrap();
        assert!(drain(&mut s).is_ok());
        peer.write_all(b"notification").unwrap();
        assert!(drain(&mut s).is_ok());
        drop(peer);
        std::thread::sleep(Duration::from_millis(50));
        assert!(drain(&mut s).is_err());
    }

    #[test]
    fn parses_protocol_0() {
        let mut b = vec![0u8; 4];
        b.extend_from_slice(&1u32.to_le_bytes());
        for v in ["Corsair Vengeance RGB", "desc", "1.0", "", "I2C: /dev/i2c-1, address 0x58"] {
            s(&mut b, v);
        }
        b.extend_from_slice(&3u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        let mut direct = Vec::new();
        for m in ["Static", "Direct", "Breathing"] {
            let start = b.len();
            s(&mut b, m);
            b.extend_from_slice(&[0u8; 36]);
            b.extend_from_slice(&1u16.to_le_bytes());
            b.extend_from_slice(&[1, 2, 3, 0]);
            if m == "Direct" {
                direct = b[start..].to_vec();
            }
        }
        b.extend_from_slice(&1u16.to_le_bytes());
        s(&mut b, "DRAM");
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&10u32.to_le_bytes());
        b.extend_from_slice(&10u32.to_le_bytes());
        b.extend_from_slice(&10u32.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        let c = parse(&b).unwrap();
        assert_eq!(c.name, "Corsair Vengeance RGB");
        assert_eq!(c.zones, vec![("DRAM".to_owned(), 1, 10)]);
        assert!(c.location.contains("i2c-1"));
        let p = c.mode_packet().unwrap();
        assert_eq!(p[..4], (p.len() as u32).to_le_bytes());
        assert_eq!(p[4..8], 1u32.to_le_bytes());
        assert_eq!(p[8..], direct);
    }
}
