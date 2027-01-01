//! Talking to USB HID devices through /dev/hidraw*, found via sysfs. No hidapi needed.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// One hidraw node, as sysfs describes it.
#[derive(Clone, Debug)]
pub struct Node {
    pub dev: PathBuf,
    pub vid: u16,
    pub pid: u16,
    /// Serial number, or the USB path when there is none. Stable across reboots.
    pub uniq: String,
    pub usage_pages: Vec<u16>,
}

impl Node {
    /// A stable id for config keys: "1b1c:0c10:<serial>".
    pub fn key(&self) -> String {
        format!("{:04x}:{:04x}:{}", self.vid, self.pid, self.uniq)
    }
}

pub fn list() -> Vec<Node> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/sys/class/hidraw") else { return out };
    for entry in dir.flatten() {
        let sys = entry.path();
        let Ok(uevent) = std::fs::read_to_string(sys.join("device/uevent")) else { continue };
        let field = |k: &str| uevent.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("").to_owned();
        // HID_ID=0003:00001B1C:00000C10
        let id = field("HID_ID=");
        let parts: Vec<&str> = id.split(':').collect();
        if parts.len() != 3 {
            continue;
        }
        let (Ok(vid), Ok(pid)) = (u32::from_str_radix(parts[1], 16), u32::from_str_radix(parts[2], 16)) else { continue };
        let desc = std::fs::read(sys.join("device/report_descriptor")).unwrap_or_default();
        let mut uniq = field("HID_UNIQ=");
        if uniq.is_empty() || uniq.chars().all(|c| c == '0') {
            uniq = field("HID_PHYS=");
        }
        out.push(Node {
            dev: PathBuf::from("/dev").join(entry.file_name()),
            vid: vid as u16,
            pid: pid as u16,
            uniq,
            usage_pages: usage_pages(&desc),
        });
    }
    out.sort_by(|a, b| a.dev.cmp(&b.dev));
    out
}

fn usage_pages(mut desc: &[u8]) -> Vec<u16> {
    let mut out = Vec::new();
    while let [item, rest @ ..] = desc {
        // the low two bits say how much data follows; 0xfe is a long item
        let size = match item {
            0xfe => rest.first().map_or(0, |&n| n as usize + 2),
            _ => [0, 1, 2, 4][(item & 3) as usize],
        };
        let Some((data, next)) = rest.split_at_checked(size) else { break };
        match (item, data) {
            (0x05, [p]) => out.push(*p as u16),
            (0x06, [lo, hi]) => out.push(u16::from_le_bytes([*lo, *hi])),
            _ => {}
        }
        desc = next;
    }
    out
}

/// Resets the USB device behind a hidraw node, as if it were unplugged and plugged back in.
/// Wakes controllers whose firmware stopped answering. Needs write access to the device's
/// /dev/bus/usb node, which halo's udev rule gives.
pub fn reset(dev: &Path) -> io::Result<()> {
    let name = dev.file_name().ok_or(io::ErrorKind::NotFound)?;
    let mut sys = std::fs::canonicalize(Path::new("/sys/class/hidraw").join(name).join("device"))?;
    // up from the HID device to the USB device (the directory with busnum/devnum)
    loop {
        if sys.join("busnum").is_file() && sys.join("devnum").is_file() {
            break;
        }
        if !sys.pop() {
            return Err(io::ErrorKind::NotFound.into());
        }
    }
    let num = |f: &str| -> io::Result<u32> {
        std::fs::read_to_string(sys.join(f))?.trim().parse().map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
    };
    let node = format!("/dev/bus/usb/{:03}/{:03}", num("busnum")?, num("devnum")?);
    let file = OpenOptions::new().write(true).open(&node)?;
    // USBDEVFS_RESET = _IO('U', 20)
    // SAFETY: an ioctl without arguments on an open usbfs file
    if unsafe { libc::ioctl(file.as_raw_fd(), 0x5514 as _) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub struct Device {
    file: File,
}

impl Device {
    pub fn open(node: &Node) -> io::Result<Device> {
        let file = OpenOptions::new().read(true).write(true).open(&node.dev)?;
        Ok(Device { file })
    }

    /// Writes one report, padded with zeros to `len`. For devices without report ids the first
    /// byte is 0 and the kernel drops it.
    pub fn write(&mut self, data: &[u8], len: usize) -> io::Result<()> {
        let mut buf = vec![0u8; len.max(data.len())];
        buf[..data.len()].copy_from_slice(data);
        self.file.write_all(&buf)
    }

    /// One input report, or None after `timeout`.
    pub fn read(&mut self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        let mut pfd = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd for the duration of the call
        let n = unsafe { libc::poll(&mut pfd, 1, ms) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n == 0 {
            return Ok(None);
        }
        let mut buf = [0u8; 256];
        let got = self.file.read(&mut buf)?;
        Ok(Some(buf[..got].to_vec()))
    }

    /// Reads until a report matches `want`, giving up after `timeout`.
    pub fn read_until(&mut self, timeout: Duration, want: impl Fn(&[u8]) -> bool) -> io::Result<Option<Vec<u8>>> {
        let end = Instant::now() + timeout;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.read(left)? {
                Some(r) if want(&r) => return Ok(Some(r)),
                Some(_) => continue,
                None => break,
            }
        }
        Ok(None)
    }

    /// Throws away whatever reports are queued.
    pub fn drain(&mut self) {
        while let Ok(Some(_)) = self.read(Duration::ZERO) {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn usage_pages() {
        assert_eq!(super::usage_pages(&[0x06, 0x72, 0xff, 0x09]), [0xff72]);
        // 0x05 as data isn't an item
        assert_eq!(super::usage_pages(&[0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, 0xc0, 0x06, 0x1c, 0xff]), [0x01, 0xff1c]);
        assert!(super::usage_pages(&[]).is_empty());
    }
}
