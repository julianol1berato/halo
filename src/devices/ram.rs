//! RGB RAM with an ENE controller on the SMBus: G.Skill Trident Z RGB / Trident Z5 RGB,
//! T-Force Delta, Geil Super Luce, ASUS-branded sticks and many more.
//!
//! The protocol is OpenRGB's (ENESMBusController). Every stick's controller starts at address
//! 0x77; one at a time they are told their slot and moved to a free address from a fixed list
//! (a move lasts until the PC loses power, which is why sticks set up under Windows can sit at
//! other addresses already). Registers are 16 bit: write the byte-swapped register number as a
//! word to command 0x00, then read a byte from 0x81, write a byte to 0x01 or up to three bytes
//! as a block to 0x03. Direct mode: 1 into 0x8020, apply (1 into 0x80A0), then colors as
//! R, B, G at 0x8000 (first generation) or 0x8100 (second).
//!
//! SMBus is slow (a few ms per stick and frame), so a worker thread does the writing and the
//! lighting thread only hands it the newest frame.

use std::io;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{Driver, Shape, ZoneInfo};
use crate::color::Rgb;
use crate::i2c::{self, Smbus};

/// Where controllers get moved to, in this order.
const ADDRESSES: [u8; 16] = [0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x4F, 0x66, 0x67, 0x39, 0x3A, 0x3B, 0x3C, 0x3D];

const REG_DEVICE_NAME: u16 = 0x1000;
const REG_MICRON_CHECK: u16 = 0x1030;
const REG_CONFIG_TABLE: u16 = 0x1C00;
const REG_COLORS_DIRECT: u16 = 0x8000;
const REG_DIRECT: u16 = 0x8020;
const REG_APPLY: u16 = 0x80A0;
const REG_SLOT_INDEX: u16 = 0x80F8;
const REG_I2C_ADDRESS: u16 = 0x80F9;
const REG_COLORS_DIRECT_V2: u16 = 0x8100;

fn sel(bus: &mut Smbus, addr: u8, reg: u16) -> io::Result<()> {
    bus.write_word_data(addr, 0x00, reg.swap_bytes())
}

fn reg_read(bus: &mut Smbus, addr: u8, reg: u16) -> io::Result<u8> {
    sel(bus, addr, reg)?;
    bus.read_byte_data(addr, 0x81)
}

fn reg_write(bus: &mut Smbus, addr: u8, reg: u16, v: u8) -> io::Result<()> {
    sel(bus, addr, reg)?;
    bus.write_byte_data(addr, 0x01, v)
}

fn reg_write_block(bus: &mut Smbus, addr: u8, reg: u16, data: &[u8]) -> io::Result<()> {
    sel(bus, addr, reg)?;
    if bus.write_block_data(addr, 0x03, data).is_err() {
        for &b in data {
            bus.write_byte_data(addr, 0x01, b)?;
        }
    }
    Ok(())
}

/// An ENE controller answers with 0..15 in registers 0xA0..0xAF (OpenRGB's test).
fn is_ene(bus: &mut Smbus, addr: u8) -> bool {
    if bus.read_byte(addr).is_err() && bus.read_byte_data(addr, 0x00).is_err() {
        return false;
    }
    if !(0xA0u8..0xB0).all(|i| bus.read_byte_data(addr, i).ok() == Some(i - 0xA0)) {
        return false;
    }
    // Micron's sticks look the same but aren't
    let s: Vec<u8> = (0..16).map(|i| reg_read(bus, addr, REG_MICRON_CHECK + i).unwrap_or(0)).collect();
    !s.starts_with(b"Micron\0")
}

/// Moves every controller still at 0x77 to its own address.
fn remap(bus: &mut Smbus) {
    let mut idx = 0;
    for slot in 0..8u8 {
        // nothing left there, or something that isn't an ENE controller: don't write to it
        if !is_ene(bus, 0x77) {
            break;
        }
        // the next address nothing answers on
        while idx < ADDRESSES.len() && bus.read_byte(ADDRESSES[idx]).is_ok() {
            idx += 1;
        }
        let Some(&to) = ADDRESSES.get(idx) else { break };
        let _ = reg_write(bus, 0x77, REG_SLOT_INDEX, slot);
        let _ = reg_write(bus, 0x77, REG_I2C_ADDRESS, to << 1);
        std::thread::sleep(Duration::from_millis(2));
    }
}

struct Stick {
    addr: u8,
    leds: usize,
    direct: u16,
}

fn read_stick(bus: &mut Smbus, addr: u8) -> Option<Stick> {
    let name: Vec<u8> = (0..16).map(|i| reg_read(bus, addr, REG_DEVICE_NAME + i).unwrap_or(0)).collect();
    let name = String::from_utf8_lossy(name.split(|&b| b == 0).next().unwrap_or(&[])).into_owned();
    let direct = match name.as_str() {
        "DIMM_LED-0102" | "DIMM_LED-0103" => REG_COLORS_DIRECT,
        "AUDA0-E6K5-0101" => REG_COLORS_DIRECT_V2,
        // unknown controller: don't write to it
        _ => return None,
    };
    let leds = reg_read(bus, addr, REG_CONFIG_TABLE + 2).ok()? as usize;
    (1..=60).contains(&leds).then_some(Stick { addr, leds, direct })
}

/// "G.Skill F4-3200C16-8GTZR" from the first SPD chip, when the kernel lets us read it.
fn part_number(spd: &Path) -> Option<String> {
    let data = std::fs::read(spd.join("eeprom")).ok()?;
    let ddr5 = data.len() >= 1024;
    let (maker, part) = if ddr5 { (512, 521..551) } else { (320, 329..349) };
    let id = (*data.get(maker)? & 0x7f, *data.get(maker + 1)?);
    let brand = match id {
        (4, 0xCD) => "G.Skill",
        (2, 0x9E) => "Corsair",
        (0, 0x98) | (1, 0x98) => "Kingston",
        (6, 0xEF) | (5, 0xEF) => "TeamGroup",
        (0, 0x2C) => "Micron",
        (6, 0x1B) | (6, 0x9B) => "Crucial",
        (1, 0x40) | (4, 0x40) => "Geil",
        _ => "",
    };
    let part = String::from_utf8_lossy(data.get(part)?).trim().trim_matches(char::from(0)).to_owned();
    let s = format!("{brand} {part}").trim().to_owned();
    (!s.is_empty()).then_some(s)
}

/// Last time we looked and found nothing: SMBus probing isn't free, so not every scan.
static LAST_EMPTY: Mutex<Option<Instant>> = Mutex::new(None);

/// Look again on the next scan, even if the last look found nothing.
pub fn forget() {
    *LAST_EMPTY.lock().unwrap() = None;
}

/// RGB RAM on any mainboard SMBus. `force` looks even if a recent look found nothing.
pub fn detect(force: bool) -> Vec<Box<dyn Driver>> {
    if !force && LAST_EMPTY.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_secs(300)) {
        return Vec::new();
    }
    let mut out: Vec<Box<dyn Driver>> = Vec::new();
    for b in i2c::ram_buses() {
        let Ok(mut bus) = Smbus::open(&b.dev) else { continue };
        remap(&mut bus);
        let mut sticks = Vec::new();
        for a in ADDRESSES {
            if is_ene(&mut bus, a) {
                sticks.extend(read_stick(&mut bus, a));
            }
        }
        if sticks.is_empty() {
            continue;
        }
        let mut ok = Vec::new();
        for s in sticks {
            if reg_write(&mut bus, s.addr, REG_DIRECT, 1).and_then(|_| reg_write(&mut bus, s.addr, REG_APPLY, 1)).is_ok() {
                ok.push(s);
            }
        }
        let part = b.spd.first().and_then(|p| part_number(p));
        out.push(Box::new(Ram::start(bus, &b, ok, part)));
    }
    *LAST_EMPTY.lock().unwrap() = out.is_empty().then(Instant::now);
    out
}

pub struct Ram {
    name: String,
    key: String,
    detail: String,
    location: String,
    leds: Vec<usize>,
    frame: Vec<Vec<Rgb>>,
    tx: Sender<Vec<Vec<Rgb>>>,
    failed: Arc<Mutex<Option<String>>>,
}

impl Ram {
    fn start(bus: Smbus, b: &i2c::Bus, sticks: Vec<Stick>, part: Option<String>) -> Ram {
        let (tx, rx) = mpsc::channel();
        let failed = Arc::new(Mutex::new(None));
        let leds = sticks.iter().map(|s| s.leds).collect::<Vec<_>>();
        let n = sticks.len();
        let addrs: Vec<String> = sticks.iter().map(|s| format!("0x{:02x}", s.addr)).collect();
        {
            let failed = failed.clone();
            std::thread::Builder::new().name("halo-ram".into()).spawn(move || worker(bus, sticks, rx, failed)).expect("thread");
        }
        Ram {
            name: match &part {
                Some(p) if p.starts_with("G.Skill") => "G.Skill RGB RAM".into(),
                _ => "RGB RAM".into(),
            },
            key: format!("smbus:{}:ram", b.name),
            detail: format!("{}{n} stick{} on {} ({})", part.map(|p| format!("{p}, ")).unwrap_or_default(), if n == 1 { "" } else { "s" }, b.name, addrs.join(" ")),
            location: b.dev.display().to_string(),
            frame: leds.iter().map(|&l| vec![Rgb::default(); l]).collect(),
            leds,
            tx,
            failed,
        }
    }
}

fn worker(mut bus: Smbus, sticks: Vec<Stick>, rx: Receiver<Vec<Vec<Rgb>>>, failed: Arc<Mutex<Option<String>>>) {
    let mut last: Vec<Vec<u8>> = vec![Vec::new(); sticks.len()];
    let mut errors = 0;
    while let Ok(mut frame) = rx.recv() {
        // skip to the newest frame
        while let Ok(f) = rx.try_recv() {
            frame = f;
        }
        for (i, s) in sticks.iter().enumerate() {
            let Some(colors) = frame.get(i) else { continue };
            let buf: Vec<u8> = colors.iter().take(s.leds).flat_map(|c| [c.0, c.2, c.1]).collect();
            if buf == last[i] {
                continue;
            }
            let mut res = Ok(());
            for (k, chunk) in buf.chunks(3).enumerate() {
                res = reg_write_block(&mut bus, s.addr, s.direct + (k * 3) as u16, chunk);
                if res.is_err() {
                    break;
                }
            }
            match res {
                Ok(()) => {
                    last[i] = buf;
                    errors = 0;
                }
                Err(e) => {
                    errors += 1;
                    if errors > 20 {
                        *failed.lock().unwrap() = Some(e.to_string());
                        return;
                    }
                }
            }
        }
    }
}

impl Driver for Ram {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn key(&self) -> String {
        self.key.clone()
    }
    fn detail(&self) -> String {
        self.detail.clone()
    }
    fn zones(&self) -> Vec<ZoneInfo> {
        self.leds
            .iter()
            .enumerate()
            .map(|(i, &n)| ZoneInfo { name: format!("Stick {}", i + 1), shape: Shape::Strip, leds: n, configurable: false, max_leds: n })
            .collect()
    }
    fn set_zone(&mut self, zone: usize, colors: &[Rgb]) -> io::Result<()> {
        if let Some(e) = self.failed.lock().unwrap().clone() {
            return Err(io::Error::other(e));
        }
        if let Some(f) = self.frame.get_mut(zone) {
            f.clear();
            f.extend_from_slice(colors);
        }
        Ok(())
    }
    fn commit(&mut self) -> io::Result<()> {
        self.tx.send(self.frame.clone()).map_err(|_| io::Error::other("RAM writer stopped"))
    }
    fn keepalive(&mut self) -> io::Result<()> {
        match self.failed.lock().unwrap().clone() {
            Some(e) => Err(io::Error::other(e)),
            None => Ok(()),
        }
    }
    fn location(&self) -> String {
        self.location.clone()
    }
    fn min_interval(&self) -> Duration {
        Duration::from_millis(40)
    }
}
