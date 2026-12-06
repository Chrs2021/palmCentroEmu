//! The PXA27x MMC/SD controller and an SD card behind it. Ported from uARM's pxa_MMC.c and vSD.c
//! ("not and will never be a full SD card emulator"): commands answer at once, the card is never
//! busy, data moves a byte per FIFO access, 512-byte blocks only. The card's sectors live in a
//! host file (a raw image, as `dd` would take off a real card).

use super::dma::DmaReq;
use super::ic::{Ic, I_MMC};
use std::fs::File;

pub const CMR_MMC_RX: usize = 21;
pub const CMR_MMC_TX: usize = 22;

fn log_on() -> bool {
    std::env::var_os("PALM_SD_LOG").is_some()
}

// ---------------------------------------------------------------- the card

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Idle,
    Ready,
    Ident,
    Stby,
    Tran,
    Data,
    Rcv,
    #[allow(dead_code)]
    Prg,
    #[allow(dead_code)]
    Dis,
}

#[derive(PartialEq, Debug)]
pub enum Reply {
    None,
    R48,
    R48Busy,
    R136,
}

#[derive(PartialEq, Debug)]
pub enum DataReply {
    Ok,
    WrongBlockSize,
    WrongState,
    BackingStore,
}

enum Reject {
    InvalidInCurrentState,
    UnacceptableParam,
    UnknownCommand,
}

/// An SD card on a raw image file. Over 2 GB it reports itself as SDHC.
pub struct SdCard {
    file: File,
    n_sec: u32,
    state: State,
    rca: u16,
    hc: bool,
    acmd_shift: bool,
    report_acmd_next: bool,
    init_wait_left: u8,
    prev_acmd41: u32,
    cur_buf: [u8; 64],
    cur_sec: u32,
    cur_len: usize,
    buf_is_data: bool,
    continuous: bool,
    have_expected: bool,
    expected: u32,
}

impl SdCard {
    pub fn open(path: &str) -> std::io::Result<SdCard> {
        let file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        let n_sec = (file.metadata()?.len() / 512) as u32;
        let mut c = SdCard {
            file,
            n_sec,
            state: State::Idle,
            rca: 0,
            hc: n_sec > 4_194_304,
            acmd_shift: false,
            report_acmd_next: false,
            init_wait_left: 0,
            prev_acmd41: 0,
            cur_buf: [0; 64],
            cur_sec: 0,
            cur_len: 0,
            buf_is_data: false,
            continuous: false,
            have_expected: false,
            expected: 0,
        };
        c.reset();
        Ok(c)
    }

    pub fn sectors(&self) -> u32 {
        self.n_sec
    }

    fn reset(&mut self) {
        self.acmd_shift = false;
        self.rca = 0;
        self.report_acmd_next = false;
        self.state = State::Idle;
        self.prev_acmd41 = 0;
        self.init_wait_left = 20;
    }

    fn r1(&mut self, bic: u32, orr: u32) -> u32 {
        let mut r1 = 0x0100 | (self.state as u32) << 9;
        if self.acmd_shift || self.report_acmd_next {
            r1 |= 1 << 5;
        }
        self.report_acmd_next = false;
        (r1 & !bic) | orr
    }

    fn r1_reply(&mut self, cmd: u8, reply: &mut [u8; 17], bic: u32, orr: u32) -> Reply {
        let r1 = self.r1(bic, orr);
        reply[0] = cmd;
        reply[1..5].copy_from_slice(&r1.to_be_bytes());
        Reply::R48
    }

    fn r6_reply(&mut self, cmd: u8, reply: &mut [u8; 17]) -> Reply {
        let r1 = self.r1(0, 0);
        reply[0] = cmd;
        reply[1] = (self.rca >> 8) as u8;
        reply[2] = self.rca as u8;
        reply[3] = ((((r1 >> 22) & 3) << 6) | (((r1 >> 19) & 1) << 5) | ((r1 >> 8) & 0x1f)) as u8;
        reply[4] = r1 as u8;
        Reply::R48
    }

    fn reject(&mut self, cmd: u8, param: u32, reply: &mut [u8; 17], why: Reject, acmd: bool) -> Reply {
        if log_on() {
            eprintln!("sd: rejecting {}CMD{cmd}(0x{param:08x}) in {:?}", if acmd { "A" } else { "" }, self.state);
        }
        let orr = match why {
            Reject::InvalidInCurrentState => 1 << 22,
            Reject::UnacceptableParam => 1 << 31,
            Reject::UnknownCommand => return Reply::None,
        };
        self.r1_reply(cmd, reply, 0, orr)
    }

    fn csd_v1(&self, r: &mut [u8]) {
        let (mut n, mut shift, sector_size) = (self.n_sec, 0u32, 31u32);
        while n > 0x1000 || shift < 2 {
            if n & 1 != 0 {
                n += 1;
            }
            n >>= 1;
            shift += 1;
        }
        let mut c_size = n - 1;
        shift -= 2;
        let mult = shift.min(7);
        shift -= mult;
        if shift > 1 {
            eprintln!("sd: card too big to be a CSD v1 card");
            c_size = 0;
        }
        let bl_len = shift + 9;
        r[0] = 0x00;
        r[1] = 0x0e;
        r[2] = 0x00;
        r[3] = 0x5a;
        r[4] = 0x5b;
        r[5] = (bl_len | 0x50) as u8;
        r[6] = ((c_size >> 10) | 0x80) as u8;
        r[7] = (c_size >> 2) as u8;
        r[8] = ((c_size << 6) | 0x2d) as u8;
        r[9] = ((mult >> 1) | 0xd8) as u8;
        r[10] = ((sector_size >> 1) + (mult << 7)) as u8;
        r[11] = (sector_size << 7) as u8;
        r[12] = ((bl_len >> 2) | 8) as u8;
        r[13] = (bl_len << 6) as u8;
        r[14] = 0;
    }

    fn csd_v2(&self, r: &mut [u8]) {
        let c_size = (self.n_sec + 1023) / 1024 - 1;
        let (wbl, sector_size) = (9u32, 31u32);
        r[0] = 0x40;
        r[1] = 0x0e;
        r[2] = 0x00;
        r[3] = 0x5a;
        r[4] = 0x5b;
        r[5] = 0x59;
        r[6] = 0x00;
        r[7] = (c_size >> 16) as u8;
        r[8] = (c_size >> 8) as u8;
        r[9] = c_size as u8;
        r[10] = (sector_size >> 1) as u8;
        r[11] = (sector_size << 7) as u8;
        r[12] = ((wbl >> 2) | 8) as u8;
        r[13] = (wbl << 6) as u8;
        r[14] = 0;
    }

    fn cid(reply: &mut [u8; 17], cmd: u8) -> Reply {
        reply[0] = cmd;
        reply[1..16].copy_from_slice(&[b'D', b'G', b'r', b' ', b'v', b'S', b'D', b' ', 32, 0, 0, 0x4a, 0xec, 3, 20]);
        Reply::R136
    }

    /// A command; the reply bytes (with CRC7) go in `reply`.
    pub fn command(&mut self, cmd: u8, param: u32, reply: &mut [u8; 17]) -> Reply {
        let acmd = self.acmd_shift;
        let mut needs_crc = true;
        self.acmd_shift = false;
        reply[0] = cmd;
        use Reject::*;
        let r = match cmd {
            0 => {
                self.reset();
                Reply::None
            }
            2 if self.state == State::Ready => {
                self.state = State::Ident;
                Self::cid(reply, cmd)
            }
            10 if self.state == State::Stby => Self::cid(reply, cmd),
            2 | 10 => self.reject(cmd, param, reply, InvalidInCurrentState, false),
            3 if matches!(self.state, State::Ident | State::Stby) => {
                self.state = State::Stby;
                self.rca = 3;
                self.r6_reply(cmd, reply)
            }
            3 => self.reject(cmd, param, reply, InvalidInCurrentState, false),
            // ACMD6 (bus width) is accepted; CMD6 (switch function) is not modelled
            6 if acmd && self.state == State::Tran => self.r1_reply(cmd, reply, 0, 0),
            6 if acmd => self.reject(cmd, param, reply, InvalidInCurrentState, acmd),
            6 => self.reject(cmd, param, reply, UnknownCommand, acmd),
            7 => {
                let addressed = self.rca as u32 == param >> 16;
                if self.state == State::Stby && addressed {
                    self.state = State::Tran;
                    self.r1_reply(cmd, reply, 0, 0);
                    Reply::R48Busy
                } else if matches!(self.state, State::Stby | State::Tran | State::Data | State::Prg) && !addressed {
                    self.state = State::Stby;
                    self.r1_reply(cmd, reply, 0, 0)
                } else {
                    self.reject(cmd, param, reply, InvalidInCurrentState, false)
                }
            }
            8 if self.state != State::Idle => self.reject(cmd, param, reply, InvalidInCurrentState, false),
            8 if param & 0xffff_ff00 != 0x100 => self.reject(cmd, param, reply, UnacceptableParam, false),
            8 => {
                reply[1..5].copy_from_slice(&[0, 0, 1, param as u8]);
                Reply::R48
            }
            9 if self.state == State::Stby => {
                if self.hc {
                    self.csd_v2(&mut reply[1..]);
                } else {
                    self.csd_v1(&mut reply[1..]);
                }
                Reply::R136
            }
            9 => self.reject(cmd, param, reply, InvalidInCurrentState, false),
            12 if matches!(self.state, State::Data | State::Rcv) => {
                self.state = State::Tran;
                self.r1_reply(cmd, reply, 0, 0)
            }
            12 => self.reject(cmd, param, reply, InvalidInCurrentState, false),
            13 if acmd && self.state == State::Tran => {
                // SD status: 64 bytes, all zero but the bus width (1 bit) and card type
                self.cur_buf = [0; 64];
                self.buf_is_data = false;
                self.cur_len = 64;
                self.state = State::Data;
                self.r1_reply(cmd, reply, 0, 0)
            }
            13 if !acmd && !matches!(self.state, State::Idle | State::Ready | State::Ident) => self.r1_reply(cmd, reply, 0, 0),
            13 => self.reject(cmd, param, reply, InvalidInCurrentState, acmd),
            16 if !acmd && self.state == State::Tran && param == 512 => self.r1_reply(cmd, reply, 0, 0),
            16 if !acmd && self.state == State::Tran => self.reject(cmd, param, reply, UnacceptableParam, acmd),
            16 => self.reject(cmd, param, reply, InvalidInCurrentState, acmd),
            17 | 18 | 24 | 25 if !acmd && self.state == State::Tran => {
                if !self.hc && param % 512 != 0 {
                    self.reject(cmd, param, reply, UnacceptableParam, acmd)
                } else {
                    if cmd == 17 || cmd == 24 {
                        self.have_expected = false;
                    }
                    self.cur_sec = if self.hc { param } else { param / 512 };
                    self.state = if cmd < 20 { State::Data } else { State::Rcv };
                    self.buf_is_data = true;
                    self.continuous = cmd == 18 || cmd == 25;
                    self.cur_len = 512;
                    self.r1_reply(cmd, reply, 0, 0)
                }
            }
            17 | 18 | 24 | 25 => self.reject(cmd, param, reply, InvalidInCurrentState, acmd),
            23 if self.state != State::Tran => self.reject(cmd, param, reply, InvalidInCurrentState, acmd),
            23 => {
                if !acmd {
                    self.have_expected = param != 0;
                    self.expected = param;
                }
                self.r1_reply(cmd, reply, 0, 0)
            }
            41 if !acmd => self.reject(cmd, param, reply, UnknownCommand, acmd),
            41 if self.state != State::Idle => self.reject(cmd, param, reply, InvalidInCurrentState, acmd),
            41 => {
                reply[..6].copy_from_slice(&[0x3f, 0x00, 0xff, 0x80, 0x00, 0xff]);
                needs_crc = false;
                self.report_acmd_next = true;
                if param & 0x00ff_ffff == 0 {
                    if self.prev_acmd41 != 0 {
                        return self.reject(cmd, param, reply, UnacceptableParam, acmd);
                    }
                } else {
                    if self.prev_acmd41 == 0 {
                        self.prev_acmd41 = param;
                    } else if self.prev_acmd41 != param {
                        return self.reject(cmd, param, reply, UnacceptableParam, acmd);
                    }
                    if self.init_wait_left > 0 {
                        self.init_wait_left -= 1;
                    } else if param & 0x4000_0000 == 0 && self.hc {
                        eprintln!("sd: HC card refusing to init without host-signalled support");
                    } else {
                        if self.hc {
                            reply[1] |= 0x40;
                        }
                        reply[1] |= 0x80;
                        self.state = State::Ready;
                    }
                }
                Reply::R48
            }
            42 if acmd && self.state == State::Tran => self.r1_reply(cmd, reply, 0, 0),
            51 if acmd && self.state == State::Tran => {
                self.cur_buf[..8].copy_from_slice(&[if self.hc { 2 } else { 1 }, 0x05, 0, 0x03, 0, 0, 0, 0]);
                self.buf_is_data = false;
                self.cur_len = 8;
                self.state = State::Data;
                self.r1_reply(cmd, reply, 0, 0)
            }
            51 if acmd => self.reject(cmd, param, reply, InvalidInCurrentState, acmd),
            55 if matches!(self.state, State::Ready | State::Ident) => self.reject(cmd, param, reply, InvalidInCurrentState, false),
            55 if (param >> 16) as u16 != self.rca => self.reject(cmd, param, reply, UnacceptableParam, false),
            55 => {
                self.acmd_shift = true;
                self.r1_reply(cmd, reply, 0, 0)
            }
            _ => self.reject(cmd, param, reply, UnknownCommand, acmd),
        };
        if needs_crc {
            match r {
                Reply::R48 | Reply::R48Busy => reply[5] = crc7(&reply[..5]),
                Reply::R136 => reply[16] = crc7(&reply[..16]),
                Reply::None => {}
            }
        }
        if log_on() {
            eprintln!("sd: {}CMD{cmd}(0x{param:08x}) -> {r:?}, now {:?}", if acmd { "A" } else { "" }, self.state);
        }
        r
    }

    fn advance(&mut self) {
        if self.have_expected {
            self.expected = self.expected.saturating_sub(1);
            if self.expected == 0 {
                self.continuous = false;
            }
        }
        if self.continuous {
            self.cur_sec += 1;
        } else {
            self.state = State::Tran;
        }
    }

    pub fn block_to_card(&mut self, data: &[u8]) -> DataReply {
        if self.state != State::Rcv {
            return DataReply::WrongState;
        }
        if data.len() != self.cur_len {
            return DataReply::WrongBlockSize;
        }
        if !self.buf_is_data {
            return DataReply::WrongState;
        }
        if self.cur_sec >= self.n_sec || crate::fileio::write_all_at(&self.file, data, self.cur_sec as u64 * 512).is_err() {
            eprintln!("sd: failed to write sector {}", self.cur_sec);
            return DataReply::BackingStore;
        }
        self.advance();
        DataReply::Ok
    }

    pub fn block_from_card(&mut self, data: &mut [u8]) -> DataReply {
        if self.state != State::Data {
            return DataReply::WrongState;
        }
        if data.len() != self.cur_len {
            return DataReply::WrongBlockSize;
        }
        if self.buf_is_data {
            if self.cur_sec >= self.n_sec || crate::fileio::read_exact_at(&self.file, data, self.cur_sec as u64 * 512).is_err() {
                eprintln!("sd: failed to read sector {}", self.cur_sec);
                return DataReply::BackingStore;
            }
            self.advance();
        } else {
            data.copy_from_slice(&self.cur_buf[..data.len()]);
            self.state = State::Tran;
        }
        DataReply::Ok
    }
}

pub fn crc7(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        for i in (0..8).rev() {
            let bit = (b >> i) & 1 ^ (crc >> 6) & 1;
            crc = (crc << 1) & 0x7f;
            if bit != 0 {
                crc ^= 0x09;
            }
        }
    }
    (crc << 1) | 1
}

// ---------------------------------------------------------------- the controller

pub struct Mmc {
    arg: u32,
    stat: u32,
    read_to: u32,
    blk_len: u32,
    num_blks: u32,
    spi: u32,
    imask: u32,
    ireg: u32,
    cmdat: u32,
    clock_speed: u32,
    res_to: u32,
    cmd_reg: u32,
    resp: [u16; 8],
    clock_on: bool,
    cmd_queued: bool,
    xfer: bool,
    pub card: Option<SdCard>,
    fifo_bytes: usize,
    fifo_ofst: usize,
    fifo: [u8; 1024],
}

impl Mmc {
    pub fn new(ic: &mut Ic, req: &mut DmaReq) -> Mmc {
        let mut m = Mmc {
            arg: 0,
            stat: 0x40,
            read_to: 0,
            blk_len: 0,
            num_blks: 0,
            spi: 0,
            imask: 0x7f,
            ireg: 0,
            cmdat: 0x80,
            clock_speed: 0,
            res_to: 0x40,
            cmd_reg: 0x40,
            resp: [0; 8],
            clock_on: false,
            cmd_queued: false,
            xfer: false,
            card: None,
            fifo_bytes: 0,
            fifo_ofst: 0,
            fifo: [0; 1024],
        };
        m.recalc(ic, req);
        m
    }

    fn irq_update(&self, ic: &mut Ic) {
        let mut irqs = self.ireg & !self.imask;
        if self.cmdat & 0x80 != 0 {
            irqs &= !0x60; // DMA masks the FIFO requests
        }
        ic.set(I_MMC, irqs != 0);
    }

    fn recalc(&mut self, ic: &mut Ic, req: &mut DmaReq) {
        if self.stat & 0x100 != 0 {
            self.ireg &= !0x10;
        } else {
            self.ireg |= 0x10;
        }
        self.ireg = (self.ireg & !7) | ((self.stat >> 11) & 7);
        let data = self.cmdat & 4 != 0;
        let write = self.cmdat & 8 != 0;
        if data && write && self.num_blks != 0 {
            self.stat |= 0x40;
            self.ireg |= 0x40;
        }
        if data && !write && (self.num_blks != 0 || self.fifo_bytes != 0) {
            self.stat |= 0x80;
            self.ireg |= 0x20;
        }
        if self.cmdat & 0x80 != 0 {
            req.set(CMR_MMC_RX, self.ireg & 0x20 != 0);
            req.set(CMR_MMC_TX, self.ireg & 0x40 != 0);
        }
        self.irq_update(ic);
    }

    fn next_read_block(&mut self) {
        if !self.xfer {
            return;
        }
        let n = self.blk_len as usize;
        let Some(card) = self.card.as_mut() else { return };
        match card.block_from_card(&mut self.fifo[..n]) {
            DataReply::Ok => {
                self.fifo_bytes = n;
                self.fifo_ofst = 0;
                self.num_blks -= 1;
            }
            DataReply::WrongBlockSize => self.stat |= 0x08,
            _ => self.stat |= 0x01,
        }
    }

    fn xfer_start(&mut self) {
        self.xfer = true;
        if self.blk_len == 0 || self.num_blks == 0 {
            eprintln!("mmc: transfer with zero length ({} B x {})", self.blk_len, self.num_blks);
            return;
        }
        if self.cmdat & 8 != 0 {
            self.fifo_bytes = 0;
        } else {
            self.next_read_block();
        }
    }

    fn fifo_write(&mut self, ic: &mut Ic, req: &mut DmaReq, val: u32) -> bool {
        if self.fifo_bytes >= self.blk_len as usize {
            return false;
        }
        self.fifo[self.fifo_bytes] = val as u8;
        self.fifo_bytes += 1;
        if self.fifo_bytes == self.blk_len as usize {
            if !self.xfer {
                return false;
            }
            let n = self.blk_len as usize;
            let r = match self.card.as_mut() {
                Some(c) => c.block_to_card(&self.fifo[..n]),
                None => DataReply::WrongState,
            };
            if r == DataReply::Ok {
                self.fifo_bytes = 0;
                self.num_blks -= 1;
                if self.num_blks == 0 {
                    self.stat |= 0x0800 | 0x1000;
                    self.xfer = false;
                }
            } else {
                self.stat |= 0x04;
            }
        }
        self.recalc(ic, req);
        true
    }

    fn fifo_read(&mut self, ic: &mut Ic, req: &mut DmaReq) -> Option<u32> {
        if self.fifo_bytes == 0 {
            return None;
        }
        let v = self.fifo[self.fifo_ofst] as u32;
        self.fifo_ofst += 1;
        self.fifo_bytes -= 1;
        if self.fifo_bytes == 0 {
            if self.num_blks != 0 {
                self.next_read_block();
            } else {
                self.stat |= 0x0800;
                self.xfer = false;
            }
        }
        self.recalc(ic, req);
        Some(v)
    }

    fn send_command(&mut self, ic: &mut Ic, req: &mut DmaReq) {
        self.cmd_queued = false;
        let mut reply = [0u8; 17];
        let r = match self.card.as_mut() {
            Some(c) => c.command((self.cmd_reg & 0x3f) as u8, self.arg, &mut reply),
            None => Reply::None,
        };
        let rt = self.cmdat & 3;
        let (ok, len, crc_check) = match r {
            Reply::None => (rt == 0, 0, false),
            Reply::R48 | Reply::R48Busy => (rt == 1 || rt == 3, 5, rt & 2 == 0),
            Reply::R136 => (rt == 2, 16, true),
        };
        self.stat |= 0x2000;
        if ok && len != 0 && crc_check && crc7(&reply[..len]) != reply[len] {
            self.stat |= 0x20;
        }
        if !ok {
            self.stat |= 0x02;
        } else {
            reply[len] = 0;
            for i in (0..len).step_by(2) {
                self.resp[i / 2] = (reply[i] as u16) << 8 | reply[i + 1] as u16;
            }
        }
        if ok && self.cmdat & 4 != 0 {
            self.xfer_start();
        }
        if !ok || self.cmdat & 4 == 0 || self.cmdat & 8 == 0 {
            self.stat |= 0x1000;
        }
        self.recalc(ic, req);
    }

    pub fn read(&mut self, ic: &mut Ic, req: &mut DmaReq, off: u32) -> Option<u32> {
        Some(match off >> 2 {
            1 => self.stat,
            2 => self.clock_speed,
            3 => self.spi,
            4 => self.cmdat,
            5 => self.res_to,
            6 => self.read_to,
            7 => self.blk_len,
            8 => self.num_blks,
            10 => self.imask,
            11 => {
                let v = self.ireg;
                self.ireg &= !0x60;
                self.recalc(ic, req);
                v
            }
            12 => self.cmd_reg,
            13 => self.arg >> 16,
            14 => self.arg & 0xffff,
            15 => {
                let v = self.resp[0];
                self.resp.copy_within(1.., 0);
                v as u32
            }
            16 => return self.fifo_read(ic, req),
            _ => return None,
        })
    }

    pub fn write(&mut self, ic: &mut Ic, req: &mut DmaReq, off: u32, val: u32) -> bool {
        match off >> 2 {
            0 => {
                match val & 3 {
                    0 => {}
                    1 => {
                        self.clock_on = false;
                        self.stat &= !0x100;
                        self.recalc(ic, req);
                    }
                    2 => {
                        self.clock_on = true;
                        self.stat |= 0x100;
                        self.recalc(ic, req);
                        if self.cmd_queued {
                            self.send_command(ic, req);
                        }
                    }
                    _ => return false,
                }
                self.irq_update(ic);
            }
            1 => {}
            2 => {
                if val & 7 == 7 {
                    return false;
                }
                self.clock_speed = val & 7;
            }
            3 => self.spi = val & 0x0f,
            4 => {
                self.cmdat = val;
                self.stat &= 0x100;
                self.stat |= 0x40;
                self.recalc(ic, req);
                if self.clock_on {
                    self.send_command(ic, req);
                } else {
                    self.cmd_queued = true;
                }
            }
            5 => self.res_to = val & 0x7f,
            6 => self.read_to = val & 0xffff,
            7 => self.blk_len = val & 0x3ff,
            8 => self.num_blks = val & 0xffff,
            // PRTBUF (9) and RDWAIT (15 on the 27x, here the response FIFO's slot) are harmless
            9 => {}
            10 => {
                self.imask = val & 0x1fff;
                self.irq_update(ic);
            }
            11 => {}
            12 => self.cmd_reg = 0x40 | (val & 0x3f),
            13 => self.arg = (self.arg & 0xffff) | val << 16,
            14 => self.arg = (self.arg & 0xffff_0000) | (val & 0xffff),
            17 => return self.fifo_write(ic, req, val),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::crc7;

    #[test]
    fn crc7_matches_the_table() {
        // CMD0's well-known frame: 40 00 00 00 00 95
        assert_eq!(crc7(&[0x40, 0, 0, 0, 0]), 0x95);
        // CMD8 with 0x1AA: 48 00 00 01 AA 87
        assert_eq!(crc7(&[0x48, 0, 0, 1, 0xaa]), 0x87);
    }
}
