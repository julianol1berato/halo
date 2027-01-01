//! EVision / Sonix keyboards (0c45:5004), like the Redragon K582.
//!
//! Reports: `04 <checksum u16> <command> <size> <offset u16> 00 <data>`, little endian.
//! Settings: mode, brightness 0-4, speed (0 is the fastest), direction, rainbow, r, g, b.
//! The keyboard stores what it is sent, so it runs its own effects instead of getting frames.
//! Protocol from OpenRGB, dokutan/rgb_keyboard and necrolingus/reddragon_web_controller.

use std::io;
use std::time::Duration;

use super::{Driver, Shape, ZoneInfo};
use crate::color::Rgb;
use crate::effects::{Effect, Lighting};
use crate::hid::{Device, Node};

const LEN: usize = 64;
const COLUMNS: usize = 21;
const LEDS: usize = 6 * COLUMNS;
const CHUNK: usize = 54;
const BRIGHTEST: u8 = 4;

const BEGIN: u8 = 0x01;
const END: u8 = 0x02;
const READ_SETTINGS: u8 = 0x05;
const WRITE_SETTINGS: u8 = 0x06;
const READ_COLORS: u8 = 0x10;
const WRITE_COLORS: u8 = 0x11;

const MODE_WAVE: u8 = 0x02;
const MODE_SPECTRUM: u8 = 0x04;
const MODE_BREATHING: u8 = 0x05;
const MODE_STATIC: u8 = 0x06;
const MODE_VISOR: u8 = 0x10;
const MODE_PER_KEY: u8 = 0x14;

type Settings = [u8; 8];

fn packet(command: u8, size: usize, offset: usize, data: &[u8]) -> [u8; LEN] {
    let mut p = [0u8; LEN];
    p[0] = 4;
    p[3] = command;
    p[4] = size as u8;
    p[5..7].copy_from_slice(&(offset as u16).to_le_bytes());
    p[8..8 + data.len()].copy_from_slice(data);
    let sum: u16 = p[3..].iter().map(|&b| b as u16).sum();
    p[1..3].copy_from_slice(&sum.to_le_bytes());
    p
}

/// `None` for effects that need a color per key.
fn settings(l: &Lighting, brightness: f64) -> Option<Settings> {
    let solid = |mode, speed, c: Rgb| [mode, BRIGHTEST, speed, 0, 0, c.0, c.1, c.2];
    if brightness <= 0.0 || l.effect == Effect::Off {
        return Some(solid(MODE_STATIC, 0, Rgb::BLACK));
    }
    let speed = ((100 - l.speed.clamp(1, 100)) as f64 / 99.0 * 4.0).round() as u8;
    let level = (brightness * BRIGHTEST as f64).round().clamp(1.0, BRIGHTEST as f64) as u8;
    let color = l.palette().first().copied().unwrap_or_default().scale(brightness);
    Some(match l.effect {
        Effect::Static => solid(MODE_STATIC, 0, color),
        Effect::Breathing => solid(MODE_BREATHING, speed, color),
        Effect::Wave => solid(MODE_WAVE, speed, color),
        Effect::Chase => solid(MODE_VISOR, speed, color),
        Effect::Rainbow => [MODE_WAVE, level, speed, 0, 1, 0, 0, 0],
        Effect::Spectrum => [MODE_SPECTRUM, level, speed, 0, 0, 0, 0, 0],
        Effect::Gradient | Effect::Off => return None,
    })
}

pub struct Keyboard {
    dev: Device,
    name: String,
    key: String,
    path: String,
}

impl Keyboard {
    pub fn open(node: &Node, name: &str) -> io::Result<Keyboard> {
        let mut k = Keyboard { dev: Device::open(node)?, name: name.to_owned(), key: node.key(), path: node.dev.display().to_string() };
        // not a timeout: that would get the keyboard reset over USB while someone types
        k.read_settings().map_err(|e| if super::is_stuck(&e) { io::Error::other(e.to_string()) } else { e })?;
        Ok(k)
    }

    fn command(&mut self, command: u8, size: usize, offset: usize, data: &[u8]) -> io::Result<Vec<u8>> {
        // key presses arrive on this interface too
        self.dev.drain();
        self.dev.write(&packet(command, size, offset, data), LEN)?;
        self.dev
            .read_until(Duration::from_millis(500), |r| r.len() == LEN && r[0] == 4 && r[3] == command)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "the keyboard doesn't answer"))
    }

    fn read_settings(&mut self) -> io::Result<Settings> {
        let r = self.command(READ_SETTINGS, 0x38, 0, &[])?;
        Ok(r[8..16].try_into().unwrap())
    }

    fn differing(&mut self, bytes: &[u8]) -> io::Result<Vec<usize>> {
        let mut out = Vec::new();
        for (i, chunk) in bytes.chunks(CHUNK).enumerate() {
            if self.command(READ_COLORS, CHUNK, i * CHUNK, &[])?[8..8 + CHUNK] != *chunk {
                out.push(i * CHUNK);
            }
        }
        Ok(out)
    }

    fn write_settings(&mut self, s: Settings) -> io::Result<()> {
        if self.read_settings()? == s {
            return Ok(());
        }
        self.command(BEGIN, 0, 0, &[])?;
        self.command(WRITE_SETTINGS, s.len(), 0, &s)?;
        self.command(END, 0, 0, &[])?;
        Ok(())
    }
}

impl Driver for Keyboard {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn key(&self) -> String {
        self.key.clone()
    }
    fn detail(&self) -> String {
        "runs effects itself, one color each".into()
    }
    fn location(&self) -> String {
        self.path.clone()
    }
    fn zones(&self) -> Vec<ZoneInfo> {
        vec![ZoneInfo { name: "Keyboard".into(), shape: Shape::Strip, leds: LEDS, configurable: false, max_leds: LEDS }]
    }
    /// Dragging a slider shouldn't write the memory for every step.
    fn min_interval(&self) -> Duration {
        Duration::from_millis(250)
    }
    fn refresh_interval(&self) -> Option<Duration> {
        None
    }
    fn keepalive(&mut self) -> io::Result<()> {
        while self.dev.read(Duration::ZERO)?.is_some() {}
        Ok(())
    }

    fn own_effects(&self) -> bool {
        true
    }
    fn set_effect(&mut self, zone: usize, lighting: &Lighting, brightness: f64) -> io::Result<()> {
        if let Some(s) = settings(lighting, brightness) {
            return self.write_settings(s);
        }
        let positions: Vec<f64> = (0..LEDS).map(|i| (i % COLUMNS) as f64 / (COLUMNS - 1) as f64).collect();
        let mut colors = Vec::new();
        lighting.render(0.0, &positions, &mut colors);
        colors.iter_mut().for_each(|c| *c = c.scale(brightness));
        self.set_zone(zone, &colors)
    }

    fn set_zone(&mut self, _zone: usize, colors: &[Rgb]) -> io::Result<()> {
        let mut bytes: Vec<u8> = colors.iter().take(LEDS).flat_map(|c| [c.0, c.1, c.2]).collect();
        bytes.resize(LEDS * 3, 0);
        self.write_settings([MODE_PER_KEY, BRIGHTEST, 0, 0, 0, 0, 0, 0])?;
        // parts of the table can get lost
        for _ in 0..3 {
            let changed = self.differing(&bytes)?;
            if changed.is_empty() {
                return Ok(());
            }
            self.command(BEGIN, 0, 0, &[])?;
            for offset in changed {
                self.command(WRITE_COLORS, CHUNK, offset, &bytes[offset..offset + CHUNK])?;
            }
            self.command(END, 0, 0, &[])?;
        }
        if self.differing(&bytes)?.is_empty() { Ok(()) } else { Err(io::Error::other("the keyboard didn't keep its colors")) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lighting(effect: Effect, speed: u8) -> Lighting {
        Lighting { effect, colors: vec![Rgb(200, 100, 0), Rgb(0, 0, 255)], speed }
    }

    #[test]
    fn packets_as_a_mitra_takes_them() {
        let p = packet(WRITE_SETTINGS, 8, 0, &[6, 4, 0, 0, 0, 255, 0, 0]);
        assert_eq!(p[..16], [4, 0x17, 0x01, 6, 8, 0, 0, 0, 6, 4, 0, 0, 0, 255, 0, 0]);
        let p = packet(READ_COLORS, CHUNK, 0x10e, &[]);
        assert_eq!(p[..8], [4, 0x55, 0, 0x10, 0x36, 0x0e, 0x01, 0]);
    }

    #[test]
    fn effects_become_settings() {
        assert_eq!(settings(&lighting(Effect::Static, 50), 0.5), Some([6, 4, 0, 0, 0, 100, 50, 0]));
        assert_eq!(settings(&lighting(Effect::Breathing, 100), 1.0), Some([5, 4, 0, 0, 0, 200, 100, 0]));
        assert_eq!(settings(&lighting(Effect::Rainbow, 1), 0.1), Some([2, 1, 4, 0, 1, 0, 0, 0]));
        assert_eq!(settings(&lighting(Effect::Gradient, 50), 1.0), None);
        let off = Some([6, 4, 0, 0, 0, 0, 0, 0]);
        assert_eq!(settings(&lighting(Effect::Off, 50), 1.0), off);
        assert_eq!(settings(&lighting(Effect::Gradient, 50), 0.0), off);
    }

    /// `cargo test evision -- --ignored --nocapture`
    #[test]
    #[ignore = "needs the keyboard"]
    fn on_the_real_keyboard() {
        let node = crate::hid::list().into_iter().find(|n| super::super::supported(n).is_some_and(|s| s.vid == 0x0c45)).expect("no keyboard");
        let mut k = Keyboard::open(&node, "keyboard").unwrap();
        let table = |k: &mut Keyboard| -> Vec<Rgb> {
            let bytes: Vec<u8> = (0..LEDS * 3).step_by(CHUNK).flat_map(|o| k.command(READ_COLORS, CHUNK, o, &[]).unwrap()[8..8 + CHUNK].to_vec()).collect();
            bytes.chunks(3).map(|c| Rgb(c[0], c[1], c[2])).collect()
        };
        let (had, colors) = (k.read_settings().unwrap(), table(&mut k));
        let mut wrong = Vec::new();
        for m in crate::effects::ALL {
            let l = lighting(m.effect, 60);
            let t = std::time::Instant::now();
            k.set_effect(0, &l, 1.0).unwrap();
            let first = t.elapsed();
            let t = std::time::Instant::now();
            k.set_effect(0, &l, 1.0).unwrap();
            let now = k.read_settings().unwrap();
            println!("{:10} {now:02x?} set in {first:?}, unchanged in {:?}", m.id, t.elapsed());
            if settings(&l, 1.0).is_some_and(|s| s != now) {
                wrong.push(m.id);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        let green = vec![Rgb(0xa6, 0xe3, 0xa1); LEDS];
        for round in 0..6 {
            for c in [vec![Rgb::BLACK; LEDS], green.clone()] {
                k.set_zone(0, &c).unwrap();
                if table(&mut k) != c {
                    wrong.push("per key");
                }
            }
            k.set_effect(0, &lighting(Effect::Off, 50), 1.0).unwrap();
            let l = lighting(Effect::Static, 50);
            k.set_effect(0, &l, 1.0).unwrap();
            if Some(k.read_settings().unwrap()) != settings(&l, 1.0) {
                wrong.push("static after off");
            }
            println!("off and back, round {round}: {} wrong so far", wrong.len());
        }
        k.set_zone(0, &colors).unwrap();
        k.write_settings(had).unwrap();
        assert_eq!((k.read_settings().unwrap(), table(&mut k)), (had, colors));
        assert!(wrong.is_empty(), "the keyboard didn't keep {wrong:?}");
    }
}
