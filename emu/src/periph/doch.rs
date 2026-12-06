//! M-Systems (SanDisk) mDOC H3, the Centro's storage, as its TrueFFS 7.1 driver ("TFFS", the
//! DOCH layer) sees it on chip select 0. Nothing public documents the part: this follows the
//! driver's own accesses. An 8 KB window, 16-bit registers:
//!
//! * 0x0000-0x07FF: the IPL, the 2 KB boot block mapped at the reset vector (here it shows
//!   the flash image's bytes, whose header at 0x58 carries the board ID);
//! * 0x0800-0x081F: an ATA task file, register n at 0x0800 + 2n (data, error/feature, sector
//!   count, LBA low/mid/high, device, status/command), and device control / alternate
//!   status at 0x081C;
//! * 0x1000-0x13FF: the data window, a sector at a time (read and written in order);
//! * 0x1400 up: configuration registers. TFFS wants a chip ID at 0x1400 of 0x4833-0x4835 and
//!   its complement at 0x1422.
//!
//! Commands are logged (PALM_DOCH_LOG=1) while the model grows. The device is as the factory
//! leaves it: TrueFFS-formatted (disk user attributes carry "Migration1") with two partitions;
//! the Centro then lays its own FAT volume out on the first boot. Sectors are kept per
//! partition (the feature register of 0x82/0x83) and saved to PALM_DOCH=file.

use std::collections::HashMap;

const ST_ERR: u16 = 0x01;
const ST_DRQ: u16 = 0x08;
const ST_DSC: u16 = 0x10;
const ST_DRDY: u16 = 0x40;

/// 128 MB of 512-byte sectors
const SECTORS: u32 = 128 << 11;

/// Partition sizes in sectors: a small first one (4 MB; binary/IPL), the rest for the volume
/// the Centro formats as FAT.
fn part_sectors(part: u32) -> u32 {
    match part {
        0 => 0x2000,
        1 => SECTORS - 0x2000,
        _ => 0,
    }
}

pub struct Doch {
    ipl: Vec<u8>,
    cfg: HashMap<u32, u16>,
    /// task file: feature, count, lba low/mid/high, device
    feature: u16,
    count: u16,
    lba: [u16; 3],
    device: u16,
    error: u16,
    status: u16,
    devctl: u16,
    /// data waiting for the host to read, or being written by it
    buf: Vec<u16>,
    pos: usize,
    writing: Option<u8>,
    out_key: (u8, u8, u8),
    /// what data-out commands stored, by (command, feature, LBA low)
    blobs: HashMap<(u8, u8, u8), Vec<u8>>,
    /// partition sectors: (partition, LBA) -> 512 bytes
    sectors: HashMap<(u8, u32), Vec<u8>>,
    /// where a write lands: (partition, first LBA)
    out_at: (u8, u32),
    file: Option<std::path::PathBuf>,
    dirty: bool,
    log: bool,
}

#[derive(PartialEq)]
enum Dir {
    In,
    Out,
    Ctrl,
    Unknown,
}

/// Which way a command moves data, as TFFS's command executor routes them (to io_input,
/// io_output or io_ctrl).
fn direction(cmd: u8, f: u8) -> Dir {
    use Dir::*;
    match (cmd, f) {
        (0x82 | 0x8a | 0x8c, _) => In,
        (0x83 | 0x84 | 0x8d, _) => Out,
        (0x86 | 0x88 | 0x8b, _) => Ctrl,
        (0xfa, 0x00 | 0x70) => In,
        (0xfa, 0x18 | 0x71 | 0xb4 | 0xb8) => Out,
        (0xfa, 0x11 | 0xb0) => Ctrl,
        (0xfb, 0x33 | 0x34) => In,
        (0xfb, 0x30 | 0x32) => Out,
        (0xfb, 0x31) => Ctrl,
        (0xfc, 0x00 | 0x01 | 0x70 | 0x72) => In,
        (0xfc, 0x71 | 0x73) => Out,
        (0xfc, 0x10 | 0x20 | 0x30 | 0x40 | 0x41 | 0x60 | 0x61 | 0x7c | 0x7f | 0x80 | 0x8e | 0x8f) => Ctrl,
        (0xfd, 0x00 | 0x01 | 0x10) => In,
        (0xfd, 0x02 | 0x40 | 0x48 | 0x50 | 0x51) => Ctrl,
        _ => Unknown,
    }
}

/// The data-out command whose data a data-in command reads back, if any.
fn get_pair(k: (u8, u8, u8)) -> Option<(u8, u8, u8)> {
    match (k.0, k.1) {
        (0xfc, 0x70) => Some((0xfc, 0x71, 0)), // disk user attributes
        (0xfc, 0x72) => Some((0xfc, 0x73, 0)), // configuration data
        (0xfa, 0x70) => Some((0xfa, 0x71, k.2)), // partition user attributes
        _ => None,
    }
}

impl Doch {
    pub fn new(ipl: &[u8]) -> Doch {
        let mut cfg = HashMap::new();
        cfg.insert(0x1400, 0x4833);
        cfg.insert(0x1422, !0x4833u16);
        Doch {
            ipl: ipl.to_vec(),
            cfg,
            feature: 0,
            count: 0,
            lba: [0; 3],
            device: 0,
            error: 0,
            status: ST_DRDY | ST_DSC,
            devctl: 0,
            buf: Vec::new(),
            pos: 0,
            writing: None,
            out_key: (0, 0, 0),
            blobs: {
                // disk user attributes: TFFS mounts a device whose attributes carry
                // "Migration1" at 0x56 (TrueFFS 7.1's format mark)
                let mut b = HashMap::new();
                if std::env::var_os("PALM_DOCH_BLANK").is_none() {
                    let mut a = vec![0u8; 512];
                    a[0x56..0x60].copy_from_slice(b"Migration1");
                    b.insert((0xfc, 0x71, 0), a);
                }
                b
            },
            sectors: HashMap::new(),
            out_at: (0, 0),
            file: std::env::var_os("PALM_DOCH").map(std::path::PathBuf::from),
            dirty: false,
            log: std::env::var_os("PALM_DOCH_LOG").is_some(),
        }
        .loaded()
    }

    /// The saved image: "DOCH1", then records of (kind u8: 0 sector / 1 blob, three key bytes,
    /// u32 LBA, u32 length, data).
    fn loaded(mut self) -> Doch {
        let Some(f) = self.file.as_ref() else { return self };
        let Ok(d) = std::fs::read(f) else { return self };
        if !d.starts_with(b"DOCH1") {
            return self;
        }
        let mut o = 5;
        while o + 12 <= d.len() {
            let (kind, k) = (d[o], [d[o + 1], d[o + 2], d[o + 3]]);
            let lba = u32::from_le_bytes(d[o + 4..o + 8].try_into().unwrap());
            let n = u32::from_le_bytes(d[o + 8..o + 12].try_into().unwrap()) as usize;
            let data = d[o + 12..(o + 12 + n).min(d.len())].to_vec();
            o += 12 + n;
            if kind == 0 {
                self.sectors.insert((k[0], lba), data);
            } else {
                self.blobs.insert((k[0], k[1], k[2]), data);
            }
        }
        self
    }

    pub fn save(&mut self) {
        let Some(f) = self.file.clone() else { return };
        if !self.dirty {
            return;
        }
        let mut out = b"DOCH1".to_vec();
        let mut push = |kind: u8, k: [u8; 3], lba: u32, data: &[u8]| {
            out.push(kind);
            out.extend_from_slice(&k);
            out.extend_from_slice(&lba.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
        };
        let mut keys: Vec<_> = self.sectors.keys().copied().collect();
        keys.sort();
        for (p, l) in keys {
            push(0, [p, 0, 0], l, &self.sectors[&(p, l)]);
        }
        for (k, v) in &self.blobs {
            push(1, [k.0, k.1, k.2], 0, v);
        }
        if std::fs::write(&f, out).is_err() {
            eprintln!("doch: cannot write {}", f.display());
        }
        self.dirty = false;
    }

    fn cur_lba(&self) -> u32 {
        (self.lba[0] as u32 & 0xff) | (self.lba[1] as u32 & 0xff) << 8 | (self.lba[2] as u32 & 0xff) << 16 | (self.device as u32 & 0xf) << 24
    }

    fn dev1(&self) -> bool {
        self.device & 0x10 != 0
    }

    pub fn read(&mut self, off: u32, size: u32) -> u32 {
        let v = self.read16(off & !1);
        let v = if off & 1 != 0 { v >> 8 } else { v } as u32;
        if size == 4 {
            v | (self.read16((off & !1) + 2) as u32) << 16
        } else if size == 1 {
            v & 0xff
        } else {
            v
        }
    }

    fn read16(&mut self, off: u32) -> u16 {
        let v = match off {
            0..=0x7ff => u16::from_le_bytes([self.ipl[off as usize], self.ipl[off as usize + 1]]),
            0x800 | 0x1000..=0x13ff => self.data_in(),
            0x802 => self.error,
            0x804 => self.count,
            0x806 | 0x808 | 0x80a => self.lba[((off - 0x806) / 2) as usize],
            0x80c => self.device,
            0x80e | 0x81c => {
                if self.dev1() {
                    0 // no second device
                } else {
                    self.status
                }
            }
            _ => {
                if self.log && !(0x1400..0x1480).contains(&off) {
                    eprintln!("doch: read {off:04x} (unmodelled)");
                }
                self.cfg.get(&off).copied().unwrap_or(0)
            }
        };
        if self.log && (0x800..0x820).contains(&off) && off != 0x800 && off != 0x80e && off != 0x81c {
            eprintln!("doch: read {off:04x} -> {v:04x}");
        }
        v
    }

    pub fn write(&mut self, off: u32, size: u32, val: u32) {
        let off = off & !1;
        self.write16(off, val as u16);
        if size == 4 {
            self.write16(off + 2, (val >> 16) as u16);
        }
    }

    fn write16(&mut self, off: u32, v: u16) {
        match off {
            0x800 | 0x1000..=0x13ff => self.data_out(v),
            0x802 => self.feature = v,
            0x804 => self.count = v,
            0x806 | 0x808 | 0x80a => self.lba[((off - 0x806) / 2) as usize] = v,
            0x80c => self.device = v,
            0x80e => {
                if !self.dev1() {
                    self.command(v as u8)
                }
            }
            0x81c => {
                if v & 4 != 0 && self.devctl & 4 == 0 && self.log {
                    eprintln!("doch: soft reset");
                }
                if v & 4 != 0 {
                    self.status = ST_DRDY | ST_DSC;
                    self.error = 1; // diagnostic: no error
                    self.buf.clear();
                }
                self.devctl = v;
            }
            0..=0x7ff => {}
            _ => {
                if self.log {
                    eprintln!("doch: cfg {off:04x} <- {v:04x}");
                }
                if off != 0x1400 && off != 0x1422 {
                    self.cfg.insert(off, v);
                }
            }
        }
    }

    fn data_in(&mut self) -> u16 {
        if self.log && self.pos == 0 && !self.buf.is_empty() {
            eprintln!("doch: host reads {} bytes", 2 * self.buf.len());
        }
        if self.pos < self.buf.len() {
            let v = self.buf[self.pos];
            self.pos += 1;
            if self.pos == self.buf.len() {
                self.status &= !ST_DRQ;
            }
            v
        } else {
            0
        }
    }

    fn data_out(&mut self, v: u16) {
        if self.writing.is_some() && self.pos < self.buf.len() {
            self.buf[self.pos] = v;
            self.pos += 1;
            if self.pos == self.buf.len() {
                self.status &= !ST_DRQ;
                self.writing = None;
                self.data_done();
            }
        }
    }

    fn command(&mut self, cmd: u8) {
        if self.log {
            eprintln!(
                "doch: cmd {cmd:02x} feature {:04x} count {:04x} lba {:04x} {:04x} {:04x} device {:04x}",
                self.feature, self.count, self.lba[0], self.lba[1], self.lba[2], self.device
            );
        }
        self.error = 0;
        self.buf.clear();
        self.pos = 0;
        self.writing = None;
        match (cmd, self.feature & 0xff) {
            // vendor "identify DiskOnChip device": TFFS checks halfword 2 = 0, word 0x80
            // nonzero and word 0x84 = 0x1F2E3D4C, and keeps word 4's low bits and 0x7C
            (0xfc, 0x00) => {
                let mut b = [0u8; 512];
                b[0x04..0x08].copy_from_slice(&0x0000_0200u32.to_le_bytes());
                // +0x7C: the number of partitions (TFFS asks for each one's info)
                let parts = std::env::var("PALM_DOCH_PARTS").ok().and_then(|v| v.parse::<u16>().ok()).unwrap_or(2);
                b[0x7c..0x7e].copy_from_slice(&parts.to_le_bytes());
                b[0x80..0x84].copy_from_slice(&SECTORS.to_le_bytes());
                b[0x84..0x88].copy_from_slice(&0x1F2E_3D4Cu32.to_le_bytes());
                self.data_ready(&b);
            }
            // ATA IDENTIFY DEVICE
            (0xec, _) => {
                let mut w = [0u16; 256];
                w[0] = 0x0040; // fixed device
                w[1] = 1024;
                w[3] = 16;
                w[6] = 63;
                for (i, c) in b"mDOC H3 (palm-emu)                      ".chunks(2).take(20).enumerate() {
                    w[27 + i] = (c[0] as u16) << 8 | c[1] as u16;
                }
                w[49] = 0x0200; // LBA
                w[60] = SECTORS as u16;
                w[61] = (SECTORS >> 16) as u16;
                let b: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
                self.data_ready(&b);
            }
            // partition info: the count register names the partition; TFFS takes the size in
            // sectors from +0x10 (TFFSSectorsInVolume)
            (0xfa, 0x00) => {
                let part = (self.count & 0xff) as u32;
                let mut b = vec![0u8; 512];
                b[0x10..0x14].copy_from_slice(&part_sectors(part).to_le_bytes());
                self.data_ready(&b);
            }
            // read sectors from a partition (the feature register names it)
            (0x82, part) => {
                let (n, lba) = (self.sectors(cmd), self.cur_lba());
                let mut b = Vec::with_capacity(512 * n);
                for i in 0..n as u32 {
                    match self.sectors.get(&(part as u8, lba + i)) {
                        Some(s) => b.extend_from_slice(s),
                        None => b.extend_from_slice(&[0u8; 512]),
                    }
                }
                self.data_ready(&b);
            }
            _ => match direction(cmd, self.feature as u8) {
                Dir::Ctrl => self.status = ST_DRDY | ST_DSC,
                Dir::In => {
                    let n = self.sectors(cmd);
                    let key = (cmd, self.feature as u8, self.lba[0] as u8);
                    let mut b = match get_pair(key).and_then(|k| self.blobs.get(&k)) {
                        Some(v) => v.clone(),
                        None => Vec::new(),
                    };
                    b.resize(512 * n, 0);
                    self.data_ready(&b);
                }
                Dir::Out => {
                    let n = self.sectors(cmd);
                    self.buf = vec![0; 256 * n];
                    self.pos = 0;
                    self.writing = Some(cmd);
                    self.out_key = (cmd, self.feature as u8, self.lba[0] as u8);
                    self.out_at = (self.feature as u8, self.cur_lba());
                    self.status = ST_DRDY | ST_DSC | ST_DRQ;
                }
                Dir::Unknown => {
                    if self.log {
                        eprintln!("doch: unknown command, aborted");
                    }
                    self.error = 0x04;
                    self.status = ST_DRDY | ST_DSC | ST_ERR;
                }
            },
        }
    }

    /// Sectors a data command moves: the sector count for the standard reads and writes (0 is
    /// 256), one for the vendor commands (TFFS passes one sector to all of them).
    fn sectors(&self, cmd: u8) -> usize {
        match cmd {
            0x82..=0x8d => {
                let c = (self.count & 0xff) as usize;
                if c == 0 {
                    256
                } else {
                    c
                }
            }
            _ => 1,
        }
    }

    /// A data-out command has all its data.
    fn data_done(&mut self) {
        let b: Vec<u8> = self.buf.iter().flat_map(|w| w.to_le_bytes()).collect();
        if self.log {
            let n = b.len().min(64);
            let hex: Vec<String> = b[..n].iter().map(|x| format!("{x:02x}")).collect();
            eprintln!("doch: data for {:02x}/{:02x}: {}", self.out_key.0, self.out_key.1, hex.join(""));
        }
        self.dirty = true;
        if matches!(self.out_key.0, 0x83 | 0x84) {
            // sector writes
            let (part, lba) = self.out_at;
            for (i, s) in b.chunks(512).enumerate() {
                self.sectors.insert((part, lba + i as u32), s.to_vec());
            }
            return;
        }
        self.blobs.insert(self.out_key, b);
    }

    /// A data-in command's result: the host reads it from the data register.
    fn data_ready(&mut self, b: &[u8]) {
        self.buf = b.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        self.pos = 0;
        self.status = ST_DRDY | ST_DSC | ST_DRQ;
    }
}
