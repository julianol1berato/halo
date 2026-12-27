//! Are the monitors asleep? DPMS on X11 (NVIDIA's sysfs is wrong there), sysfs on Wayland.

use std::ffi::{CStr, c_char, c_int, c_void};

type Display = *mut c_void;

struct X11 {
    display: Display,
    info: unsafe extern "C" fn(Display, *mut u16, *mut u8) -> c_int,
}

enum Source {
    X11(X11),
    Sysfs,
    None,
}

pub struct Screens {
    source: Source,
    /// Some drivers always say off, so wait until they have said on once.
    seen_on: bool,
}

impl Screens {
    pub fn new() -> Screens {
        let source = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            Source::Sysfs
        } else {
            X11::open().map_or(Source::None, Source::X11)
        };
        Screens { source, seen_on: false }
    }

    pub fn asleep(&mut self) -> bool {
        let on = match &self.source {
            Source::X11(x) => x.on(),
            Source::Sysfs => sysfs_on(&connectors()),
            Source::None => None,
        };
        self.update(on)
    }

    fn update(&mut self, on: Option<bool>) -> bool {
        self.seen_on |= on == Some(true);
        self.seen_on && on == Some(false)
    }
}

impl X11 {
    fn open() -> Option<X11> {
        unsafe fn sym(lib: &CStr, name: &CStr) -> Option<*mut c_void> {
            // SAFETY: both are valid C strings; the libraries are never closed
            let p = unsafe {
                let h = libc::dlopen(lib.as_ptr(), libc::RTLD_NOW);
                if h.is_null() {
                    return None;
                }
                libc::dlsym(h, name.as_ptr())
            };
            (!p.is_null()).then_some(p)
        }
        // SAFETY: the signatures are the ones in Xlib.h and extensions/dpms.h
        unsafe {
            let open: unsafe extern "C" fn(*const c_char) -> Display = std::mem::transmute(sym(c"libX11.so.6", c"XOpenDisplay")?);
            let query: unsafe extern "C" fn(Display, *mut c_int, *mut c_int) -> c_int = std::mem::transmute(sym(c"libXext.so.6", c"DPMSQueryExtension")?);
            let info = std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Display, *mut u16, *mut u8) -> c_int>(sym(c"libXext.so.6", c"DPMSInfo")?);
            let display = open(std::ptr::null());
            if display.is_null() {
                return None;
            }
            let (mut a, mut b) = (0, 0);
            (query(display, &mut a, &mut b) != 0).then_some(X11 { display, info })
        }
    }

    fn on(&self) -> Option<bool> {
        let (mut level, mut enabled) = (0u16, 0u8);
        // SAFETY: the display is open and only used from this thread
        let ok = unsafe { (self.info)(self.display, &mut level, &mut enabled) } != 0;
        ok.then_some(level == 0)
    }
}

fn connectors() -> Vec<String> {
    let Ok(dir) = std::fs::read_dir("/sys/class/drm") else { return Vec::new() };
    let read = |p: std::path::PathBuf| std::fs::read_to_string(p).unwrap_or_default().trim().to_owned();
    dir.flatten().map(|e| e.path()).filter(|p| read(p.join("status")) == "connected").map(|p| read(p.join("dpms"))).collect()
}

fn sysfs_on(dpms: &[String]) -> Option<bool> {
    (!dpms.is_empty()).then(|| dpms.iter().any(|s| s == "On"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asleep_only_after_awake() {
        let mut s = Screens { source: Source::None, seen_on: false };
        assert!(!s.update(Some(false)));
        assert!(!s.update(Some(true)));
        assert!(s.update(Some(false)));
        assert!(!s.update(None));
        assert!(!s.update(Some(true)));
    }

    #[test]
    fn one_monitor_on_is_awake() {
        let v = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(sysfs_on(&v(&["Off", "On"])), Some(true));
        assert_eq!(sysfs_on(&v(&["Off", "Off"])), Some(false));
        assert_eq!(sysfs_on(&[]), None);
    }
}
