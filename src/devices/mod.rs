//! Device drivers. Each one turns "these colors on this zone" into the device's USB reports.
//!
//! The protocols are the ones OpenRGB and liquidctl figured out; see the notes in each file.

pub mod aura;
pub mod corsair;
pub mod demo;
pub mod evision;
pub mod kraken2;
pub mod nzxt;
pub mod openrgb;
pub mod ram;

use std::io;

use crate::color::Rgb;
use crate::effects::Lighting;
use crate::hid::{self, Node};

/// How a zone is drawn in the preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// LEDs in a circle: pump ring, fan.
    Ring,
    /// LEDs in a row: strips, headers.
    Strip,
    /// A few fixed LEDs: mainboard, logo.
    Spots,
}

#[derive(Clone, Debug)]
pub struct ZoneInfo {
    pub name: String,
    pub shape: Shape,
    /// The LED count the device reports, or a guess for headers that can't tell.
    pub leds: usize,
    /// The user says what's plugged in (Corsair channels, ARGB headers).
    pub configurable: bool,
    pub max_leds: usize,
}

pub trait Driver: Send {
    fn name(&self) -> String;
    fn key(&self) -> String;
    fn detail(&self) -> String;
    fn zones(&self) -> Vec<ZoneInfo>;
    /// Sends colors for one zone; may wait for `commit`.
    fn set_zone(&mut self, zone: usize, colors: &[Rgb]) -> io::Result<()>;
    /// The device runs effects itself: it gets `set_effect` instead of frames.
    fn own_effects(&self) -> bool {
        false
    }
    fn set_effect(&mut self, _zone: usize, _lighting: &Lighting, _brightness: f64) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// Makes the colors sent since the last commit show.
    fn commit(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// Called about once a second, whether anything changed or not.
    fn keepalive(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// The /dev/hidraw node, so the OpenRGB bridge can skip what halo already drives.
    fn location(&self) -> String {
        String::new()
    }
    /// The shortest time between two frames the device copes with.
    fn min_interval(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
    fn woke(&mut self) {}
    /// How often to repeat unchanged colors, for devices that may fall back to their own effect.
    fn refresh_interval(&self) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_secs(5))
    }
    /// Fans and pumps halo can read and set.
    fn fans(&self) -> Vec<FanInfo> {
        Vec::new()
    }
    /// Current speeds (same order as `fans`) and temperatures.
    fn cooling(&mut self) -> io::Result<Cooling> {
        Ok(Cooling::default())
    }
    fn set_fan(&mut self, _fan: usize, _duty: u8) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[derive(Clone, Debug)]
pub struct FanInfo {
    pub label: String,
    pub pump: bool,
    pub min_duty: u8,
}

#[derive(Clone, Debug, Default)]
pub struct Cooling {
    /// rpm and duty per fan.
    pub fans: Vec<(u32, Option<u8>)>,
    /// (label, °C)
    pub temps: Vec<(String, f64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    CorsairLightingNode { channels: u8 },
    NzxtHue2 { channels: u8 },
    NzxtKraken2,
    AsusAura,
    EvisionKeyboard,
}

pub struct Supported {
    pub vid: u16,
    pub pid: u16,
    pub name: &'static str,
    pub family: Family,
    /// Only this hidraw interface (usage page), when the device has several.
    pub usage_page: Option<u16>,
}

const fn s(vid: u16, pid: u16, name: &'static str, family: Family) -> Supported {
    Supported { vid, pid, name, family, usage_page: None }
}

const CORSAIR: u16 = 0x1b1c;
const NZXT: u16 = 0x1e71;
const ASUS: u16 = 0x0b05;
const SONIX: u16 = 0x0c45;
use Family::*;

#[rustfmt::skip]
pub const SUPPORTED: &[Supported] = &[
    s(CORSAIR, 0x0c10, "Corsair Commander PRO",        CorsairLightingNode { channels: 2 }),
    s(CORSAIR, 0x0c0b, "Corsair Lighting Node PRO",    CorsairLightingNode { channels: 2 }),
    s(CORSAIR, 0x0c1a, "Corsair Lighting Node CORE",   CorsairLightingNode { channels: 1 }),
    s(CORSAIR, 0x0c1e, "Corsair LS100 Lighting Kit",   CorsairLightingNode { channels: 1 }),
    s(CORSAIR, 0x1d00, "Corsair Obsidian 1000D",       CorsairLightingNode { channels: 2 }),
    s(NZXT,    0x170e, "NZXT Kraken X (X42/X52/X62/X72)", NzxtKraken2),
    s(NZXT,    0x2007, "NZXT Kraken X3",               NzxtHue2 { channels: 3 }),
    s(NZXT,    0x2014, "NZXT Kraken X3 RGB",           NzxtHue2 { channels: 3 }),
    s(NZXT,    0x2001, "NZXT Hue 2",                   NzxtHue2 { channels: 4 }),
    s(NZXT,    0x2002, "NZXT Hue 2 Ambient",           NzxtHue2 { channels: 2 }),
    s(NZXT,    0x2005, "NZXT Hue 2 Motherboard",       NzxtHue2 { channels: 2 }),
    s(NZXT,    0x200b, "NZXT Hue 2 Motherboard",       NzxtHue2 { channels: 2 }),
    s(NZXT,    0x2006, "NZXT Smart Device V2",         NzxtHue2 { channels: 2 }),
    s(NZXT,    0x200d, "NZXT Smart Device V2",         NzxtHue2 { channels: 2 }),
    s(NZXT,    0x200f, "NZXT Smart Device V2",         NzxtHue2 { channels: 2 }),
    s(NZXT,    0x2009, "NZXT RGB & Fan Controller",    NzxtHue2 { channels: 2 }),
    s(NZXT,    0x2010, "NZXT RGB & Fan Controller",    NzxtHue2 { channels: 2 }),
    s(NZXT,    0x200e, "NZXT RGB & Fan Controller",    NzxtHue2 { channels: 2 }),
    s(NZXT,    0x2011, "NZXT RGB & Fan Controller",    NzxtHue2 { channels: 6 }),
    s(NZXT,    0x2019, "NZXT RGB & Fan Controller",    NzxtHue2 { channels: 6 }),
    s(NZXT,    0x2020, "NZXT RGB & Fan Controller",    NzxtHue2 { channels: 6 }),
    s(NZXT,    0x201f, "NZXT RGB & Fan Controller",    NzxtHue2 { channels: 6 }),
    s(NZXT,    0x2022, "NZXT RGB & Fan Controller",    NzxtHue2 { channels: 6 }),
    s(NZXT,    0x2012, "NZXT RGB Controller",          NzxtHue2 { channels: 3 }),
    s(NZXT,    0x2021, "NZXT RGB Controller",          NzxtHue2 { channels: 3 }),
    s(ASUS,    0x18f3, "ASUS Aura mainboard",          AsusAura),
    s(ASUS,    0x1939, "ASUS Aura mainboard",          AsusAura),
    Supported { vid: ASUS, pid: 0x19af, name: "ASUS Aura mainboard", family: AsusAura, usage_page: Some(0xff72) },
    s(ASUS,    0x1aa6, "ASUS Aura mainboard",          AsusAura),
    s(ASUS,    0x1bed, "ASUS Aura mainboard",          AsusAura),
    s(ASUS,    0x1867, "ASUS Aura ARGB controller",    AsusAura),
    s(ASUS,    0x1872, "ASUS Aura ARGB controller",    AsusAura),
    s(ASUS,    0x18a3, "ASUS Aura ARGB controller",    AsusAura),
    s(ASUS,    0x18a5, "ASUS Aura ARGB controller",    AsusAura),
    Supported { vid: SONIX, pid: 0x5004, name: "Redragon / EVision keyboard", family: EvisionKeyboard, usage_page: Some(0xff1c) },
];

pub fn supported(node: &Node) -> Option<&'static Supported> {
    SUPPORTED
        .iter()
        .find(|s| s.vid == node.vid && s.pid == node.pid && s.usage_page.is_none_or(|p| node.usage_pages.contains(&p)))
}

/// A supported device that is plugged in but couldn't be opened.
#[derive(Clone, Debug)]
pub struct Blocked {
    pub name: String,
    pub key: String,
    pub dev: std::path::PathBuf,
    pub error: String,
    pub permission: bool,
    /// It's there but doesn't answer: its firmware hung. A USB reset usually wakes it.
    pub stuck: bool,
}

/// Every supported device plugged in, one per physical device; `skip` holds keys already open.
pub fn detect(skip: &[String]) -> (Vec<Box<dyn Driver>>, Vec<Blocked>) {
    let mut drivers: Vec<Box<dyn Driver>> = Vec::new();
    let mut blocked = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for node in hid::list() {
        let Some(sup) = supported(&node) else { continue };
        let key = node.key();
        if seen.contains(&key) || skip.contains(&key) {
            continue;
        }
        seen.push(key.clone());
        let result: io::Result<Box<dyn Driver>> = match sup.family {
            CorsairLightingNode { channels } => corsair::LightingNode::open(&node, sup.name, channels).map(|d| Box::new(d) as _),
            NzxtHue2 { channels } => nzxt::Hue2::open(&node, sup.name, channels).map(|d| Box::new(d) as _),
            NzxtKraken2 => kraken2::Kraken2::open(&node, sup.name).map(|d| Box::new(d) as _),
            EvisionKeyboard => evision::Keyboard::open(&node, sup.name).map(|d| Box::new(d) as _),
            AsusAura => aura::Aura::open(&node, sup.name).map(|d| Box::new(d) as _),
        };
        match result {
            Ok(d) => drivers.push(d),
            Err(e) => blocked.push(Blocked {
                name: sup.name.to_owned(),
                key,
                dev: node.dev.clone(),
                permission: e.kind() == io::ErrorKind::PermissionDenied,
                stuck: is_stuck(&e),
                error: e.to_string(),
            }),
        }
    }
    // RGB RAM on the SMBus
    if !skip.iter().any(|k| k.starts_with("smbus:")) {
        drivers.extend(ram::detect(false));
    }
    (drivers, blocked)
}

/// The device took a command but never answered, or the write itself timed out.
pub fn is_stuck(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) || e.raw_os_error() == Some(libc::ETIMEDOUT) || e.raw_os_error() == Some(libc::EPIPE)
}

/// Rules that give the logged-in user access to every supported device.
pub fn udev_rules() -> String {
    let mut s = String::from(
        "# halo: lets the person at the computer control these RGB devices without root.\n\
         # Written by `halo setup`. Remove this file to take the access away again.\n",
    );
    let mut done: Vec<(u16, u16)> = Vec::new();
    for d in SUPPORTED {
        if done.contains(&(d.vid, d.pid)) {
            continue;
        }
        done.push((d.vid, d.pid));
        // udev has no trailing comments: the name goes on its own line
        // the hidraw node to talk to it, the USB node to reset it when its firmware hangs
        s += &format!(
            "# {}\nKERNEL==\"hidraw*\", ATTRS{{idVendor}}==\"{:04x}\", ATTRS{{idProduct}}==\"{:04x}\", TAG+=\"uaccess\"\n\
             SUBSYSTEM==\"usb\", ENV{{DEVTYPE}}==\"usb_device\", ATTR{{idVendor}}==\"{:04x}\", ATTR{{idProduct}}==\"{:04x}\", TAG+=\"uaccess\"\n",
            d.name, d.vid, d.pid, d.vid, d.pid
        );
    }
    // RAM lighting sits on the mainboard's SMBus; only SMBus adapters, not graphics card buses
    s += "# RGB RAM on the mainboard SMBus\n\
          SUBSYSTEM==\"i2c-dev\", ATTR{name}==\"SMBus*\", TAG+=\"uaccess\"\n";
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn udev_lines_have_no_trailing_comments() {
        for line in super::udev_rules().lines().filter(|l| !l.starts_with('#')) {
            assert!(!line.contains('#'), "{line}");
            assert!(line.ends_with("TAG+=\"uaccess\""), "{line}");
        }
    }
}
