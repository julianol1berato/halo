//! The lighting thread: owns the devices, renders the effects ~30 times a second and sends
//! whatever changed. The window only reads `State` and edits `Config`.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::color::Rgb;
use crate::config::{self, Config, Part, PartKind, UNSET_LEDS};
use crate::devices::{self, Blocked, Driver, FanInfo, Shape, ZoneInfo};
use crate::effects::Lighting;
use crate::fans::{self, Fan, Temp};
use crate::screens::Screens;
use crate::wake::Wake;

#[derive(Clone, Debug)]
pub struct ZoneView {
    pub id: String,
    pub name: String,
    pub shape: Shape,
    pub leds: usize,
    pub configurable: bool,
    pub max_leds: usize,
    /// What the user said is plugged in (empty: not set up, or the device knows).
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug)]
pub struct DeviceView {
    pub key: String,
    pub name: String,
    pub detail: String,
    pub zones: Vec<ZoneView>,
}

#[derive(Default)]
pub struct State {
    pub devices: Vec<DeviceView>,
    pub blocked: Vec<Blocked>,
    /// Colors being shown, by zone id, brightness applied.
    pub frames: HashMap<String, Vec<Rgb>>,
    /// Goes up whenever `devices` or `blocked` changes.
    pub generation: u64,
    pub scanned: bool,
    pub last_error: Option<String>,
    pub fans: Vec<Fan>,
    pub temps: Vec<Temp>,
    /// An OpenRGB server is connected.
    pub openrgb: bool,
    /// Goes up when the config changed behind the window's back.
    pub reloads: u64,
}

enum Msg {
    Changed,
    Rescan,
    /// USB-reset a device that stopped answering (by key), then look again.
    Reset(String),
    /// Leave the fans at a safe speed before quitting; answers when done.
    Shutdown(Sender<()>),
}

#[derive(Clone)]
pub struct Engine {
    pub cfg: Arc<Mutex<Config>>,
    pub state: Arc<Mutex<State>>,
    tx: Sender<Msg>,
}

pub fn zone_id(device: &str, zone: usize) -> String {
    format!("{device}/{zone}")
}

/// LED count and the position (0..1) of each LED for effects: around each fan, along each strip.
pub fn layout(info: &ZoneInfo, parts: &[Part]) -> Vec<f64> {
    let ring = |n: usize| (0..n).map(move |i| i as f64 / n as f64);
    let line = |n: usize| (0..n).map(move |i| if n > 1 { i as f64 / (n - 1) as f64 } else { 0.0 });
    if info.configurable && !parts.is_empty() {
        let mut out = Vec::new();
        for p in parts {
            let n = p.leds as usize;
            match p.kind {
                PartKind::Fan => out.extend(ring(n)),
                PartKind::Strip => out.extend(line(n)),
            }
        }
        out.truncate(info.max_leds);
        return out;
    }
    let n = if info.configurable { UNSET_LEDS.min(info.max_leds) } else { info.leds };
    match info.shape {
        Shape::Ring => ring(n).collect(),
        _ => line(n).collect(),
    }
}

struct Open {
    driver: Box<dyn Driver>,
    zones: Vec<ZoneInfo>,
    fans: Vec<FanInfo>,
    /// What was last sent per zone, and when.
    sent: Vec<(Vec<Rgb>, Instant)>,
    shown: Vec<Option<(Lighting, f64)>>,
    min_interval: Duration,
    last_frame: Instant,
}

/// What a scan found, from the scanning thread.
type Scan = (Vec<Box<dyn Driver>>, Vec<Blocked>, bool);

/// Looks for devices off the lighting thread: opening one that hangs can take seconds, and the
/// lights must keep going meanwhile. Devices that stopped answering get a USB reset (at most
/// once every few minutes each, unless asked) and one more try.
fn scan(skip: Vec<String>, locations: Vec<String>, openrgb: bool, force_reset: Vec<String>, resets: Arc<Mutex<HashMap<String, Instant>>>) -> Scan {
    let (mut found, mut blocked) = devices::detect(&skip);
    let mut again = false;
    for b in blocked.iter().filter(|b| b.stuck) {
        let mut last = resets.lock().unwrap();
        let due = force_reset.contains(&b.key) || last.get(&b.key).is_none_or(|t| t.elapsed() > Duration::from_secs(300));
        if !due {
            continue;
        }
        last.insert(b.key.clone(), Instant::now());
        drop(last);
        match crate::hid::reset(&b.dev) {
            Ok(()) => {
                eprintln!("halo: {} wasn't answering; reset it", b.name);
                again = true;
            }
            Err(e) => {
                eprintln!("halo: {} wasn't answering; reset failed: {e}", b.name);
                // no access to the USB node yet (old udev rule): try again once there is
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    resets.lock().unwrap().remove(&b.key);
                }
            }
        }
    }
    if again {
        // the device comes back with a new hidraw node after a moment
        std::thread::sleep(Duration::from_secs(3));
        let mut keys = skip.clone();
        keys.extend(found.iter().map(|d| d.key()));
        let (more, still) = devices::detect(&keys);
        found.extend(more);
        blocked = still;
    }
    if openrgb {
        let mut locs = locations;
        locs.extend(found.iter().map(|d| d.location()));
        let mut keys = skip;
        keys.extend(found.iter().map(|d| d.key()));
        found.extend(devices::openrgb::detect(&locs, &keys));
    }
    let bridged = found.iter().any(|d| d.key().starts_with("openrgb:"));
    (found, blocked, bridged)
}

impl Engine {
    pub fn start(demo: bool) -> Engine {
        let cfg = Arc::new(Mutex::new(config::load()));
        let state = Arc::new(Mutex::new(State::default()));
        let (tx, rx) = mpsc::channel();
        let e = Engine { cfg, state, tx };
        let me = e.clone();
        std::thread::Builder::new().name("halo-lights".into()).spawn(move || me.run(rx, demo)).expect("thread");
        e
    }

    /// Changes the config, saves it and shows the result right away.
    pub fn update(&self, f: impl FnOnce(&mut Config)) {
        let snapshot = {
            let mut c = self.cfg.lock().unwrap();
            f(&mut c);
            c.clone()
        };
        if let Err(e) = config::save(&snapshot) {
            eprintln!("halo: saving {}: {e}", config::path().display());
        }
        let _ = self.tx.send(Msg::Changed);
    }

    pub fn reload(&self) {
        *self.cfg.lock().unwrap() = config::load();
        self.state.lock().unwrap().reloads += 1;
        let _ = self.tx.send(Msg::Changed);
    }

    pub fn drop_own_lighting(&self, zones: &[String]) {
        self.update(|c| zones.iter().for_each(|id| c.drop_own_lighting(id)));
        self.state.lock().unwrap().reloads += 1;
    }

    pub fn rescan(&self) {
        let _ = self.tx.send(Msg::Rescan);
    }

    pub fn reset(&self, key: &str) {
        let _ = self.tx.send(Msg::Reset(key.to_owned()));
    }

    /// Before quitting: fans halo was steering go to a safe fixed speed, since the devices
    /// keep the last one they got.
    pub fn shutdown(&self) {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(Msg::Shutdown(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
    }

    fn run(&self, rx: Receiver<Msg>, demo: bool) {
        let t0 = Instant::now();
        let mut open: Vec<Open> = Vec::new();
        let mut last_scan: Option<Instant> = None;
        let mut last_keepalive = Instant::now();
        let mut screens: Option<Screens> = None;
        let mut asleep = false;
        let mut wake = Wake::new();
        let mut rescan = true;
        let mut buf = Vec::new();
        // fan id -> (duty last set, when)
        let mut fan_set: HashMap<String, (u8, Instant)> = HashMap::new();
        let mut scanning: Option<Receiver<Scan>> = None;
        let mut force_reset: Vec<String> = Vec::new();
        let resets: Arc<Mutex<HashMap<String, Instant>>> = Arc::default();

        loop {
            // find devices: at the start, when asked, and every few seconds while some are blocked
            let blocked_any = !self.state.lock().unwrap().blocked.is_empty();
            let due = last_scan.is_none_or(|t| t.elapsed() > Duration::from_secs(if blocked_any || open.is_empty() { 3 } else { 15 }));
            if (rescan || due) && scanning.is_none() {
                rescan = false;
                if demo {
                    if open.is_empty() {
                        let (stx, srx) = mpsc::channel();
                        let _ = stx.send((devices::demo::all(), Vec::new(), false));
                        scanning = Some(srx);
                    }
                    last_scan = Some(Instant::now());
                } else {
                    let skip: Vec<String> = open.iter().map(|o| o.driver.key()).collect();
                    let locs: Vec<String> = open.iter().map(|o| o.driver.location()).collect();
                    let openrgb = self.cfg.lock().unwrap().openrgb;
                    let force = std::mem::take(&mut force_reset);
                    let resets = resets.clone();
                    let (stx, srx) = mpsc::channel();
                    std::thread::Builder::new()
                        .name("halo-scan".into())
                        .spawn(move || {
                            let _ = stx.send(scan(skip, locs, openrgb, force, resets));
                        })
                        .expect("thread");
                    scanning = Some(srx);
                }
            }
            if let Some(srx) = &scanning {
                match srx.try_recv() {
                    Ok((found, blocked, bridged)) => {
                        scanning = None;
                        last_scan = Some(Instant::now());
                        let changed = !found.is_empty() || self.state.lock().unwrap().blocked.len() != blocked.len();
                        // OpenRGB had it while halo couldn't open it yet
                        let own: Vec<String> = found.iter().filter(|d| !d.key().starts_with("openrgb:")).map(|d| d.location()).collect();
                        open.retain(|o| !o.driver.key().starts_with("openrgb:") || !own.iter().any(|l| devices::openrgb::same_device(&o.driver.location(), l)));
                        for driver in found {
                            let zones = driver.zones();
                            let fans = driver.fans();
                            let sent = zones.iter().map(|_| (Vec::new(), Instant::now())).collect();
                            let shown = vec![None; zones.len()];
                            let min_interval = driver.min_interval();
                            open.push(Open { driver, zones, fans, sent, shown, min_interval, last_frame: Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now) });
                        }
                        if !demo {
                            let views: Vec<_> = open.iter().map(|o| (o.driver.name(), o.driver.detail(), o.zones.clone())).collect();
                            let _ = std::fs::write(status_path(), describe(&views, &blocked));
                        }
                        let mut st = self.state.lock().unwrap();
                        st.openrgb = bridged || open.iter().any(|o| o.driver.key().starts_with("openrgb:"));
                        st.blocked = blocked;
                        st.scanned = true;
                        if changed || st.devices.len() != open.len() {
                            st.generation += 1;
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => scanning = None,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }

            let cfg = self.cfg.lock().unwrap().clone();
            let t = t0.elapsed().as_secs_f64();
            let keepalive = last_keepalive.elapsed() > Duration::from_secs(1);
            if !cfg.sleep_with_screen {
                asleep = false;
            } else if keepalive || screens.is_none() {
                asleep = screens.get_or_insert_with(Screens::new).asleep();
            }
            let k = if asleep { 0.0 } else { cfg.brightness.min(100) as f64 / 100.0 };
            if wake.woke() {
                for o in open.iter_mut() {
                    o.driver.woke();
                    o.sent.iter_mut().for_each(|(colors, _)| colors.clear());
                    o.shown.fill(None);
                }
            }
            let settling = wake.settling();
            let mut animated = false;
            let mut frames = HashMap::new();
            let mut views = Vec::new();
            let mut failed: Vec<usize> = Vec::new();

            for (di, o) in open.iter_mut().enumerate() {
                let key = o.driver.key();
                let mut zviews = Vec::new();
                let mut any = false;
                let mut err = None;
                // slow devices skip frames; the next one catches up
                let frame_due = o.last_frame.elapsed() >= o.min_interval;
                let refresh = o.driver.refresh_interval();
                let own_effects = o.driver.own_effects();
                for (zi, info) in o.zones.iter().enumerate() {
                    let id = zone_id(&key, zi);
                    let zc = cfg.zones.get(&id).cloned().unwrap_or_default();
                    let lighting = zc.own.as_ref().unwrap_or(&cfg.lighting);
                    animated |= lighting.effect.animated() && !asleep;
                    let pos = layout(info, &zc.parts);
                    lighting.render(t, &pos, &mut buf);
                    let colors: Vec<Rgb> = buf.iter().map(|c| c.scale(k)).collect();
                    let (last, when) = &o.sent[zi];
                    if own_effects {
                        let want = Some((lighting.clone(), k));
                        if err.is_none() && frame_due && !settling && o.shown[zi] != want {
                            match o.driver.set_effect(zi, lighting, k) {
                                Ok(()) => {
                                    o.shown[zi] = want;
                                    any = true;
                                }
                                Err(e) => err = Some(e),
                            }
                        }
                    }
                    // some devices get a resend now and then even when nothing changed
                    if !own_effects && err.is_none() && frame_due && !settling && (*last != colors || refresh.is_some_and(|r| when.elapsed() > r)) && !colors.is_empty() {
                        match o.driver.set_zone(zi, &colors) {
                            Ok(()) => {
                                o.sent[zi] = (colors.clone(), Instant::now());
                                any = true;
                            }
                            Err(e) => err = Some(e),
                        }
                    }
                    zviews.push(ZoneView {
                        id: id.clone(),
                        name: info.name.clone(),
                        shape: info.shape,
                        leds: colors.len(),
                        configurable: info.configurable,
                        max_leds: info.max_leds,
                        parts: zc.parts.clone(),
                    });
                    frames.insert(id, colors);
                }
                if err.is_none() && any {
                    o.last_frame = Instant::now();
                    err = o.driver.commit().err();
                }
                if err.is_none() && keepalive {
                    err = o.driver.keepalive().err();
                }
                if let Some(e) = err {
                    eprintln!("halo: {}: {e}; looking for it again", o.driver.name());
                    self.state.lock().unwrap().last_error = Some(format!("{}: {e}", o.driver.name()));
                    failed.push(di);
                    continue;
                }
                views.push(DeviceView { key, name: o.driver.name(), detail: o.driver.detail(), zones: zviews });
            }
            if keepalive {
                last_keepalive = Instant::now();
                self.cooling(&mut open, &cfg, &mut fan_set);
            }
            for di in failed.into_iter().rev() {
                open.remove(di);
                rescan = true;
            }
            {
                let mut st = self.state.lock().unwrap();
                let shape_changed = st.devices.len() != views.len()
                    || st.devices.iter().zip(&views).any(|(a, b)| {
                        a.key != b.key || a.zones.len() != b.zones.len() || a.zones.iter().zip(&b.zones).any(|(x, y)| x.leds != y.leds || x.parts != y.parts)
                    });
                if shape_changed {
                    st.generation += 1;
                }
                st.devices = views;
                st.frames = frames;
            }

            let wait = if animated { Duration::from_millis(33) } else { Duration::from_millis(500) };
            match rx.recv_timeout(wait) {
                Ok(Msg::Rescan) => {
                    devices::ram::forget();
                    rescan = true;
                }
                Ok(Msg::Reset(key)) => {
                    force_reset.push(key);
                    rescan = true;
                }
                Ok(Msg::Shutdown(done)) => {
                    for o in open.iter_mut() {
                        let key = o.driver.key();
                        for i in 0..o.fans.len() {
                            if fan_set.contains_key(&format!("{key}/f{i}")) {
                                let safe = if o.fans[i].pump { 80 } else { 70 };
                                let _ = o.driver.set_fan(i, safe);
                            }
                        }
                    }
                    let _ = done.send(());
                    return;
                }
                Ok(Msg::Changed) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

impl Engine {
    /// Reads every fan and temperature, and steers the fans that have a mode set.
    fn cooling(&self, open: &mut [Open], cfg: &Config, fan_set: &mut HashMap<String, (u8, Instant)>) {
        let mut fans = Vec::new();
        let mut temps = Vec::new();
        let mut skip: Vec<&str> = Vec::new();
        for o in open.iter_mut() {
            let key = o.driver.key();
            if key.starts_with("1b1c:") {
                skip.push("corsaircpro");
            }
            if key.starts_with("1e71:") {
                // nzxt-kraken3 names its hwmon after the model
                skip.extend(["kraken3", "kraken2", "nzxtkraken3", "x53", "z53", "kraken2023", "nzxtsmart2"]);
            }
            let name = o.driver.name();
            let c = o.driver.cooling().unwrap_or_default();
            for (i, info) in o.fans.iter().enumerate() {
                let id = format!("{key}/f{i}");
                let (rpm, duty) = c.fans.get(i).copied().unwrap_or((0, None));
                fans.push(Fan {
                    id: id.clone(),
                    device: name.clone(),
                    label: info.label.clone(),
                    rpm,
                    duty: duty.or(fan_set.get(&id).map(|d| d.0)),
                    pump: info.pump,
                    controllable: true,
                    min_duty: info.min_duty,
                });
            }
            for (label, c) in c.temps {
                temps.push(Temp { id: format!("{key}/t:{label}"), device: name.clone(), label, celsius: c });
            }
        }
        let (hw_fans, hw_temps) = fans::hwmon(&skip);
        fans.extend(hw_fans);
        temps.extend(hw_temps);

        for o in open.iter_mut() {
            let key = o.driver.key();
            for i in 0..o.fans.len() {
                let id = format!("{key}/f{i}");
                let Some(fc) = cfg.fans.get(&id) else { continue };
                let Some(fan) = fans.iter().find(|f| f.id == id) else { continue };
                let Some(duty) = fans::target(fc, fan, &temps) else {
                    fan_set.remove(&id);
                    continue;
                };
                // small steps are noise; resend now and then in case the device reset
                let due = fan_set.get(&id).is_none_or(|(d, t)| d.abs_diff(duty) >= 2 || t.elapsed() > Duration::from_secs(30));
                if due {
                    match o.driver.set_fan(i, duty) {
                        Ok(()) => {
                            fan_set.insert(id, (duty, Instant::now()));
                        }
                        Err(e) => eprintln!("halo: {} {}: {e}", o.driver.name(), o.fans[i].label),
                    }
                }
            }
        }
        let mut st = self.state.lock().unwrap();
        st.fans = fans;
        st.temps = temps;
    }
}

/// Where the running halo says what it found, for `halo list`.
pub fn status_path() -> std::path::PathBuf {
    dirs::runtime_dir().unwrap_or_else(std::env::temp_dir).join("halo-devices.txt")
}

/// What `halo list` prints.
pub fn describe(found: &[(String, String, Vec<ZoneInfo>)], blocked: &[Blocked]) -> String {
    let mut s = String::new();
    for (name, detail, zones) in found {
        s += &format!("{name}  ({detail})\n");
        for z in zones {
            let n = if z.configurable { "set up in the window".to_owned() } else { format!("{} LEDs", z.leds) };
            s += &format!("    {}: {n}\n", z.name);
        }
    }
    for b in blocked {
        let why = if b.permission {
            "no access yet, run `halo setup`"
        } else if b.stuck {
            "not answering (halo resets it over USB; if that doesn't help, power the PC fully off for 10 s)"
        } else {
            &b.error
        };
        s += &format!("{}  -- {why}\n", b.name);
    }
    s
}

/// For the command line when no window is running: shows `cfg` once and exits.
pub fn apply_once(cfg: &Config) -> Result<usize, String> {
    let (mut found, blocked) = devices::detect(&[]);
    if found.is_empty() {
        return Err(match blocked.first() {
            Some(b) if b.permission => "no access to the devices yet; run `halo setup` once".into(),
            Some(b) => format!("{}: {}", b.name, b.error),
            None => "no supported devices found".into(),
        });
    }
    let k = cfg.brightness.min(100) as f64 / 100.0;
    let mut buf = Vec::new();
    for d in found.iter_mut() {
        let key = d.key();
        for (zi, info) in d.zones().iter().enumerate() {
            let zc = cfg.zones.get(&zone_id(&key, zi)).cloned().unwrap_or_default();
            let lighting = zc.own.as_ref().unwrap_or(&cfg.lighting);
            if d.own_effects() {
                d.set_effect(zi, lighting, k).map_err(|e| format!("{}: {e}", d.name()))?;
                continue;
            }
            lighting.render(0.0, &layout(info, &zc.parts), &mut buf);
            let colors: Vec<Rgb> = buf.iter().map(|c| c.scale(k)).collect();
            d.set_zone(zi, &colors).map_err(|e| format!("{}: {e}", d.name()))?;
        }
        d.commit().map_err(|e| format!("{}: {e}", d.name()))?;
    }
    Ok(found.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(configurable: bool, leds: usize) -> ZoneInfo {
        ZoneInfo { name: "z".into(), shape: Shape::Strip, leds, configurable, max_leds: 204 }
    }

    #[test]
    fn layout_counts() {
        assert_eq!(layout(&info(false, 8), &[]).len(), 8);
        assert_eq!(layout(&info(true, 0), &[]).len(), UNSET_LEDS);
        let parts = vec![Part { kind: PartKind::Fan, leds: 16, label: String::new() }; 3];
        let pos = layout(&info(true, 0), &parts);
        assert_eq!(pos.len(), 48);
        assert_eq!(pos[16], 0.0);
    }
}
