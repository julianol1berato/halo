//! halo: RGB lighting for the whole PC. Fans, AIO coolers, strips and mainboard LEDs from
//! Corsair, NZXT and ASUS in one window, with effects that run in sync across all of them.

mod color;
mod config;
mod devices;
mod effects;
mod engine;
mod fans;
mod hid;
mod i2c;
mod render;
mod screens;
mod setup;
mod theme;
mod ui;
mod wake;

use gtk4::prelude::*;
use gtk4::{gio, glib};

use color::Rgb;
use effects::Effect;

pub const APP_ID: &str = "ch.elyesghazel.halo";

const HELP: &str = "Usage:
  halo                      open the window (starts halo if it isn't running)
  halo --background         start without a window (what login autostart runs)
  halo setup                device access, launcher entry and autostart, in one go
  halo list                 the devices halo found
  halo set <effect> [colors…] [--speed 1-100]
                            effects: static gradient breathing rainbow spectrum wave chase off
                            e.g. `halo set static ff0000`, `halo set wave b4befe f5c2e7 --speed 60`
  halo off                  all LEDs dark
  halo brightness <0-100>
  halo quit                 stop the running halo
  halo udev-rules           print the udev rule `setup` installs

HALO_DEMO=1 halo runs with pretend devices.";

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let demo = std::env::var_os("HALO_DEMO").is_some();
    let code = |c: i32| glib::ExitCode::from(c as u8);
    match args.first().map(String::as_str) {
        None => ui::run(false, demo),
        Some("--background") => ui::run(true, demo),
        Some("setup") => code(setup::run_cli()),
        Some("list") => code(list()),
        Some("set") => code(set(&args[1..])),
        Some("off") => code(set(&["off".to_owned()])),
        Some("brightness") => code(brightness(args.get(1))),
        Some("quit") => code(if remote("quit") { 0 } else { eprintln!("halo isn't running"); 1 }),
        Some("udev-rules") => {
            print!("{}", devices::udev_rules());
            glib::ExitCode::SUCCESS
        }
        Some("--help" | "-h" | "help") => {
            println!("halo {}\n\n{HELP}\n\nConfig: {}", env!("CARGO_PKG_VERSION"), config::path().display());
            glib::ExitCode::SUCCESS
        }
        Some("--version" | "-V") => {
            println!("halo {}", env!("CARGO_PKG_VERSION"));
            glib::ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("halo: unknown command \"{other}\"\n\n{HELP}");
            glib::ExitCode::FAILURE
        }
    }
}

/// Runs an action in the halo that's already running. False if none is.
fn remote(action: &str) -> bool {
    let app = gio::Application::new(Some(APP_ID), gio::ApplicationFlags::IS_LAUNCHER);
    if app.register(gio::Cancellable::NONE).is_err() || !app.is_remote() {
        return false;
    }
    app.activate_action(action, None);
    // let the message go out before exiting
    let ctx = glib::MainContext::default();
    while ctx.iteration(false) {}
    if let Some(conn) = app.dbus_connection() {
        let _ = conn.flush_sync(gio::Cancellable::NONE);
    }
    true
}

fn list() -> i32 {
    // a running halo is talking to the devices: ask it instead of opening them a second time,
    // which can freeze a Commander PRO
    if running() {
        match std::fs::read_to_string(engine::status_path()) {
            Ok(s) => {
                print!("{s}");
                return 0;
            }
            Err(_) => {
                eprintln!("halo is running but hasn't said what it found yet; try again in a moment");
                return 1;
            }
        }
    }
    let (found, blocked) = devices::detect(&[]);
    let views: Vec<(String, String, Vec<devices::ZoneInfo>)> = found.iter().map(|d| (d.name(), d.detail(), d.zones())).collect();
    print!("{}", engine::describe(&views, &blocked));
    if found.is_empty() && blocked.is_empty() {
        println!("No supported devices found.");
    }
    0
}

/// Another halo is running.
fn running() -> bool {
    let app = gio::Application::new(Some(APP_ID), gio::ApplicationFlags::IS_LAUNCHER);
    app.register(gio::Cancellable::NONE).is_ok() && app.is_remote()
}

/// Changes the shared lighting; the running halo picks it up, else it's shown once.
fn apply(f: impl FnOnce(&mut config::Config)) -> i32 {
    let mut cfg = config::load();
    f(&mut cfg);
    if let Err(e) = config::save(&cfg) {
        eprintln!("halo: {e}");
        return 1;
    }
    if remote("reload") {
        return 0;
    }
    match engine::apply_once(&cfg) {
        Ok(n) => {
            println!("set on {n} device{} (start `halo` to keep effects running)", if n == 1 { "" } else { "s" });
            0
        }
        Err(e) => {
            eprintln!("halo: {e}");
            1
        }
    }
}

fn set(args: &[String]) -> i32 {
    let Some(effect) = args.first().and_then(|a| Effect::parse(a)) else {
        eprintln!("halo: which effect? static gradient breathing rainbow spectrum wave chase off");
        return 2;
    };
    let mut colors = Vec::new();
    let mut speed = None;
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        if a == "--speed" {
            speed = it.next().and_then(|s| s.parse::<u8>().ok());
            continue;
        }
        match Rgb::parse(a) {
            Some(c) => colors.push(c),
            None => {
                eprintln!("halo: \"{a}\" isn't a color (use hex, like ff8800)");
                return 2;
            }
        }
    }
    apply(|c| {
        c.lighting.effect = effect;
        if !colors.is_empty() {
            c.lighting.colors = colors;
        }
        if let Some(s) = speed {
            c.lighting.speed = s.clamp(1, 100);
        }
        // `halo set` means everything
        for z in c.zones.values_mut() {
            z.own = None;
        }
    })
}

fn brightness(arg: Option<&String>) -> i32 {
    let Some(v) = arg.and_then(|a| a.trim_end_matches('%').parse::<u8>().ok()) else {
        eprintln!("halo: brightness 0-100");
        return 2;
    };
    apply(|c| c.brightness = v.min(100))
}
