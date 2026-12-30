//! Notices when the PC wakes from a suspend, as devices may have forgotten their colors.

use std::time::{Duration, Instant};

/// Devices need a moment after waking before they take colors.
const SETTLE: Duration = Duration::from_secs(10);

pub struct Wake {
    suspended: Duration,
    due: Option<Instant>,
}

impl Wake {
    pub fn new() -> Wake {
        Wake { suspended: suspended(), due: None }
    }

    pub fn woke(&mut self) -> bool {
        self.step(suspended(), Instant::now())
    }

    pub fn settling(&self) -> bool {
        self.due.is_some()
    }

    fn step(&mut self, suspended: Duration, now: Instant) -> bool {
        // the two clocks are read one after the other, so tiny differences mean nothing
        if suspended.saturating_sub(self.suspended) > Duration::from_millis(500) {
            self.suspended = suspended;
            self.due = Some(now + SETTLE);
        }
        self.due.take_if(|due| now >= *due).is_some()
    }
}

/// Only BOOTTIME keeps counting in a suspend.
fn suspended() -> Duration {
    let now = |clock| {
        let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `t` is a valid timespec to write to
        unsafe { libc::clock_gettime(clock, &mut t) };
        Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    };
    let awake = now(libc::CLOCK_MONOTONIC);
    now(libc::CLOCK_BOOTTIME).saturating_sub(awake)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn once_after_each_suspend() {
        let s = Duration::from_secs;
        let t = Instant::now();
        let mut w = Wake { suspended: s(100), due: None };
        assert!(!w.step(s(100) + Duration::from_micros(50), t));
        assert!(!w.step(s(110), t));
        assert!(w.settling());
        assert!(!w.step(s(110), t + s(9)));
        assert!(w.step(s(110), t + SETTLE));
        assert!(!w.settling());
        assert!(!w.step(s(110), t + s(60)));
        assert!(!w.step(s(120), t + s(61)));
        assert!(w.step(s(120), t + s(61) + SETTLE));
    }

    #[test]
    fn quiet_while_awake() {
        let mut w = Wake::new();
        std::thread::sleep(Duration::from_millis(20));
        assert!(!w.woke());
        assert!(w.due.is_none());
    }
}
