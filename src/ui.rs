//! The window: a live picture of every device, the effect for all of them, each device's
//! channels, and setup.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4 as gtk;
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};

use crate::color::Rgb;
use crate::config::{self, Config, Part, PartKind, PRESETS, UNSET_LEDS};
use crate::devices::{self, Shape};
use crate::effects::{self, Effect, Lighting};
use crate::engine::{Engine, ZoneView};
use crate::fans;
use crate::setup;
use crate::theme::{self, BUILTIN};

const CSS: &str = include_str!("style.css");

thread_local! {
    static PALETTE: gtk::CssProvider = gtk::CssProvider::new();
    /// Colors for drawing: ghost (empty LED), bg.
    static INK: RefCell<(Rgb, Rgb)> = RefCell::new((Rgb(0x34, 0x34, 0x3f), Rgb(0x0e, 0x0e, 0x14)));
    /// accent, fg, faint
    static INK2: RefCell<(Rgb, Rgb, Rgb)> = RefCell::new((Rgb(0xb4, 0xbe, 0xfe), Rgb(0xe6, 0xe6, 0xee), Rgb(0x5a, 0x5a, 0x6a)));
    /// Everything that animates; checked every frame while the window is up.
    static LIVE: RefCell<Vec<Live>> = const { RefCell::new(Vec::new()) };
    static T0: Instant = Instant::now();
    static GLOWS: RefCell<HashMap<u64, gtk::cairo::ImageSurface>> = RefCell::default();
}

fn now() -> f64 {
    T0.with(|t| t.elapsed().as_secs_f64())
}

struct Live {
    area: glib::WeakRef<gtk::DrawingArea>,
    shows: Box<dyn Fn() -> u64>,
    drawn: Option<u64>,
    decor: bool,
}

fn live(area: &gtk::DrawingArea, shows: impl Fn() -> u64 + 'static) {
    LIVE.with(|l| l.borrow_mut().push(Live { area: area.downgrade(), shows: Box::new(shows), drawn: None, decor: false }));
}

/// For drawings that are only for looks: they pause while the window is unfocused.
fn live_decor(area: &gtk::DrawingArea, shows: impl Fn() -> u64 + 'static) {
    LIVE.with(|l| l.borrow_mut().push(Live { area: area.downgrade(), shows: Box::new(shows), drawn: None, decor: true }));
}

fn focused(a: &gtk::DrawingArea) -> bool {
    a.root().and_downcast::<gtk::Window>().is_some_and(|w| w.is_active())
}

fn hash(x: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    x.hash(&mut h);
    h.finish()
}

fn repaint(cfg: &Config) {
    let p = theme::resolved(cfg);
    PALETTE.with(|prov| prov.load_from_string(&theme::define_colors(&p)));
    let get = |i: usize| Rgb::parse(&p[i]).unwrap_or_default();
    INK.with(|ink| *ink.borrow_mut() = (get(4), get(0)));
    INK2.with(|ink| *ink.borrow_mut() = (get(5), get(1), get(3)));
    LIVE.with(|l| l.borrow_mut().iter_mut().for_each(|d| d.drawn = None));
}

pub fn run(background: bool, demo: bool) -> glib::ExitCode {
    crate::render::watch();
    let app = gtk::Application::builder().application_id(crate::APP_ID).build();
    let engine: Rc<RefCell<Option<Engine>>> = Rc::default();
    let skip_activate = Rc::new(Cell::new(background));

    app.connect_startup({
        let engine = engine.clone();
        move |app| {
            let e = Engine::start(demo);
            *engine.borrow_mut() = Some(e.clone());
            // keeps running with the window closed: the effects live here
            std::mem::forget(app.hold());

            let quit = gio::SimpleAction::new("quit", None);
            quit.connect_activate({
                let app = app.clone();
                let e = e.clone();
                move |_, _| {
                    e.shutdown();
                    app.quit()
                }
            });
            let reload = gio::SimpleAction::new("reload", None);
            reload.connect_activate({
                let e = e.clone();
                move |_, _| e.reload()
            });
            app.add_action(&quit);
            app.add_action(&reload);

            let display = gdk::Display::default().expect("no display");
            PALETTE.with(|p| gtk::style_context_add_provider_for_display(&display, p, gtk::STYLE_PROVIDER_PRIORITY_USER + 2));
            let css = gtk::CssProvider::new();
            css.load_from_string(CSS);
            gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_USER + 1);
            repaint(&e.cfg.lock().unwrap());

            // one clock for every animation
            glib::timeout_add_local(Duration::from_millis(50), || {
                LIVE.with(|l| {
                    l.borrow_mut().retain_mut(|d| match d.area.upgrade() {
                        Some(a) => {
                            let paused = d.decor && d.drawn.is_some() && !focused(&a);
                            if a.is_mapped() && !paused {
                                let shows = Some((d.shows)());
                                if d.drawn != shows {
                                    d.drawn = shows;
                                    a.queue_draw();
                                }
                            }
                            true
                        }
                        None => false,
                    })
                });
                glib::ControlFlow::Continue
            });

            if !setup::autostart() && !config::path().exists() {
                // first start: launcher entry and autostart, so it just works from now on
                let _ = setup::install_launcher();
                let _ = setup::set_autostart(true);
            }
        }
    });

    app.connect_activate({
        let engine = engine.clone();
        move |app| {
            if skip_activate.replace(false) {
                return;
            }
            if let Some(w) = app.windows().into_iter().next() {
                w.present();
                return;
            }
            let e = engine.borrow().clone().expect("engine");
            build(app, e);
        }
    });

    if app.register(gio::Cancellable::NONE).is_ok() && app.is_remote() && background {
        // already running; nothing to do
        return glib::ExitCode::SUCCESS;
    }
    app.run_with_args::<&str>(&[])
}

// ───────────────────────────── window ─────────────────────────────

struct Win {
    engine: Engine,
    stack: gtk::Stack,
    list: gtk::ListBox,
    /// Page names in sidebar order.
    pages: RefCell<Vec<String>>,
    /// Device keys and zone counts the pages were built for.
    signature: RefCell<String>,
    /// The open zone tab by device key, so a rebuild doesn't jump back to the first.
    tabs: RefCell<HashMap<String, String>>,
}

fn build(app: &gtk::Application, engine: Engine) {
    crate::render::window_opened();
    // HALO_WINDOW=WxH: a fixed size, for screenshots
    let (w, h) = std::env::var("HALO_WINDOW")
        .ok()
        .and_then(|s| s.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))))
        .unwrap_or((1200, 860));
    let window = gtk::ApplicationWindow::builder().application(app).title("Halo").default_width(w).default_height(h).build();
    window.add_css_class("halo");
    window.set_hide_on_close(true);

    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::None);
    stack.set_hexpand(true);
    stack.set_vexpand(true);

    let list = gtk::ListBox::new();
    list.add_css_class("hl-list");
    list.set_selection_mode(gtk::SelectionMode::Single);

    let side = gtk::Box::new(gtk::Orientation::Vertical, 0);
    side.add_css_class("hl-side");
    let brand = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    brand.add_css_class("hl-brand");
    let mark = logo(&engine, 26);
    mark.add_css_class("hl-logo");
    let name = gtk::Label::new(Some("halo"));
    name.add_css_class("hl-brand-name");
    brand.append(&mark);
    brand.append(&name);
    side.append(&brand);
    let tag = label("RGB for the whole PC", &["hl-tagline"]);
    side.append(&tag);
    side.append(&list);
    let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    spacer.set_vexpand(true);
    side.append(&spacer);
    side.append(&label(&format!("v{}", env!("CARGO_PKG_VERSION")), &["hl-side-foot"]));

    let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    body.append(&side);
    body.append(&stack);
    window.set_child(Some(&body));

    let win = Rc::new(Win { engine, stack, list, pages: RefCell::default(), signature: RefCell::default(), tabs: RefCell::default() });

    win.list.connect_row_selected({
        let win = win.clone();
        move |_, row| {
            let Some(row) = row else { return };
            if let Some(name) = win.pages.borrow().get(row.index() as usize) {
                if !name.is_empty() {
                    win.stack.set_visible_child_name(name);
                }
            }
        }
    });

    rebuild(&win, None);
    // pick up devices as they appear (or get access)
    glib::timeout_add_local(Duration::from_millis(400), {
        let win = Rc::downgrade(&win);
        move || {
            let Some(win) = win.upgrade() else { return glib::ControlFlow::Break };
            if signature(&win.engine) != *win.signature.borrow() {
                let current = win.stack.visible_child_name().map(|s| s.to_string());
                rebuild(&win, current);
            }
            glib::ControlFlow::Continue
        }
    });
    window.present();
}

fn signature(e: &Engine) -> String {
    let st = e.state.lock().unwrap();
    let mut s = format!("{}|{}|{}|", st.scanned, st.blocked.len(), st.reloads);
    for d in &st.devices {
        s += &format!("{}:{};", d.key, d.zones.len());
    }
    s += "|";
    for f in &st.fans {
        s += &f.id;
    }
    s
}

fn rebuild(win: &Rc<Win>, keep: Option<String>) {
    *win.signature.borrow_mut() = signature(&win.engine);
    let (devices, blocked, scanned) = {
        let st = win.engine.state.lock().unwrap();
        (st.devices.clone(), st.blocked.clone(), st.scanned)
    };
    while let Some(c) = win.stack.first_child() {
        win.stack.remove(&c);
    }
    while let Some(r) = win.list.row_at_index(0) {
        win.list.remove(&r);
    }
    let mut pages = Vec::new();

    let add_page = |name: &str, page: gtk::Widget| {
        let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&page).build();
        win.stack.add_named(&scroll, Some(name));
    };

    win.list.append(&side_row("\u{f03d8}", "All devices", None, None));
    pages.push("all".to_owned());
    add_page("all", all_page(win, &devices, &blocked, scanned));

    let nfans = win.engine.state.lock().unwrap().fans.iter().filter(|f| f.rpm > 0 || f.controllable).count();
    win.list.append(&side_row("\u{f0210}", "Fans", Some(&format!("{nfans} spinning")), None));
    pages.push("fans".to_owned());
    add_page("fans", fans_page(win));

    let head = gtk::ListBoxRow::new();
    head.set_selectable(false);
    head.set_activatable(false);
    head.set_child(Some(&label("Devices ───", &["hl-side-head"])));
    win.list.append(&head);
    pages.push(String::new());

    for d in &devices {
        let glyph = device_glyph(&d.name);
        let first = d.zones.iter().find(|z| z.leds > 0).map(|z| z.id.clone());
        let zones = d.zones.iter().filter(|z| z.leds > 0).count();
        let sub = format!("{zones} zone{}", if zones == 1 { "" } else { "s" });
        win.list.append(&side_row(glyph, &short_name(&d.name), Some(&sub), first.map(|id| (win.engine.clone(), id))));
        let name = format!("dev:{}", d.key);
        pages.push(name.clone());
        add_page(&name, device_page(win, d));
    }
    if devices.is_empty() {
        let none = gtk::ListBoxRow::new();
        none.set_selectable(false);
        none.set_child(Some(&label(if scanned { "none found yet" } else { "looking…" }, &["hl-side-foot"])));
        win.list.append(&none);
        pages.push(String::new());
    }

    let attention = blocked.len() + usize::from(setup::access_outdated());
    let sub = (attention > 0).then(|| format!("{attention} to look at"));
    win.list.append(&side_row("\u{f013}", "Settings", sub.as_deref(), None));
    pages.push("settings".to_owned());
    add_page("settings", settings_page(win, &devices, &blocked));

    *win.pages.borrow_mut() = pages;
    // HALO_PAGE=fans etc.: open on that page, for screenshots
    let first = std::env::var("HALO_PAGE").unwrap_or_else(|_| "all".into());
    let want = keep.or(Some(first)).filter(|k| win.pages.borrow().contains(k)).unwrap_or_else(|| "all".into());
    let idx = win.pages.borrow().iter().position(|p| *p == want).unwrap_or(0);
    win.stack.set_visible_child_name(&want);
    win.list.select_row(win.list.row_at_index(idx as i32).as_ref());
}

fn device_glyph(name: &str) -> &'static str {
    let n = name.to_lowercase();
    if n.contains("ram") {
        "\u{f035b}"
    } else if n.contains("kraken") {
        "\u{f058c}"
    } else if n.contains("asus") || n.contains("mainboard") {
        "\u{f061a}"
    } else {
        "\u{f0210}"
    }
}

fn short_name(name: &str) -> String {
    let n = name.replace(" GAMING", "").replace(" (WI-FI)", "");
    if n.chars().count() > 24 { n.chars().take(23).collect::<String>() + "…" } else { n }
}

fn side_row(glyph: &str, title: &str, sub: Option<&str>, dot: Option<(Engine, String)>) -> gtk::ListBoxRow {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    b.add_css_class("hl-item");
    b.append(&label("│", &["marker"]));
    b.append(&label(glyph, &["glyph"]));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    text.set_hexpand(true);
    text.append(&label(title, &["hl-item-title"]));
    if let Some(s) = sub {
        text.append(&label(s, &["hl-item-sub"]));
    }
    b.append(&text);
    if let Some((engine, id)) = dot {
        // the device's current color, live
        let a = gtk::DrawingArea::new();
        a.set_content_width(10);
        a.set_content_height(10);
        a.set_valign(gtk::Align::Center);
        let color = Rc::new(move || engine.state.lock().unwrap().frames.get(&id).and_then(|f| f.first().copied()).unwrap_or_default());
        a.set_draw_func({
            let color = color.clone();
            move |_, cr, w, h| led(cr, w as f64 / 2.0, h as f64 / 2.0, 4.0, color(), false)
        });
        live(&a, move || hash(color()));
        b.append(&a);
    }
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&b));
    row
}

// ───────────────────────────── pages ─────────────────────────────

fn page() -> gtk::Box {
    let p = gtk::Box::new(gtk::Orientation::Vertical, 6);
    p.add_css_class("hl-page");
    p
}

fn head(title: &str) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    b.add_css_class("hl-head");
    b.append(&label(title, &["hl-title"]));
    let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
    sep.set_hexpand(true);
    sep.set_valign(gtk::Align::Center);
    b.append(&sep);
    b
}

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    l.set_wrap(true);
    for c in classes {
        l.add_css_class(c);
    }
    l
}

fn all_page(win: &Rc<Win>, devices: &[crate::engine::DeviceView], blocked: &[devices::Blocked], scanned: bool) -> gtk::Widget {
    let p = page();

    if blocked.iter().any(|b| b.permission) || setup::access_outdated() {
        p.append(&access_banner(win, blocked));
    }
    for b in blocked.iter().filter(|b| b.stuck) {
        p.append(&stuck_banner(win, b));
    }

    p.append(&head("Lighting"));
    p.append(&label("Every device shows this, unless you give a zone its own on the device's page.", &["hl-dim"]));
    let editor = effect_editor(
        &win.engine,
        |c| c.lighting.clone(),
        |c, l| c.lighting = l,
    );
    p.append(&own_lighting_hint(&win.engine, devices));
    p.append(&editor);

    // brightness for everything
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.set_margin_top(10);
    row.append(&label("Brightness", &["hl-label"]));
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
    scale.set_hexpand(true);
    scale.set_draw_value(true);
    scale.set_value_pos(gtk::PositionType::Right);
    scale.set_value(win.engine.cfg.lock().unwrap().brightness as f64);
    scale.connect_value_changed({
        let e = win.engine.clone();
        move |s| {
            let v = s.value().round() as u8;
            e.update(|c| c.brightness = v);
        }
    });
    row.append(&scale);
    p.append(&row);
    p.append(&head("Your PC"));
    let stage = gtk::FlowBox::new();
    stage.add_css_class("hl-stage");
    stage.set_selection_mode(gtk::SelectionMode::None);
    stage.set_max_children_per_line(4);
    stage.set_column_spacing(18);
    stage.set_row_spacing(14);
    stage.set_homogeneous(false);
    for d in devices {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        card.add_css_class("hl-devcard");
        card.append(&label(&short_name(&d.name), &["hl-devname"]));
        let zones = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        for z in d.zones.iter().filter(|z| z.leds > 0) {
            let col = gtk::Box::new(gtk::Orientation::Vertical, 6);
            col.append(&zone_art(&win.engine, z, 1.0));
            col.append(&label(&z.name, &["hl-zonename"]));
            zones.append(&col);
        }
        card.append(&zones);
        stage.insert(&card, -1);
    }
    if devices.is_empty() {
        let msg = if !scanned {
            "Looking for devices…".to_owned()
        } else if !blocked.is_empty() {
            "Found your devices, but halo can't talk to them yet. Allow access above.".to_owned()
        } else {
            "No supported RGB devices found. Settings lists what halo knows.".to_owned()
        };
        stage.insert(&label(&msg, &["hl-dim"]), -1);
    }
    p.append(&stage);

    p.upcast()
}

fn own_lighting_hint(e: &Engine, devices: &[crate::engine::DeviceView]) -> gtk::Widget {
    let ids: Vec<String> = devices.iter().flat_map(|d| &d.zones).filter(|z| z.leds > 0).map(|z| z.id.clone()).collect();
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let txt = label("", &["hl-muted"]);
    txt.set_hexpand(true);
    row.append(&txt);
    let btn = gtk::Button::with_label("Use this everywhere");
    btn.set_tooltip_text(Some("Turns off Own lighting for every zone"));
    btn.set_valign(gtk::Align::Center);
    row.append(&btn);

    let update = {
        let (e, row, ids) = (e.clone(), row.downgrade(), ids.clone());
        move || {
            let Some(row) = row.upgrade() else { return };
            let own = {
                let c = e.cfg.lock().unwrap();
                ids.iter().filter(|id| c.has_own_lighting(id)).count()
            };
            row.set_visible(own > 0);
            txt.set_label(&match own {
                n if n == ids.len() => "Every zone has its own lighting, so nothing follows this.".to_owned(),
                1 => "1 zone has its own lighting and doesn't follow this.".to_owned(),
                n => format!("{n} zones have their own lighting and don't follow this."),
            });
        }
    };
    update();
    let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
    holder.append(&row);
    // own lighting is switched on other pages
    holder.connect_map(move |_| update());
    btn.connect_clicked({
        let e = e.clone();
        move |_| e.drop_own_lighting(&ids)
    });
    holder.upcast()
}

fn access_banner(win: &Rc<Win>, blocked: &[devices::Blocked]) -> gtk::Widget {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    b.add_css_class("hl-banner");
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let n = blocked.iter().filter(|b| b.permission).count();
    if n == 0 {
        text.append(&label("halo's device access needs an update", &["hl-setting-title"]));
        text.append(&label("This version can also wake up a controller that stopped answering. Asks for your password once.", &["hl-help"]));
    } else {
        text.append(&label(&format!("Found {n} device{} halo isn't allowed to use yet", if n == 1 { "" } else { "s" }), &["hl-setting-title"]));
        text.append(&label("One click: it adds a small udev rule so your user can talk to them. Asks for your password once.", &["hl-help"]));
    }
    b.append(&text);
    b.append(&access_button(win));
    b.upcast()
}

/// A device that's plugged in but stopped answering.
fn stuck_banner(win: &Rc<Win>, b: &devices::Blocked) -> gtk::Widget {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    row.add_css_class("hl-banner");
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.append(&label(&format!("{} isn't answering", b.name), &["hl-setting-title"]));
    text.append(&label(
        "Its firmware hung. halo resets it over USB by itself; if it stays like this, switch the PC fully off (power supply too) for ten seconds.",
        &["hl-help"],
    ));
    row.append(&text);
    row.append(&reset_button(win, &b.key));
    row.upcast()
}

fn reset_button(win: &Rc<Win>, key: &str) -> gtk::Button {
    let btn = gtk::Button::with_label("Reset now");
    btn.set_valign(gtk::Align::Center);
    btn.connect_clicked({
        let e = win.engine.clone();
        let key = key.to_owned();
        move |btn| {
            btn.set_sensitive(false);
            btn.set_label("Resetting…");
            e.reset(&key);
        }
    });
    btn
}

fn access_button(win: &Rc<Win>) -> gtk::Button {
    let btn = gtk::Button::with_label(if setup::access_outdated() { "Update access" } else { "Allow access" });
    btn.add_css_class("suggested-action");
    btn.set_valign(gtk::Align::Center);
    btn.connect_clicked({
        let e = win.engine.clone();
        move |btn| {
            btn.set_sensitive(false);
            btn.set_label("Waiting for password…");
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(setup::install_access());
            });
            let btn = btn.clone();
            let e = e.clone();
            glib::timeout_add_local(Duration::from_millis(200), move || match rx.try_recv() {
                Ok(Ok(())) => {
                    btn.set_label("Done");
                    e.rescan();
                    glib::ControlFlow::Break
                }
                Ok(Err(err)) => {
                    btn.set_sensitive(true);
                    btn.set_label(if err == "cancelled" { "Allow access" } else { "Try again" });
                    if err != "cancelled" {
                        btn.set_tooltip_text(Some(&err));
                        eprintln!("halo: allow access: {err}");
                    }
                    glib::ControlFlow::Break
                }
                Err(_) => glib::ControlFlow::Continue,
            });
        }
    });
    btn
}

fn device_page(win: &Rc<Win>, d: &crate::engine::DeviceView) -> gtk::Widget {
    let p = page();
    p.append(&label(&d.name, &["hl-big"]));
    if !d.detail.is_empty() {
        p.append(&label(&d.detail, &["hl-dim"]));
    }
    let zones: Vec<&ZoneView> = d.zones.iter().filter(|z| z.leds > 0 || z.configurable).collect();
    if let [z] = zones[..] {
        p.append(&zone_block(win, z));
    } else if !zones.is_empty() {
        p.append(&zone_tabs(win, &d.key, &zones));
    }
    p.upcast()
}

fn zone_tabs(win: &Rc<Win>, device: &str, zones: &[&ZoneView]) -> gtk::Widget {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    b.set_margin_top(8);
    let bar = gtk::FlowBox::new();
    bar.set_selection_mode(gtk::SelectionMode::None);
    bar.set_halign(gtk::Align::Start);
    bar.set_max_children_per_line(zones.len() as u32);
    bar.set_column_spacing(6);
    bar.set_row_spacing(6);
    let stack = gtk::Stack::new();
    stack.set_vhomogeneous(false);
    b.append(&bar);
    b.append(&stack);

    let last = win.tabs.borrow().get(device).cloned();
    let open = zones.iter().position(|z| Some(&z.id) == last.as_ref()).unwrap_or(0);
    let mut first: Option<gtk::ToggleButton> = None;
    for (i, z) in zones.iter().enumerate() {
        stack.add_named(&zone_block(win, z), Some(&z.id));
        let tab = gtk::ToggleButton::with_label(&z.name);
        tab.add_css_class("hl-tab");
        tab.set_group(first.as_ref());
        first.get_or_insert_with(|| tab.clone());
        tab.connect_toggled({
            let (win, stack, device, id) = (Rc::downgrade(win), stack.downgrade(), device.to_owned(), z.id.clone());
            move |t| {
                let (Some(win), Some(stack)) = (win.upgrade(), stack.upgrade()) else { return };
                if t.is_active() {
                    stack.set_visible_child_name(&id);
                    win.tabs.borrow_mut().insert(device.clone(), id.clone());
                }
            }
        });
        tab.set_active(i == open);
        bar.insert(&tab, -1);
    }
    b.upcast()
}

fn zone_block(win: &Rc<Win>, z: &ZoneView) -> gtk::Widget {
    let e = &win.engine;
    let b = gtk::Box::new(gtk::Orientation::Vertical, 10);
    b.add_css_class("hl-zone");

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    top.append(&label(&z.name, &["hl-zone-title"]));
    let count = label("", &["hl-dim"]);
    top.append(&count);
    let set_count = {
        let count = count.clone();
        move |z: &ZoneView| {
            let n = z.leds;
            let what = if z.configurable && z.parts.is_empty() { format!("{n} LEDs, guessed") } else { format!("{n} LED{}", if n == 1 { "" } else { "s" }) };
            count.set_label(&what);
        }
    };
    set_count(z);
    b.append(&top);
    b.append(&zone_art(e, z, 1.15));

    if z.configurable {
        b.append(&parts_editor(e, z, set_count));
    }

    // own lighting or the shared one
    let own_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let txt = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    txt.set_hexpand(true);
    txt.append(&label("Own lighting", &["hl-setting-title"]));
    txt.append(&label("Off: shows the same as all devices.", &["hl-help"]));
    own_row.append(&txt);
    let sw = gtk::Switch::new();
    sw.set_valign(gtk::Align::Center);
    let has_own = e.cfg.lock().unwrap().zones.get(&z.id).is_some_and(|c| c.own.is_some());
    sw.set_active(has_own);
    own_row.append(&sw);
    b.append(&own_row);

    let rev = gtk::Revealer::new();
    rev.set_reveal_child(has_own);
    let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
    rev.set_child(Some(&holder));
    let id = z.id.clone();
    let fill = {
        let e = e.clone();
        let holder = holder.clone();
        let id = id.clone();
        move || {
            while let Some(c) = holder.first_child() {
                holder.remove(&c);
            }
            let (a, bb) = (id.clone(), id.clone());
            holder.append(&effect_editor(
                &e,
                move |c| c.zones.get(&a).and_then(|z| z.own.clone()).unwrap_or_else(|| c.lighting.clone()),
                move |c, l| c.zones.entry(bb.clone()).or_default().own = Some(l),
            ));
        }
    };
    if has_own {
        fill();
    }
    sw.connect_active_notify({
        let e = e.clone();
        let rev = rev.clone();
        move |sw| {
            let on = sw.is_active();
            e.update(|c| {
                let shared = c.lighting.clone();
                let zc = c.zones.entry(id.clone()).or_default();
                zc.own = if on { Some(zc.own.clone().unwrap_or(shared)) } else { None };
            });
            if on {
                fill();
            }
            rev.set_reveal_child(on);
        }
    });
    b.append(&rev);
    b.upcast()
}

/// "What's plugged in": fans and strips in chain order, from presets or by count.
fn parts_editor(e: &Engine, z: &ZoneView, on_change: impl Fn(&ZoneView) + 'static) -> gtk::Widget {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let title = label("Plugged in, starting at the controller:", &["hl-muted"]);
    title.set_hexpand(true);
    top.append(&title);
    b.append(&top);
    let chips = gtk::FlowBox::new();
    chips.set_selection_mode(gtk::SelectionMode::None);
    chips.set_max_children_per_line(6);
    chips.set_column_spacing(6);
    chips.set_row_spacing(6);
    b.append(&chips);

    let parts: Rc<RefCell<Vec<Part>>> = Rc::new(RefCell::new(z.parts.clone()));
    let id = z.id.clone();
    let max = z.max_leds;
    let zv = Rc::new(RefCell::new(z.clone()));
    let on_change = Rc::new(on_change);

    type Redraw = Rc<RefCell<Option<Box<dyn Fn()>>>>;
    let redraw: Redraw = Rc::default();
    let commit = {
        let e = e.clone();
        let parts = parts.clone();
        let id = id.clone();
        let redraw = redraw.clone();
        let zv = zv.clone();
        let on_change = on_change.clone();
        Rc::new(move || {
            let list = parts.borrow().clone();
            e.update(|c| {
                let zc = c.zones.entry(id.clone()).or_default();
                zc.parts = list.clone();
            });
            {
                let mut z = zv.borrow_mut();
                z.leds = if list.is_empty() { UNSET_LEDS.min(max) } else { list.iter().map(|p| p.leds as usize).sum::<usize>().min(max) };
                z.parts = list;
            }
            on_change(&zv.borrow());
            if let Some(f) = redraw.borrow().as_ref() {
                f();
            }
        })
    };
    *redraw.borrow_mut() = Some(Box::new({
        let chips = chips.clone();
        let parts = parts.clone();
        let commit = Rc::downgrade(&commit);
        move || {
            while let Some(c) = chips.first_child() {
                chips.remove(&c);
            }
            let list = parts.borrow().clone();
            if list.is_empty() {
                chips.insert(&label(&format!("Nothing set yet: lighting the first {UNSET_LEDS} LEDs."), &["hl-dim"]), -1);
            }
            for (i, p) in list.iter().enumerate() {
                let name = if p.label.is_empty() {
                    format!("{} · {}", if p.kind == PartKind::Fan { "Fan" } else { "Strip" }, p.leds)
                } else {
                    format!("{} · {}", p.label, p.leds)
                };
                let chip = gtk::Button::new();
                chip.add_css_class("hl-chip");
                chip.set_halign(gtk::Align::Start);
                let inner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                inner.append(&gtk::Label::new(Some(&name)));
                inner.append(&label("×", &["hl-dim"]));
                chip.set_child(Some(&inner));
                chip.set_tooltip_text(Some("Remove"));
                let parts = parts.clone();
                let commit = commit.clone();
                chip.connect_clicked(move |_| {
                    parts.borrow_mut().remove(i);
                    if let Some(c) = commit.upgrade() {
                        c();
                    }
                });
                chips.insert(&chip, -1);
            }
        }
    }));
    if let Some(f) = redraw.borrow().as_ref() {
        f();
    }

    // add a preset, or a custom count
    let add = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let mut names: Vec<String> = vec!["fan or strip…".into()];
    names.extend(PRESETS.iter().map(|p| format!("{} ({} LEDs)", p.label, p.leds)));
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    // how many of the picked one: "3 × LL120"
    let times = gtk::SpinButton::with_range(1.0, 12.0, 1.0);
    times.set_value(1.0);
    times.set_tooltip_text(Some("How many of them"));
    add.append(&times);
    add.append(&label("×", &["hl-dim"]));
    let dd = gtk::DropDown::from_strings(&refs);
    dd.connect_selected_notify({
        let parts = parts.clone();
        let commit = commit.clone();
        let times = times.clone();
        move |dd| {
            let i = dd.selected() as usize;
            if i == 0 {
                return;
            }
            let p = &PRESETS[i - 1];
            let short = p.label.split(" fan").next().unwrap_or(p.label).split(" (").next().unwrap_or(p.label);
            let short = if short.starts_with("ARGB") { String::new() } else { short.replace("Corsair ", "") };
            for _ in 0..times.value() as usize {
                parts.borrow_mut().push(Part { kind: p.kind, leds: p.leds, label: short.clone() });
            }
            commit();
            dd.set_selected(0);
            times.set_value(1.0);
        }
    });
    add.append(&dd);
    // anything else, by LED count
    let custom = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let by_count = label("or by LED count", &["hl-dim"]);
    by_count.set_wrap(false);
    custom.append(&by_count);
    let spin = gtk::SpinButton::with_range(1.0, max as f64, 1.0);
    spin.set_value(16.0);
    custom.append(&spin);
    let fan = gtk::Button::with_label("+ fan");
    let strip = gtk::Button::with_label("+ strip");
    for (btn, kind) in [(&fan, PartKind::Fan), (&strip, PartKind::Strip)] {
        let parts = parts.clone();
        let commit = commit.clone();
        let spin = spin.clone();
        btn.connect_clicked(move |_| {
            parts.borrow_mut().push(Part { kind, leds: spin.value() as u16, label: String::new() });
            commit();
        });
    }
    custom.append(&fan);
    custom.append(&strip);
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 10);
    menu.add_css_class("hl-menu");
    menu.append(&add);
    menu.append(&custom);
    let more = gtk::MenuButton::builder().label("+ Add").popover(&gtk::Popover::builder().child(&menu).build()).build();
    top.append(&more);
    b.upcast()
}

fn settings_page(win: &Rc<Win>, devices: &[crate::engine::DeviceView], blocked: &[devices::Blocked]) -> gtk::Widget {
    let p = page();
    let e = &win.engine;

    // ── devices ──
    p.append(&head("Devices"));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("hl-setting");
    let txt = gtk::Box::new(gtk::Orientation::Vertical, 2);
    txt.set_hexpand(true);
    let need = blocked.iter().filter(|b| b.permission).count();
    let outdated = setup::access_outdated();
    let (status, class) = if need > 0 {
        (format!("{need} device{} waiting for access", if need == 1 { "" } else { "s" }), "warn")
    } else if outdated {
        ("Access rule from an older halo".to_owned(), "warn")
    } else if setup::access_installed() || !devices.is_empty() {
        ("Access: ready".to_owned(), "ok")
    } else {
        ("Access: not set up yet".to_owned(), "warn")
    };
    txt.append(&label(&status, &[class]));
    txt.append(&label(
        &format!("halo talks to the devices over USB. A udev rule ({}) lets the person at the computer do that without root.", setup::RULES),
        &["hl-help"],
    ));
    row.append(&txt);
    if need > 0 || outdated {
        row.append(&access_button(win));
    }
    p.append(&row);

    for d in devices {
        let r = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        r.add_css_class("hl-setting");
        r.append(&label("●", &["ok"]));
        let t = label(&d.name, &["hl-setting-title"]);
        t.set_hexpand(true);
        r.append(&t);
        r.append(&label(&d.detail, &["hl-dim"]));
        p.append(&r);
    }
    for b in blocked {
        let r = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        r.add_css_class("hl-setting");
        r.append(&label("●", &["warn"]));
        let t = label(&b.name, &["hl-setting-title"]);
        t.set_hexpand(true);
        r.append(&t);
        let why = if b.permission {
            "no access yet".to_owned()
        } else if b.stuck {
            "not answering".to_owned()
        } else {
            b.error.clone()
        };
        let w = label(&why, &["hl-dim"]);
        w.set_valign(gtk::Align::Center);
        r.append(&w);
        if b.stuck {
            r.append(&reset_button(win, &b.key));
        }
        p.append(&r);
    }
    let rescan = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    rescan.add_css_class("hl-setting");
    let txt = gtk::Box::new(gtk::Orientation::Vertical, 2);
    txt.set_hexpand(true);
    txt.append(&label("Look for devices", &["hl-setting-title"]));
    txt.append(&label("halo checks every few seconds by itself. Plugged something in? This looks right away.", &["hl-help"]));
    rescan.append(&txt);
    let btn = gtk::Button::with_label("Look now");
    btn.set_valign(gtk::Align::Center);
    btn.connect_clicked({
        let e = e.clone();
        move |_| e.rescan()
    });
    rescan.append(&btn);
    p.append(&rescan);
    if let Some(err) = e.state.lock().unwrap().last_error.clone() {
        p.append(&label(&format!("Last problem: {err}"), &["hl-help"]));
    }

    // ── more devices ──
    p.append(&head("OpenRGB"));
    let connected = e.state.lock().unwrap().openrgb;
    p.append(&setting_switch(
        "Use devices from OpenRGB",
        if connected {
            "Connected to OpenRGB's SDK server: its devices run halo's effects too."
        } else {
            "RAM, GPUs and boards halo can't drive itself. Start OpenRGB with its SDK server (openrgb --server) and they show up here."
        },
        e.cfg.lock().unwrap().openrgb,
        {
            let e = e.clone();
            move |on| {
                e.update(|c| c.openrgb = on);
                e.rescan();
            }
        },
    ));

    // ── running ──
    p.append(&head("Running"));
    p.append(&setting_switch(
        "Start with the desktop",
        "Runs in the background from login, so the lights are right without opening this window.",
        setup::autostart(),
        |on| {
            if let Err(e) = setup::set_autostart(on) {
                eprintln!("halo: autostart: {e}");
            }
        },
    ));
    p.append(&setting_switch(
        "Lights off with the screen",
        "When your monitors go to sleep, the lights go dark too. They come back with the picture.",
        e.cfg.lock().unwrap().sleep_with_screen,
        {
            let e = e.clone();
            move |on| e.update(|c| c.sleep_with_screen = on)
        },
    ));
    let stop = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    stop.add_css_class("hl-setting");
    let txt = gtk::Box::new(gtk::Orientation::Vertical, 2);
    txt.set_hexpand(true);
    txt.append(&label("Stop halo", &["hl-setting-title"]));
    txt.append(&label(
        "Closing the window keeps the lights going. This stops it: the devices go back to their own effects, fans halo steered stay at a safe 70%.",
        &["hl-help"],
    ));
    stop.append(&txt);
    let btn = gtk::Button::with_label("Stop");
    btn.add_css_class("destructive-action");
    btn.set_valign(gtk::Align::Center);
    btn.set_action_name(Some("app.quit"));
    stop.append(&btn);
    p.append(&stop);

    // ── look ──
    p.append(&head("Look"));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("hl-setting");
    let txt = gtk::Box::new(gtk::Orientation::Vertical, 2);
    txt.set_hexpand(true);
    txt.append(&label("Theme", &["hl-setting-title"]));
    let zname = theme::zunder_theme_name();
    txt.append(&label(
        &match &zname {
            Some(n) => format!("zunder's palettes. \"Follow zunder\" uses {n}."),
            None => "zunder's palettes.".to_owned(),
        },
        &["hl-help"],
    ));
    row.append(&txt);
    let mut names = vec!["zunder".to_owned()];
    names.extend(BUILTIN.iter().map(|t| t.name.to_owned()));
    let shown: Vec<String> = names.iter().map(|n| if n == "zunder" { "Follow zunder".into() } else { n.clone() }).collect();
    let refs: Vec<&str> = shown.iter().map(String::as_str).collect();
    let dd = gtk::DropDown::from_strings(&refs);
    dd.set_valign(gtk::Align::Center);
    let cur = e.cfg.lock().unwrap().theme.clone();
    dd.set_selected(names.iter().position(|n| *n == cur).unwrap_or(0) as u32);
    dd.connect_selected_notify({
        let e = e.clone();
        move |dd| {
            let name = names[dd.selected() as usize].clone();
            e.update(|c| c.theme = name);
            repaint(&e.cfg.lock().unwrap());
        }
    });
    row.append(&dd);
    p.append(&row);

    // accent: the theme's, or one of a few
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("hl-setting");
    let txt = gtk::Box::new(gtk::Orientation::Vertical, 2);
    txt.set_hexpand(true);
    txt.append(&label("Accent", &["hl-setting-title"]));
    txt.append(&label("Titles, buttons and the selected page. The first one follows the theme.", &["hl-help"]));
    row.append(&txt);
    let swatches = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    swatches.set_valign(gtk::Align::Center);
    let current = e.cfg.lock().unwrap().accent.clone();
    let mut buttons: Vec<(gtk::Button, String)> = Vec::new();
    let theme_accent = {
        let mut c = e.cfg.lock().unwrap().clone();
        c.accent.clear();
        Rgb::parse(&theme::resolved(&c)[5]).unwrap_or_default()
    };
    for hex in std::iter::once("").chain(ACCENTS.iter().copied()) {
        let c = if hex.is_empty() { theme_accent } else { Rgb::parse(hex).unwrap_or_default() };
        let b = swatch(c, true);
        if hex.is_empty() {
            b.set_tooltip_text(Some("The theme's own"));
        }
        if current.eq_ignore_ascii_case(hex) {
            b.add_css_class("selected");
        }
        buttons.push((b, hex.to_owned()));
    }
    let buttons = Rc::new(buttons);
    for (b, hex) in buttons.iter() {
        swatches.append(b);
        b.connect_clicked({
            let e = e.clone();
            let hex = hex.clone();
            let all = buttons.clone();
            move |me| {
                for (o, _) in all.iter() {
                    o.remove_css_class("selected");
                }
                me.add_css_class("selected");
                let hex = hex.clone();
                e.update(|c| c.accent = hex);
                repaint(&e.cfg.lock().unwrap());
            }
        });
    }
    row.append(&swatches);
    p.append(&row);

    // ── about ──
    p.append(&head("About"));
    let about = gtk::Box::new(gtk::Orientation::Horizontal, 20);
    about.set_margin_top(8);
    let big = logo(e, 84);
    big.set_valign(gtk::Align::Start);
    about.append(&big);
    let txt = gtk::Box::new(gtk::Orientation::Vertical, 4);
    txt.set_hexpand(true);
    txt.append(&label(&format!("halo {}", env!("CARGO_PKG_VERSION")), &["hl-big"]));
    txt.append(&label("RGB lighting and fans for the whole PC. GPL-2.0-or-later. The device protocols come from OpenRGB and liquidctl.", &["hl-help"]));
    let mut seen = Vec::new();
    for s in devices::SUPPORTED {
        if !seen.contains(&s.name) {
            seen.push(s.name);
        }
    }
    txt.append(&label(&format!("Knows: {}, plus anything OpenRGB supports.", seen.join(" · ")), &["hl-help"]));
    txt.append(&label(&format!("Config: {}", config::path().display()), &["hl-help"]));
    about.append(&txt);
    p.append(&about);
    p.upcast()
}

const ACCENTS: &[&str] = &["#b4befe", "#89b4fa", "#89dceb", "#a6e3a1", "#f9e2af", "#fab387", "#f38ba8", "#cba6f7"];

/// halo's mark: a ring of LEDs showing the current lighting, live.
fn logo(e: &Engine, size: i32) -> gtk::DrawingArea {
    let a = gtk::DrawingArea::new();
    a.set_content_width(size);
    a.set_content_height(size);
    let e = e.clone();
    let n = 12;
    let pos: Vec<f64> = (0..n).map(|i| i as f64 / n as f64).collect();
    let colors = Rc::new(move || {
        let mut lighting = e.cfg.lock().unwrap().lighting.clone();
        if lighting.effect == Effect::Off {
            lighting = Lighting { effect: Effect::Rainbow, ..lighting };
        }
        let mut out = Vec::new();
        lighting.render(now(), &pos, &mut out);
        out
    });
    a.set_draw_func({
        let colors = colors.clone();
        move |_, cr, w, h| {
            let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
            let r = cx.min(cy) * 0.72;
            let dot = (r * 0.17).max(1.6);
            for (i, c) in colors().iter().enumerate() {
                // start at the top, clockwise
                let a = std::f64::consts::TAU * i as f64 / n as f64 - std::f64::consts::FRAC_PI_2;
                led(cr, cx + r * a.cos(), cy + r * a.sin(), dot, *c, false);
            }
        }
    });
    live_decor(&a, move || hash(colors()));
    a
}

fn setting_switch(title: &str, help: &str, on: bool, f: impl Fn(bool) + 'static) -> gtk::Widget {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("hl-setting");
    let txt = gtk::Box::new(gtk::Orientation::Vertical, 2);
    txt.set_hexpand(true);
    txt.append(&label(title, &["hl-setting-title"]));
    txt.append(&label(help, &["hl-help"]));
    row.append(&txt);
    let sw = gtk::Switch::new();
    sw.set_active(on);
    sw.set_valign(gtk::Align::Center);
    sw.connect_active_notify(move |s| f(s.is_active()));
    row.append(&sw);
    row.upcast()
}

// ───────────────────────────── effect editor ─────────────────────────────

const QUICK: &[&str] = &[
    "#ffffff", "#f38ba8", "#fab387", "#f9e2af", "#a6e3a1", "#94e2d5", "#89dceb", "#89b4fa", "#b4befe", "#cba6f7", "#f5c2e7", "#ff0000", "#00ff00", "#0000ff",
];

/// Effect tiles, colors and speed for one `Lighting` in the config.
fn effect_editor(e: &Engine, get: impl Fn(&Config) -> Lighting + 'static, set: impl Fn(&mut Config, Lighting) + 'static) -> gtk::Widget {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
    root.set_margin_top(10);
    let state = Rc::new(RefCell::new(get(&e.cfg.lock().unwrap())));
    let slot = Rc::new(Cell::new(0usize));
    let set = Rc::new(set);

    // effect tiles, each one a small live preview
    let tiles = gtk::FlowBox::new();
    tiles.set_selection_mode(gtk::SelectionMode::None);
    tiles.set_max_children_per_line(8);
    tiles.set_min_children_per_line(4);
    tiles.set_column_spacing(8);
    tiles.set_row_spacing(8);
    tiles.set_homogeneous(true);
    root.append(&tiles);

    let help = label("", &["hl-dim"]);
    root.append(&help);

    let colors_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    colors_row.append(&label("Colors", &["hl-label"]));
    let swatches = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    colors_row.append(&swatches);
    let quick = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    quick.set_margin_start(18);
    quick.set_valign(gtk::Align::Center);
    colors_row.append(&quick);
    root.append(&colors_row);

    let speed_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    speed_row.append(&label("Speed", &["hl-label"]));
    let speed = gtk::Scale::with_range(gtk::Orientation::Horizontal, 1.0, 100.0, 1.0);
    speed.set_hexpand(true);
    speed.set_draw_value(true);
    speed.set_value_pos(gtk::PositionType::Right);
    speed.set_value(state.borrow().speed as f64);
    speed_row.append(&speed);
    root.append(&speed_row);

    let save = {
        let e = e.clone();
        let state = state.clone();
        let set = set.clone();
        Rc::new(move || {
            let l = state.borrow().clone();
            e.update(|c| set(c, l));
        })
    };

    type Refresh = Rc<RefCell<Option<Box<dyn Fn()>>>>;
    let refresh: Refresh = Rc::default();
    let mut buttons: Vec<(Effect, gtk::Button)> = Vec::new();
    for m in effects::ALL {
        let btn = gtk::Button::new();
        btn.add_css_class("hl-tile");
        let inner = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let a = gtk::DrawingArea::new();
        a.set_content_width(96);
        a.set_content_height(14);
        let st = state.clone();
        let effect = m.effect;
        let colors = Rc::new(move || {
            let mut l = st.borrow().clone();
            l.effect = effect;
            let n = 10;
            let pos: Vec<f64> = (0..n).map(|i| i as f64 / (n - 1) as f64).collect();
            let mut out = Vec::new();
            l.render(now(), &pos, &mut out);
            out
        });
        a.set_draw_func({
            let colors = colors.clone();
            move |_, cr, w, h| {
                let colors = colors();
                let step = w as f64 / colors.len() as f64;
                for (i, c) in colors.iter().enumerate() {
                    led(cr, step * (i as f64 + 0.5), h as f64 / 2.0, 3.6, *c, true);
                }
            }
        });
        live_decor(&a, move || hash(colors()));
        inner.append(&a);
        let name = gtk::Label::new(Some(m.name));
        name.add_css_class("hl-tile-name");
        inner.append(&name);
        btn.set_child(Some(&inner));
        btn.set_tooltip_text(Some(m.help));
        btn.connect_clicked({
            let state = state.clone();
            let save = save.clone();
            let refresh = refresh.clone();
            move |_| {
                state.borrow_mut().effect = effect;
                save();
                if let Some(f) = refresh.borrow().as_ref() {
                    f();
                }
            }
        });
        tiles.insert(&btn, -1);
        buttons.push((m.effect, btn));
    }

    for hex in QUICK {
        let c = Rgb::parse(hex).unwrap();
        let b = swatch(c, true);
        b.set_tooltip_text(Some(hex));
        let state = state.clone();
        let slot = slot.clone();
        let save = save.clone();
        let refresh = refresh.clone();
        b.connect_clicked(move |_| {
            {
                let mut s = state.borrow_mut();
                let pal = s.palette();
                s.colors = pal;
                let i = slot.get().min(s.colors.len().saturating_sub(1));
                if s.colors.is_empty() {
                    s.colors.push(c);
                } else {
                    s.colors[i] = c;
                }
            }
            save();
            if let Some(f) = refresh.borrow().as_ref() {
                f();
            }
        });
        quick.append(&b);
    }

    speed.connect_value_changed({
        let state = state.clone();
        let save = save.clone();
        move |s| {
            state.borrow_mut().speed = s.value().round() as u8;
            save();
        }
    });

    *refresh.borrow_mut() = Some(Box::new({
        let state = state.clone();
        let refresh = Rc::downgrade(&refresh);
        let save = save.clone();
        move || {
            let l = state.borrow().clone();
            let m = effects::meta(l.effect);
            for (eff, b) in &buttons {
                if *eff == l.effect {
                    b.add_css_class("selected");
                } else {
                    b.remove_css_class("selected");
                }
            }
            help.set_label(m.help);
            colors_row.set_visible(m.colors.1 > 0);
            speed_row.set_visible(m.speed);

            while let Some(c) = swatches.first_child() {
                swatches.remove(&c);
            }
            let pal = l.palette();
            if slot.get() >= pal.len() {
                slot.set(0);
            }
            for (i, c) in pal.iter().enumerate() {
                let b = swatch(*c, false);
                if i == slot.get() && pal.len() > 1 {
                    b.add_css_class("selected");
                }
                b.set_tooltip_text(Some("Click to pick a color"));
                let (state, slot, save, refresh) = (state.clone(), slot.clone(), save.clone(), refresh.clone());
                let c = *c;
                b.connect_clicked(move |b| {
                    slot.set(i);
                    let dialog = gtk::ColorDialog::builder().with_alpha(false).title("Color").build();
                    let parent = b.root().and_downcast::<gtk::Window>();
                    let rgba = gdk::RGBA::new(c.0 as f32 / 255.0, c.1 as f32 / 255.0, c.2 as f32 / 255.0, 1.0);
                    let (state, save, refresh2) = (state.clone(), save.clone(), refresh.clone());
                    dialog.choose_rgba(parent.as_ref(), Some(&rgba), gio::Cancellable::NONE, move |res| {
                        let refresh = refresh2;
                        if let Ok(v) = res {
                            let picked = Rgb::from_f(v.red() as f64, v.green() as f64, v.blue() as f64);
                            {
                                let mut s = state.borrow_mut();
                                let pal = s.palette();
                                s.colors = pal;
                                if i < s.colors.len() {
                                    s.colors[i] = picked;
                                }
                            }
                            save();
                        }
                        if let Some(f) = refresh.upgrade() {
                            if let Some(f) = f.borrow().as_ref() {
                                f();
                            }
                        }
                    });
                    if let Some(f) = refresh.upgrade() {
                        if let Some(f) = f.borrow().as_ref() {
                            f();
                        }
                    }
                });
                swatches.append(&b);
            }
            if pal.len() < m.colors.1 {
                let add = gtk::Button::with_label("+");
                add.set_tooltip_text(Some("Add a color"));
                let (state, save, refresh, slot) = (state.clone(), save.clone(), refresh.clone(), slot.clone());
                add.connect_clicked(move |_| {
                    {
                        let mut s = state.borrow_mut();
                        let mut pal = s.palette();
                        let next = Rgb::hsv(pal.len() as f64 * 0.17 + 0.6, 0.35, 1.0);
                        pal.push(next);
                        slot.set(pal.len() - 1);
                        s.colors = pal;
                    }
                    save();
                    if let Some(f) = refresh.upgrade() {
                        if let Some(f) = f.borrow().as_ref() {
                            f();
                        }
                    }
                });
                swatches.append(&add);
            }
            if pal.len() > m.colors.0.max(1) {
                let rm = gtk::Button::with_label("−");
                rm.set_tooltip_text(Some("Remove the selected color"));
                let (state, save, refresh, slot) = (state.clone(), save.clone(), refresh.clone(), slot.clone());
                rm.connect_clicked(move |_| {
                    {
                        let mut s = state.borrow_mut();
                        let mut pal = s.palette();
                        let i = slot.get().min(pal.len() - 1);
                        pal.remove(i);
                        slot.set(i.saturating_sub(1));
                        s.colors = pal;
                    }
                    save();
                    if let Some(f) = refresh.upgrade() {
                        if let Some(f) = f.borrow().as_ref() {
                            f();
                        }
                    }
                });
                swatches.append(&rm);
            }
        }
    }));
    if let Some(f) = refresh.borrow().as_ref() {
        f();
    }
    root.upcast()
}

fn swatch(c: Rgb, small: bool) -> gtk::Button {
    let b = gtk::Button::new();
    b.add_css_class("hl-swatch");
    if small {
        b.add_css_class("small");
    }
    let a = gtk::DrawingArea::new();
    a.set_draw_func(move |_, cr, w, h| {
        let (r, g, bl) = c.f();
        cr.set_source_rgb(r, g, bl);
        let rad = (w.min(h) as f64) / 2.0;
        cr.arc(w as f64 / 2.0, h as f64 / 2.0, rad, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    });
    let d = if small { 16 } else { 22 };
    a.set_content_width(d);
    a.set_content_height(d);
    b.set_child(Some(&a));
    b.set_halign(gtk::Align::Center);
    b.set_valign(gtk::Align::Center);
    b
}

// ───────────────────────────── drawing ─────────────────────────────

/// Gradients are slow to draw, so each size is drawn once and only recolored.
fn glow(r: f64) -> Option<gtk::cairo::ImageSurface> {
    GLOWS.with(|g| {
        if let Some(s) = g.borrow().get(&r.to_bits()) {
            return Some(s.clone());
        }
        let half = (r * 2.6).ceil() + 1.0;
        let s = gtk::cairo::ImageSurface::create(gtk::cairo::Format::A8, half as i32 * 2, half as i32 * 2).ok()?;
        let cr = gtk::cairo::Context::new(&s).ok()?;
        let fade = gtk::cairo::RadialGradient::new(half, half, r * 0.4, half, half, r * 2.6);
        fade.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 1.0);
        fade.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.0);
        cr.set_source(&fade).ok()?;
        cr.paint().ok()?;
        g.borrow_mut().insert(r.to_bits(), s.clone());
        Some(s)
    })
}

/// One LED: a soft glow and a bright core. `dim_empty` draws black LEDs as an empty ring.
fn led(cr: &gtk::cairo::Context, x: f64, y: f64, r: f64, c: Rgb, dim_empty: bool) {
    let (ghost, _) = INK.with(|i| *i.borrow());
    let (cr_, cg, cb) = c.f();
    let lum = cr_.max(cg).max(cb);
    if lum < 0.03 {
        let (gr, gg, gb) = ghost.f();
        cr.set_source_rgb(gr, gg, gb);
        cr.set_line_width(1.0);
        cr.arc(x, y, r * 0.8, 0.0, std::f64::consts::TAU);
        let _ = if dim_empty { cr.stroke() } else { cr.fill() };
        return;
    }
    if let Some(glow) = glow(r) {
        let half = glow.width() as f64 / 2.0;
        cr.set_source_rgba(cr_, cg, cb, 0.55 * lum);
        let _ = cr.mask_surface(&glow, x - half, y - half);
    }
    // a touch of white in the middle, like a real diode
    let core = c.mix(Rgb(255, 255, 255), 0.25 * lum);
    let (r2, g2, b2) = core.f();
    cr.set_source_rgb(r2, g2, b2);
    cr.arc(x, y, r, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();
}

#[derive(Clone, Copy)]
enum Group {
    Ring { leds: usize, big: bool },
    Line(usize),
    Spots(usize),
}

const PER_LINE: usize = 20;
const STEP: f64 = 13.0;

impl Group {
    fn size(self, k: f64) -> (f64, f64) {
        match self {
            Group::Ring { big, .. } => {
                let d = if big { 104.0 } else { 74.0 } * k;
                (d, d)
            }
            Group::Line(n) => {
                let cols = n.clamp(1, PER_LINE) as f64;
                let rows = n.div_ceil(PER_LINE).max(1) as f64;
                (cols * STEP * k + 6.0, rows * STEP * k + 6.0)
            }
            Group::Spots(n) => (n.max(1) as f64 * 26.0 * k, 30.0 * k),
        }
    }

    fn leds(self) -> usize {
        match self {
            Group::Ring { leds, .. } => leds,
            Group::Line(n) | Group::Spots(n) => n,
        }
    }
}

fn groups(z: &ZoneView) -> Vec<Group> {
    if z.configurable && !z.parts.is_empty() {
        let mut left = z.leds;
        let mut out = Vec::new();
        for p in &z.parts {
            let n = (p.leds as usize).min(left);
            left -= n;
            if n == 0 {
                break;
            }
            out.push(match p.kind {
                PartKind::Fan => Group::Ring { leds: n, big: false },
                PartKind::Strip => Group::Line(n),
            });
        }
        return out;
    }
    match z.shape {
        Shape::Ring => vec![Group::Ring { leds: z.leds, big: true }],
        Shape::Spots => vec![Group::Spots(z.leds)],
        Shape::Strip => vec![Group::Line(z.leds)],
    }
}

const GAP: f64 = 14.0;
const MAX_W: f64 = 560.0;

/// Where each group goes, wrapping onto new rows; and the total size.
fn place(gs: &[Group], k: f64) -> (Vec<(f64, f64)>, f64, f64) {
    let (mut x, mut y, mut row_h, mut w) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let mut at = Vec::new();
    for g in gs {
        let (gw, gh) = g.size(k);
        if x > 0.0 && x + gw > MAX_W {
            x = 0.0;
            y += row_h + GAP;
            row_h = 0.0;
        }
        at.push((x, y));
        x += gw + GAP;
        w = w.max(x - GAP);
        row_h = row_h.max(gh);
    }
    (at, w.max(1.0), (y + row_h).max(1.0))
}

/// A live drawing of a zone: fans as rings, strips as rows of LEDs, mainboard LEDs as spots.
fn zone_art(e: &Engine, z: &ZoneView, k: f64) -> gtk::DrawingArea {
    let a = gtk::DrawingArea::new();
    a.set_halign(gtk::Align::Start);
    let id = z.id.clone();
    let state = e.state.clone();
    let shows = {
        let (state, id) = (state.clone(), id.clone());
        move || {
            let st = state.lock().unwrap();
            let zone = st.devices.iter().flat_map(|d| d.zones.iter()).find(|z| z.id == id);
            hash((zone.map(|z| (z.leds, &z.parts)), st.frames.get(&id)))
        }
    };
    let size = Rc::new(Cell::new((0, 0)));
    let resize = {
        let a = a.downgrade();
        let size = size.clone();
        move |w: f64, h: f64| {
            let s = (w.ceil() as i32, h.ceil() as i32);
            if size.get() != s {
                size.set(s);
                if let Some(a) = a.upgrade() {
                    let (a, s) = (a.clone(), s);
                    glib::idle_add_local_once(move || {
                        a.set_content_width(s.0);
                        a.set_content_height(s.1);
                    });
                }
            }
        }
    };
    let (_, w0, h0) = place(&groups(z), k);
    a.set_content_width(w0.ceil() as i32);
    a.set_content_height(h0.ceil() as i32);
    size.set((w0.ceil() as i32, h0.ceil() as i32));

    a.set_draw_func(move |_, cr, _, _| {
        let (zone, colors) = {
            let st = state.lock().unwrap();
            let zone = st.devices.iter().flat_map(|d| d.zones.iter()).find(|z| z.id == id).cloned();
            (zone, st.frames.get(&id).cloned().unwrap_or_default())
        };
        let Some(zone) = zone else { return };
        let gs = groups(&zone);
        let (at, w, h) = place(&gs, k);
        resize(w, h);
        let mut i = 0;
        for (g, (x, y)) in gs.iter().zip(at) {
            let n = g.leds();
            let col = |j: usize| colors.get(i + j).copied().unwrap_or_default();
            match *g {
                Group::Ring { leds, big } => {
                    let (gw, _) = g.size(k);
                    let (cx, cy) = (x + gw / 2.0, y + gw / 2.0);
                    let r = gw / 2.0 - 9.0 * k;
                    let (ghost, _) = INK.with(|i| *i.borrow());
                    let (gr, gg, gb) = ghost.f();
                    // the fan frame and hub
                    cr.set_source_rgba(gr, gg, gb, 0.9);
                    cr.set_line_width(1.0);
                    cr.arc(cx, cy, r * 0.42, 0.0, std::f64::consts::TAU);
                    let _ = cr.stroke();
                    let dot = if big { 4.2 } else if leds > 20 { 2.4 } else { 3.2 } * k;
                    for j in 0..leds {
                        let ang = -std::f64::consts::FRAC_PI_2 + j as f64 / leds as f64 * std::f64::consts::TAU;
                        led(cr, cx + r * ang.cos(), cy + r * ang.sin(), dot, col(j), false);
                    }
                }
                Group::Line(n) => {
                    for j in 0..n {
                        let (cx, cy) = (x + 3.0 + STEP * k * ((j % PER_LINE) as f64 + 0.5), y + 3.0 + STEP * k * ((j / PER_LINE) as f64 + 0.5));
                        led(cr, cx, cy, 3.4 * k, col(j), false);
                    }
                }
                Group::Spots(n) => {
                    for j in 0..n {
                        led(cr, x + 26.0 * k * (j as f64 + 0.5), y + 15.0 * k, 6.0 * k, col(j), false);
                    }
                }
            }
            i += n;
        }
    });
    live(&a, shows);
    a
}

// ───────────────────────────── fans ─────────────────────────────

/// A temperature's color: cool to hot.
fn heat(c: f64) -> &'static str {
    if c >= 80.0 {
        "hl-hot"
    } else if c >= 65.0 {
        "hl-warm"
    } else {
        "hl-cool"
    }
}

fn fans_page(win: &Rc<Win>) -> gtk::Widget {
    let p = page();
    let e = win.engine.clone();
    let (fans, temps) = {
        let st = e.state.lock().unwrap();
        (st.fans.clone(), st.temps.clone())
    };

    p.append(&head("Temperatures"));
    let tbox = gtk::FlowBox::new();
    tbox.set_selection_mode(gtk::SelectionMode::None);
    tbox.set_max_children_per_line(6);
    tbox.set_column_spacing(10);
    tbox.set_row_spacing(10);
    // the interesting ones first
    let mut order: Vec<&fans::Temp> = temps.iter().collect();
    let rank = |t: &fans::Temp| match t.device.as_str() {
        "CPU" => 0,
        d if d.starts_with("GPU") => 1,
        _ if t.label == "Liquid" => 2,
        "Mainboard" => 4,
        "SSD" => 5,
        _ => 3,
    };
    order.sort_by_key(|t| rank(t));
    let mut temp_labels: Vec<(String, gtk::Label)> = Vec::new();
    for t in order.iter().take(12) {
        let tile = gtk::Box::new(gtk::Orientation::Vertical, 2);
        tile.add_css_class("hl-temp");
        let dev = short_name(&t.device);
        let name = if t.label == t.device || t.label.starts_with("Temp") { dev } else { format!("{dev} · {}", t.label) };
        tile.append(&label(&name, &["hl-dim"]));
        let v = label(&format!("{:.1}°", t.celsius), &["hl-temp-value", heat(t.celsius)]);
        tile.append(&v);
        temp_labels.push((t.id.clone(), v));
        tbox.insert(&tile, -1);
    }
    if temps.is_empty() {
        tbox.insert(&label("No temperature sensors found.", &["hl-dim"]), -1);
    }
    p.append(&tbox);

    let fh = head("Fans");
    let empty_sw = gtk::Switch::new();
    empty_sw.set_valign(gtk::Align::Center);
    let empty_lbl = label("empty headers", &["hl-dim"]);
    fh.append(&empty_lbl);
    fh.append(&empty_sw);
    p.append(&fh);
    p.append(&label(
        "Speeds come from halo's own devices and from the kernel (mainboard, GPU). The ones with a mode menu halo can set; the rest follow your BIOS or GPU driver.",
        &["hl-dim"],
    ));

    let grid = gtk::FlowBox::new();
    grid.set_selection_mode(gtk::SelectionMode::None);
    grid.set_max_children_per_line(3);
    grid.set_min_children_per_line(1);
    grid.set_column_spacing(12);
    grid.set_row_spacing(12);
    grid.set_homogeneous(true);
    grid.set_margin_top(8);

    struct Live {
        id: String,
        rpm: gtk::Label,
        duty: gtk::Label,
        follow: gtk::Label,
    }
    let mut lives: Vec<Live> = Vec::new();
    let mut empties: Vec<gtk::Widget> = Vec::new();
    // halo's own first, then by device
    let mut sorted = fans.clone();
    sorted.sort_by_key(|f| (!f.controllable, f.device.clone()));
    for f in &sorted {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        card.add_css_class("hl-fan");
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        top.append(&fan_art(&e, &f.id, f.pump));
        let names = gtk::Box::new(gtk::Orientation::Vertical, 2);
        names.set_valign(gtk::Align::Center);
        names.append(&label(&f.label, &["hl-setting-title"]));
        names.append(&label(&short_name(&f.device), &["hl-dim"]));
        top.append(&names);
        card.append(&top);

        let nums = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let rpm = label(&format!("{} rpm", f.rpm), &["hl-fan-rpm"]);
        let duty = label(&f.duty.map(|d| format!("{d}%")).unwrap_or_default(), &["hl-dim"]);
        duty.set_valign(gtk::Align::End);
        nums.append(&rpm);
        nums.append(&duty);
        card.append(&nums);

        let follow = label("", &["hl-help"]);
        if f.controllable {
            card.append(&fan_controls(&e, f, &follow));
        } else {
            card.append(&label("set by BIOS / driver", &["hl-help"]));
        }
        card.append(&follow);
        lives.push(Live { id: f.id.clone(), rpm, duty, follow });
        let child = gtk::FlowBoxChild::new();
        child.set_child(Some(&card));
        if f.rpm == 0 && !f.controllable {
            child.set_visible(false);
            empties.push(child.clone().upcast());
        }
        grid.insert(&child, -1);
    }
    if fans.is_empty() {
        grid.insert(&label("No fans found yet.", &["hl-dim"]), -1);
    }
    empty_lbl.set_visible(!empties.is_empty());
    empty_sw.set_visible(!empties.is_empty());
    empty_sw.connect_active_notify(move |sw| {
        for w in &empties {
            w.set_visible(sw.is_active());
        }
    });
    p.append(&grid);

    // numbers once a second
    let pw = p.downgrade();
    glib::timeout_add_local(Duration::from_millis(1000), move || {
        let Some(page) = pw.upgrade() else { return glib::ControlFlow::Break };
        if !page.is_mapped() {
            return glib::ControlFlow::Continue;
        }
        let (fans, temps, cfg) = {
            let st = e.state.lock().unwrap();
            (st.fans.clone(), st.temps.clone(), e.cfg.lock().unwrap().fans.clone())
        };
        for l in &lives {
            let Some(f) = fans.iter().find(|f| f.id == l.id) else { continue };
            l.rpm.set_label(&format!("{} rpm", f.rpm));
            l.duty.set_label(&f.duty.map(|d| format!("{d}%")).unwrap_or_default());
            let fc = cfg.get(&f.id).cloned().unwrap_or_default();
            let text = match fc.mode {
                fans::Mode::Silent | fans::Mode::Balanced | fans::Mode::Performance => {
                    let sensor = if fc.sensor.is_empty() { fans::default_sensor(f.pump, &temps).to_owned() } else { fc.sensor.clone() };
                    match fans::pick(&temps, &sensor) {
                        Some(t) => format!("follows {} at {:.0}°", sensor_name(&sensor, &temps), t.celsius),
                        None => "no temperature: running full".to_owned(),
                    }
                }
                _ => String::new(),
            };
            l.follow.set_label(&text);
            l.follow.set_visible(!text.is_empty());
        }
        for (id, lbl) in &temp_labels {
            if let Some(t) = temps.iter().find(|t| &t.id == id) {
                lbl.set_label(&format!("{:.1}°", t.celsius));
                for c in ["hl-hot", "hl-warm", "hl-cool"] {
                    lbl.remove_css_class(c);
                }
                lbl.add_css_class(heat(t.celsius));
            }
        }
        glib::ControlFlow::Continue
    });
    p.upcast()
}

fn sensor_name(sensor: &str, temps: &[fans::Temp]) -> String {
    match sensor {
        "cpu" => "CPU".into(),
        "gpu" => "GPU".into(),
        "liquid" => "liquid".into(),
        id => temps.iter().find(|t| t.id == id).map(|t| format!("{} {}", t.device, t.label)).unwrap_or_else(|| id.to_owned()),
    }
}

/// Mode menu, and a slider (fixed) or sensor menu (curves).
fn fan_controls(e: &Engine, f: &fans::Fan, follow: &gtk::Label) -> gtk::Widget {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let cur = e.cfg.lock().unwrap().fans.get(&f.id).cloned().unwrap_or_default();
    let names: Vec<&str> = fans::MODES.iter().map(|(_, n)| *n).collect();
    let dd = gtk::DropDown::from_strings(&names);
    dd.add_css_class("hl-fan-mode");
    dd.set_selected(fans::MODES.iter().position(|(m, _)| *m == cur.mode).unwrap_or(0) as u32);
    b.append(&dd);

    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, f.min_duty as f64, 100.0, 1.0);
    scale.set_value(cur.duty.max(f.min_duty) as f64);
    scale.set_draw_value(true);
    scale.set_value_pos(gtk::PositionType::Right);
    scale.set_visible(cur.mode == fans::Mode::Fixed);
    b.append(&scale);

    let temps = e.state.lock().unwrap().temps.clone();
    let mut keys: Vec<String> = vec!["cpu".into()];
    if fans::pick(&temps, "gpu").is_some() {
        keys.push("gpu".into());
    }
    if fans::pick(&temps, "liquid").is_some() {
        keys.push("liquid".into());
    }
    keys.extend(temps.iter().map(|t| t.id.clone()));
    let shown: Vec<String> = keys.iter().map(|k| format!("follow {}", sensor_name(k, &temps))).collect();
    let refs: Vec<&str> = shown.iter().map(String::as_str).collect();
    let sensor = gtk::DropDown::from_strings(&refs);
    let def = if cur.sensor.is_empty() { fans::default_sensor(f.pump, &temps).to_owned() } else { cur.sensor.clone() };
    sensor.set_selected(keys.iter().position(|k| *k == def).unwrap_or(0) as u32);
    let curve = |m: fans::Mode| matches!(m, fans::Mode::Silent | fans::Mode::Balanced | fans::Mode::Performance);
    sensor.set_visible(curve(cur.mode));
    b.append(&sensor);

    let id = f.id.clone();
    dd.connect_selected_notify({
        let (e, id, scale, sensor, follow) = (e.clone(), id.clone(), scale.clone(), sensor.clone(), follow.clone());
        move |dd| {
            let mode = fans::MODES[dd.selected() as usize].0;
            e.update(|c| c.fans.entry(id.clone()).or_default().mode = mode);
            scale.set_visible(mode == fans::Mode::Fixed);
            sensor.set_visible(curve(mode));
            if !curve(mode) {
                follow.set_visible(false);
            }
        }
    });
    scale.connect_value_changed({
        let (e, id) = (e.clone(), id.clone());
        move |s| {
            let v = s.value().round() as u8;
            e.update(|c| c.fans.entry(id.clone()).or_default().duty = v);
        }
    });
    sensor.connect_selected_notify({
        let e = e.clone();
        move |dd| {
            let k = keys[dd.selected() as usize].clone();
            e.update(|c| c.fans.entry(id.clone()).or_default().sensor = k);
        }
    });
    b.upcast()
}

/// A fan (or pump) spinning at its real speed, slowed down so the eye can follow.
fn fan_art(e: &Engine, id: &str, pump: bool) -> gtk::DrawingArea {
    let a = gtk::DrawingArea::new();
    a.set_content_width(56);
    a.set_content_height(56);
    let state = e.state.clone();
    let id = id.to_owned();
    let shows = {
        let (state, id) = (state.clone(), id.clone());
        move || {
            let spins = state.lock().unwrap().fans.iter().any(|f| f.id == id && f.rpm > 0);
            if spins { now().to_bits() } else { 0 }
        }
    };
    let spin = Rc::new(Cell::new((0.0f64, now())));
    a.set_draw_func(move |_, cr, w, h| {
        let rpm = state.lock().unwrap().fans.iter().find(|f| f.id == id).map_or(0, |f| f.rpm) as f64;
        let (mut angle, last) = spin.get();
        let t = now();
        // 1500 rpm shows as about one turn a second
        angle += (t - last) * rpm / 1500.0 * std::f64::consts::TAU;
        spin.set((angle % std::f64::consts::TAU, t));

        let (ghost, _) = INK.with(|i| *i.borrow());
        let (accent, fg, faint) = INK2.with(|i| *i.borrow());
        let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
        let r = w.min(h) as f64 / 2.0 - 2.0;
        let set = |c: Rgb, a: f64| {
            let (r, g, b) = c.f();
            cr.set_source_rgba(r, g, b, a);
        };
        // frame
        set(ghost, 1.0);
        cr.set_line_width(1.0);
        if pump {
            cr.arc(cx, cy, r, 0.0, std::f64::consts::TAU);
        } else {
            let k = 8.0;
            cr.new_sub_path();
            cr.arc(cx + r - k, cy - r + k, k, -std::f64::consts::FRAC_PI_2, 0.0);
            cr.arc(cx + r - k, cy + r - k, k, 0.0, std::f64::consts::FRAC_PI_2);
            cr.arc(cx - r + k, cy + r - k, k, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
            cr.arc(cx - r + k, cy - r + k, k, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
            cr.close_path();
        }
        let _ = cr.stroke();
        set(ghost, 0.6);
        cr.arc(cx, cy, r * 0.86, 0.0, std::f64::consts::TAU);
        let _ = cr.stroke();
        // blades
        let blades = if pump { 3 } else { 7 };
        let color = if rpm > 0.0 { accent } else { faint };
        for i in 0..blades {
            let a0 = angle + i as f64 / blades as f64 * std::f64::consts::TAU;
            cr.save().ok();
            cr.translate(cx, cy);
            cr.rotate(a0);
            cr.move_to(r * 0.2, 0.0);
            cr.curve_to(r * 0.45, -r * 0.32, r * 0.78, -r * 0.30, r * 0.8, -r * 0.05);
            cr.curve_to(r * 0.62, r * 0.05, r * 0.42, r * 0.08, r * 0.2, 0.0);
            cr.close_path();
            set(color, if rpm > 0.0 { 0.85 } else { 0.5 });
            let _ = cr.fill();
            cr.restore().ok();
        }
        // hub
        set(fg, 0.9);
        cr.arc(cx, cy, r * 0.2, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    });
    live(&a, shows);
    a
}
