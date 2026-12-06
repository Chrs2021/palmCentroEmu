//! The real-time clock. Unlike uARM's, which counts a second per 64M instructions and raises
//! the alarm every second, this one follows the host's wall clock and fires the alarm when the
//! counter reaches RTAR, so a guest that sleeps until a time wakes at that time. It starts at the
//! host's local time in Palm OS's own count, seconds since 1904-01-01: the 755p's DAL reads
//! RCNR that way, and resets a counter it finds too small to 1 January 2006.

use super::ic::{self, Ic};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Rtc {
    /// RCNR = host (Unix) seconds at start + offset + guest seconds since (so sleep and a
    /// headless run keep guest time)
    offset: i64,
    start: i64,
    /// guest hundredths of a second since start
    guest_cs: u64,
    /// uARM-compatible: a counter of its own, one second per 64M instructions
    pub counter: Option<u32>,
    last_seen: u32,
    rtar: u32,
    rttr: u32,
    rtsr: u32,
    /// the PXA27x stopwatch: hundredths counted while SWCE is set, and its two alarms
    swcr: u32,
    swar: [u32; 2],
    /// periodic interrupt registers, kept as written
    picr: u32,
    piar: u32,
}

/// RTSR: the alarm status bits (written 1 to clear) and the stopwatch's
const RTSR_STATUS: u32 = 0x2553;
const RTSR_ALARMS: u32 = 0x2551; // AL, RDAL1, RDAL2, SWAL1, SWAL2, PIAL
const SWAL1: u32 = 0x100;
const SWALE1: u32 = 0x200;
const SWAL2: u32 = 0x400;
const SWALE2: u32 = 0x800;
const SWCE: u32 = 0x1000;

/// A stopwatch count of hundredths as SWCR lays it out: hours, minutes, seconds, hundredths.
fn sw_format(n: u32) -> u32 {
    let (cc, s, m, h) = (n % 100, n / 100 % 60, n / 6000 % 60, n / 360000 % 24);
    h << 19 | m << 13 | s << 7 | cc
}

fn sw_count(v: u32) -> u32 {
    (v >> 19 & 0x1f) * 360000 + (v >> 13 & 0x3f) * 6000 + (v >> 7 & 0x3f) * 100 + (v & 0x7f)
}

/// Seconds from 1904-01-01 (Palm OS's epoch) to 1970-01-01.
const PALM_EPOCH: i64 = 2_082_844_800;

/// The host's offset from UTC now, in seconds (PALM_TZ_OFFSET=secs overrides it).
pub(crate) fn local_offset() -> i64 {
    if let Some(v) = std::env::var("PALM_TZ_OFFSET").ok().and_then(|v| v.parse().ok()) {
        return v;
    }
    host_tz_offset(host_secs())
}

#[cfg(unix)]
fn host_tz_offset(now: i64) -> i64 {
    // struct tm as macOS and glibc lay it out, up to tm_gmtoff
    #[repr(C)]
    struct Tm {
        ints: [i32; 9],
        gmtoff: std::os::raw::c_long,
        zone: *const std::os::raw::c_char,
    }
    extern "C" {
        fn localtime_r(t: *const i64, tm: *mut Tm) -> *mut Tm;
    }
    let mut tm = Tm { ints: [0; 9], gmtoff: 0, zone: std::ptr::null() };
    // SAFETY: localtime_r only writes the struct we pass, which outlives the call
    let ok = unsafe { !localtime_r(&now, &mut tm).is_null() };
    if ok { tm.gmtoff as i64 } else { 0 }
}

#[cfg(not(unix))]
fn host_tz_offset(_now: i64) -> i64 {
    0
}

fn host_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl Rtc {
    pub fn new() -> Rtc {
        // PALM_RTC_START=secs: the counter's value at start, in Palm OS seconds (for tests)
        let offset = match std::env::var("PALM_RTC_START").ok().and_then(|v| v.parse::<i64>().ok()) {
            Some(start) => start - host_secs(),
            None => PALM_EPOCH + local_offset(),
        };
        Rtc { offset, start: host_secs(), guest_cs: 0, counter: None, last_seen: 0, rtar: 0, rttr: 0x7FFF, rtsr: 0, swcr: 0, swar: [0; 2], picr: 0, piar: 0 }
    }

    pub fn rcnr(&self) -> u32 {
        match self.counter {
            Some(c) => c,
            None => (self.start + self.offset + (self.guest_cs / 100) as i64) as u32,
        }
    }

    /// Set the counter, as the guest's clock would after being set.
    pub fn set_rcnr(&mut self, v: u32) {
        if let Some(c) = self.counter.as_mut() {
            *c = v;
        } else {
            self.offset = v as i64 - self.start - (self.guest_cs / 100) as i64;
        }
    }

    /// uARM's pxaRtcUpdate: one second per call; alarm and HZ flags on every new second.
    pub fn uarm_tick(&mut self, ic: &mut Ic) {
        if let Some(c) = self.counter.as_mut() {
            *c = c.wrapping_add(1);
        }
        self.update_uarm(ic);
    }

    fn update_uarm(&mut self, ic: &mut Ic) {
        let now = self.rcnr();
        if self.last_seen != now {
            if self.rtsr & 4 != 0 {
                self.rtsr |= 1;
            }
            if self.rtsr & 8 != 0 {
                self.rtsr |= 2;
            }
            self.last_seen = now;
        }
        ic.set(ic::I_RTC_ALM, self.rtsr & 1 != 0);
        ic.set(ic::I_RTC_HZ, self.rtsr & 2 != 0);
    }

    pub fn update(&mut self, ic: &mut Ic) {
        if self.counter.is_some() {
            return self.update_uarm(ic);
        }
        let now = self.rcnr();
        if now != self.last_seen {
            if self.rtsr & 0x4 != 0 && now == self.rtar {
                self.rtsr |= 1;
            }
            if self.rtsr & 0x8 != 0 {
                self.rtsr |= 2;
            }
            self.last_seen = now;
        }
        ic.set(ic::I_RTC_ALM, self.rtsr & RTSR_ALARMS != 0);
        ic.set(ic::I_RTC_HZ, self.rtsr & 2 != 0);
    }

    /// A hundredth of a second of guest time: the stopwatch counts and checks its alarms.
    pub fn tick_hundredth(&mut self, ic: &mut Ic) {
        self.guest_cs += 1;
        if self.rtsr & SWCE == 0 {
            return;
        }
        self.swcr = (self.swcr + 1) % (24 * 360000);
        let f = sw_format(self.swcr);
        if self.rtsr & SWALE1 != 0 && f == self.swar[0] {
            self.rtsr |= SWAL1;
        }
        if self.rtsr & SWALE2 != 0 && f == self.swar[1] {
            self.rtsr |= SWAL2;
        }
        ic.set(ic::I_RTC_ALM, self.rtsr & RTSR_ALARMS != 0);
    }

    /// Registers for a sleep log.
    pub fn describe(&self) -> String {
        format!("rcnr {:08x} rtar {:08x} rtsr {:08x} swcr {:08x} swar {:08x}/{:08x} picr {:08x} piar {:08x}", self.rcnr(), self.rtar, self.rtsr, sw_format(self.swcr), self.swar[0], self.swar[1], self.picr, self.piar)
    }

    /// In sleep: the counter has reached RTAR. The Centro's DAL sleeps with RTAR a couple of
    /// seconds ahead and PWER's RTC bit set but ALE clear, and expects to wake then.
    pub fn rtar_reached(&mut self, ic: &mut Ic) -> bool {
        self.update(ic);
        self.rtar != 0 && self.rcnr() == self.rtar
    }

    /// An alarm is pending (what wakes the chip when PWER enables the RTC).
    pub fn alarm_pending(&self) -> bool {
        self.rtsr & RTSR_ALARMS != 0
    }

    pub fn read(&self, off: u32) -> u32 {
        match off >> 2 {
            0 => self.rcnr(),
            1 => self.rtar,
            2 => self.rtsr,
            3 => self.rttr,
            10 => sw_format(self.swcr),
            11 => self.swar[0],
            12 => self.swar[1],
            13 => self.picr,
            14 => self.piar,
            _ => 0,
        }
    }

    pub fn write(&mut self, ic: &mut Ic, off: u32, val: u32) {
        match off >> 2 {
            0 => {
                self.set_rcnr(val);
                if self.counter.is_none() {
                    self.last_seen = val;
                }
            }
            1 => {
                self.rtar = val;
                self.update(ic);
            }
            2 => {
                let status = if self.counter.is_some() { 3 } else { RTSR_STATUS };
                self.rtsr = (val & !status) | ((self.rtsr & !val) & status);
                self.update(ic);
            }
            3 => {
                if self.rttr & 0x8000_0000 == 0 {
                    self.rttr = val;
                }
            }
            10 => self.swcr = sw_count(val),
            11 => self.swar[0] = val,
            12 => self.swar[1] = val,
            13 => self.picr = val,
            14 => self.piar = val,
            _ => {}
        }
    }
}

impl Default for Rtc {
    fn default() -> Self {
        Self::new()
    }
}
