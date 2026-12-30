//! ASUS Aura USB: the controller on ROG / TUF / Prime mainboards (B450 to X870) that drives the
//! board's own LEDs and its addressable (ARGB) headers.
//!
//! 65-byte reports with id 0xEC. `0x82` gives the firmware string, `0xB0` a config table: byte 2
//! is the number of ARGB headers, 0x1B the number of board LEDs. `0x52 0x53 0x00 0x01` once at
//! the start. A zone goes into direct mode with `0x35 <effect channel> 0 0 0xff`; colors then go
//! out as `0x40 <direct channel|flags> <offset> <count> rgb...`, 20 LEDs per report, the last
//! one flagged 0x80 (apply). Board LEDs use direct channel 4, the headers 0, 1, 2...

use std::io;
use std::time::Duration;

use super::{Driver, Shape, ZoneInfo};
use crate::color::Rgb;
use crate::hid::{Device, Node};

const LEN: usize = 65;
const PER_REPORT: usize = 20;
const MAX_LEDS: usize = 240;

struct Zone {
    name: String,
    shape: Shape,
    leds: usize,
    configurable: bool,
    direct: u8,
    effect: u8,
}

pub struct Aura {
    dev: Device,
    name: String,
    key: String,
    firmware: String,
    zones: Vec<Zone>,
    /// Entering direct mode can make the LEDs blink, so only at the start and after a suspend.
    entered: bool,
    path: String,
}

impl Aura {
    pub fn open(node: &Node, name: &str) -> io::Result<Aura> {
        let mut dev = Device::open(node)?;
        dev.drain();

        dev.write(&[0xec, 0x82], LEN)?;
        let firmware = dev
            .read_until(Duration::from_millis(300), |r| r.len() > 2 && r[0] == 0xec && r[1] == 0x02)?
            .map(|r| String::from_utf8_lossy(&r[2..18.min(r.len())]).trim_end_matches('\0').trim().to_owned())
            .unwrap_or_default();

        dev.write(&[0xec, 0xb0], LEN)?;
        let table = dev
            .read_until(Duration::from_millis(300), |r| r.len() >= 64 && r[0] == 0xec && r[1] == 0x30)?
            .map(|r| r[4..64].to_vec())
            .ok_or_else(|| io::Error::other("no config table from the Aura controller"))?;
        let headers = table[0x02] as usize;
        let board_leds = table[0x1b] as usize;

        let from_zero = firmware.starts_with("AULA3-AR32");
        let mut zones = Vec::new();
        let mut effect = 0u8;
        if board_leds > 0 {
            let fx = if from_zero { headers as u8 } else { 0 };
            zones.push(Zone { name: "Mainboard".into(), shape: Shape::Spots, leds: board_leds, configurable: false, direct: 0x04, effect: fx });
            if !from_zero {
                effect += 1;
            }
        }
        for i in 0..headers {
            zones.push(Zone {
                name: format!("ARGB header {}", i + 1),
                shape: Shape::Strip,
                leds: 0,
                configurable: true,
                direct: i as u8,
                effect,
            });
            effect += 1;
        }

        // the "gen 1" switch OpenRGB sends to every board before using it
        dev.write(&[0xec, 0x52, 0x53, 0x00, 0x01], LEN)?;
        let product = std::fs::read_to_string("/sys/class/dmi/id/board_name").map(|s| s.trim().to_owned()).unwrap_or_default();
        let name = if product.is_empty() { name.to_owned() } else { format!("ASUS {product}") };
        Ok(Aura { dev, name, key: node.key(), firmware, zones, entered: false, path: node.dev.display().to_string() })
    }

    fn enter_direct(&mut self) -> io::Result<()> {
        for i in 0..self.zones.len() {
            let fx = self.zones[i].effect;
            self.dev.write(&[0xec, 0x35, fx, 0x00, 0x00, 0xff], LEN)?;
        }
        self.entered = true;
        Ok(())
    }
}

impl Driver for Aura {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn key(&self) -> String {
        self.key.clone()
    }
    fn detail(&self) -> String {
        self.firmware.clone()
    }
    fn location(&self) -> String {
        self.path.clone()
    }

    fn zones(&self) -> Vec<ZoneInfo> {
        self.zones
            .iter()
            .map(|z| ZoneInfo {
                name: z.name.clone(),
                shape: z.shape,
                leds: z.leds,
                configurable: z.configurable,
                max_leds: if z.configurable { MAX_LEDS } else { z.leds },
            })
            .collect()
    }

    fn woke(&mut self) {
        self.entered = false;
    }
    fn refresh_interval(&self) -> Option<Duration> {
        None
    }
    fn keepalive(&mut self) -> io::Result<()> {
        while self.dev.read(Duration::ZERO)?.is_some() {}
        Ok(())
    }

    fn set_zone(&mut self, zone: usize, colors: &[Rgb]) -> io::Result<()> {
        if !self.entered {
            self.enter_direct()?;
        }
        let direct = self.zones[zone].direct;
        let colors = &colors[..colors.len().min(MAX_LEDS)];
        let chunks: Vec<&[Rgb]> = colors.chunks(PER_REPORT).collect();
        for (i, chunk) in chunks.iter().enumerate() {
            let offset = i * PER_REPORT;
            let mut cmd = direct;
            if i + 1 == chunks.len() {
                cmd |= 0x80;
            }
            if offset > 255 {
                cmd |= 0x10;
            }
            let mut r = vec![0xec, 0x40, cmd, (offset % 256) as u8, chunk.len() as u8];
            r.extend(chunk.iter().flat_map(|c| [c.0, c.1, c.2]));
            self.dev.write(&r, LEN)?;
        }
        Ok(())
    }
}
