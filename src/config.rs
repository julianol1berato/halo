//! ~/.config/halo/config.toml: the lighting for all devices, what's plugged into each channel,
//! and zones that do their own thing.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::effects::Lighting;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// A zunder palette name, or "zunder" to follow zunder.
    pub theme: String,
    pub accent: String,
    /// 0 to 100, over everything.
    pub brightness: u8,
    /// What every zone shows unless it has its own.
    pub lighting: Lighting,
    /// By zone id ("<device key>/<zone number>").
    pub zones: BTreeMap<String, ZoneCfg>,
    /// Use devices from a running OpenRGB SDK server too.
    pub openrgb: bool,
    pub sleep_with_screen: bool,
    /// Speed settings by fan id.
    pub fans: BTreeMap<String, crate::fans::FanCfg>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            theme: "zunder".into(),
            accent: String::new(),
            brightness: 100,
            lighting: Lighting::default(),
            zones: BTreeMap::new(),
            openrgb: true,
            sleep_with_screen: false,
            fans: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoneCfg {
    /// What's plugged in, in chain order. Only for channels that can't tell on their own.
    pub parts: Vec<Part>,
    /// Its own lighting instead of the shared one.
    pub own: Option<Lighting>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PartKind {
    Fan,
    Strip,
}

#[derive(Clone, Debug, PartialEq, Hash, Serialize, Deserialize)]
pub struct Part {
    pub kind: PartKind,
    pub leds: u16,
    #[serde(default)]
    pub label: String,
}

/// Things people plug into Corsair channels and ARGB headers.
pub struct Preset {
    pub label: &'static str,
    pub kind: PartKind,
    pub leds: u16,
}

const fn p(label: &'static str, kind: PartKind, leds: u16) -> Preset {
    Preset { label, kind, leds }
}

#[rustfmt::skip]
pub const PRESETS: &[Preset] = &[
    p("Corsair LL120 / LL140 RGB fan", PartKind::Fan, 16),
    p("Corsair QL120 / QL140 RGB fan", PartKind::Fan, 34),
    p("Corsair SP120 RGB PRO fan", PartKind::Fan, 8),
    p("Corsair HD120 RGB fan", PartKind::Fan, 12),
    p("Corsair ML120 / ML140 PRO RGB fan", PartKind::Fan, 4),
    p("Corsair SP120 RGB ELITE fan", PartKind::Fan, 8),
    p("Corsair RGB LED strip", PartKind::Strip, 10),
    p("Corsair LS100 strip (450 mm)", PartKind::Strip, 27),
    p("ARGB fan, 8 LEDs", PartKind::Fan, 8),
    p("ARGB fan, 12 LEDs", PartKind::Fan, 12),
    p("ARGB fan, 16 LEDs", PartKind::Fan, 16),
    p("ARGB fan, 18 LEDs", PartKind::Fan, 18),
    p("ARGB fan, 24 LEDs", PartKind::Fan, 24),
    p("ARGB strip, 20 LEDs", PartKind::Strip, 20),
    p("ARGB strip, 30 LEDs", PartKind::Strip, 30),
    p("ARGB strip, 60 LEDs", PartKind::Strip, 60),
];

/// LEDs lit on a channel nobody has set up yet: enough for most setups, harmless if fewer.
pub const UNSET_LEDS: usize = 40;

impl Config {
    pub fn has_own_lighting(&self, zone: &str) -> bool {
        self.zones.get(zone).is_some_and(|z| z.own.is_some())
    }

    pub fn drop_own_lighting(&mut self, zone: &str) {
        if let Some(z) = self.zones.get_mut(zone) {
            z.own = None;
        }
    }
}

pub fn dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".config")).join("halo")
}

pub fn path() -> PathBuf {
    dir().join("config.toml")
}

pub fn load() -> Config {
    std::fs::read_to_string(path()).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
}

pub fn save(cfg: &Config) -> Result<(), String> {
    std::fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
    let text = toml::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    let tmp = path().with_extension("toml.tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Rgb;
    use crate::effects::Effect;

    #[test]
    fn round_trip() {
        let mut c = Config::default();
        c.zones.insert(
            "1b1c:0c10:abc/0".into(),
            ZoneCfg {
                parts: vec![Part { kind: PartKind::Fan, leds: 16, label: "LL120".into() }],
                own: Some(Lighting { effect: Effect::Static, colors: vec![Rgb(255, 0, 0)], speed: 10 }),
            },
        );
        let text = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn dropping_own_lighting_keeps_parts() {
        let mut c = Config::default();
        let part = Part { kind: PartKind::Fan, leds: 8, label: String::new() };
        for id in ["a/0", "b/0"] {
            c.zones.insert(id.into(), ZoneCfg { parts: vec![part.clone()], own: Some(Lighting::default()) });
        }
        c.drop_own_lighting("a/0");
        assert!(!c.has_own_lighting("a/0"));
        assert!(c.has_own_lighting("b/0"));
        assert_eq!(c.zones["a/0"].parts, vec![part]);
    }

    #[test]
    fn partial_file() {
        let c: Config = toml::from_str("brightness = 40\n[lighting]\neffect = \"static\"\ncolors = [\"#ff0000\"]\n").unwrap();
        assert_eq!(c.brightness, 40);
        assert_eq!(c.lighting.effect, Effect::Static);
        assert_eq!(c.lighting.speed, 35);
        assert_eq!(c.theme, "zunder");
    }
}
