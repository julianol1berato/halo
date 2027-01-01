//! GDK ends the program on any X error, and drawing with the GPU is one between an NVIDIA driver
//! update and the next reboot. halo starts itself again then, drawing without the GPU.

use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk4::glib;

const RENDERER: &str = "GSK_RENDERER";
const SOFTWARE: &str = "cairo";

static WINDOW_OPENED: AtomicBool = AtomicBool::new(false);

pub fn window_opened() {
    WINDOW_OPENED.store(true, Ordering::Relaxed);
}

/// Call before GTK starts.
pub fn watch() {
    // a restart through /proc/self/exe would leave it called "exe"
    // SAFETY: a valid C string
    unsafe { libc::prctl(libc::PR_SET_NAME, c"halo".as_ptr()) };
    glib::log_set_writer_func(|level, fields| {
        let field = |key: &str| fields.iter().find(|f| f.key() == key).and_then(|f| f.value_str()).unwrap_or("");
        if is_x_error(field("GLIB_DOMAIN"), field("MESSAGE")) && std::env::var_os(RENDERER).is_none_or(|r| r != SOFTWARE) {
            eprintln!("halo: the graphics driver failed; starting again without it");
            let e = restart();
            eprintln!("halo: couldn't start again: {e}");
        }
        glib::log_writer_default(level, fields)
    });
}

/// The message is translated, but the variable's name isn't.
fn is_x_error(domain: &str, message: &str) -> bool {
    domain == "Gdk" && message.contains("GDK_SYNCHRONIZE")
}

fn restart() -> std::io::Error {
    let mut args = std::env::args_os();
    // still works when an update replaced the file
    let mut cmd = Command::new("/proc/self/exe");
    cmd.arg0(args.next().unwrap_or_else(|| "halo".into())).env(RENDERER, SOFTWARE);
    // `--background` would leave out the window that was asked for
    if !WINDOW_OPENED.load(Ordering::Relaxed) {
        cmd.args(args);
    }
    cmd.exec()
}

#[cfg(test)]
mod tests {
    #[test]
    fn knows_an_x_error() {
        let text = "The program 'halo' received an X Window System error.\n run it with the GDK_SYNCHRONIZE environment\n variable";
        assert!(super::is_x_error("Gdk", text));
        assert!(!super::is_x_error("Gtk", text));
        assert!(!super::is_x_error("Gdk", "something else"));
    }
}
