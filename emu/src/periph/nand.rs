//! A raw NAND flash chip on the static memory bus (Samsung K9 command set: read with the 0x30
//! second cycle, program, block erase, read ID, status), as the Treo 755p's storage on chip
//! select 5. Ported from uARM's nand.c and mmiodev_DirectNAND.c. The contents live in a host
//! file, written back when the guest has changed them (`save`), so Palm OS's storage survives a
//! restart. Commands uARM halts on are logged and ignored.

use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Reset,
    ReadId,
    ProgramAddr,
    ProgramData,
    EraseAddr,
    Reading,
    Status,
}

pub struct NandSpecs {
    pub bytes_per_page: u32,
    pub blocks: u32,
    pub pages_per_block_lg2: u32,
    pub id: &'static [u8],
    /// small-page parts: 0x00/0x01/0x50 pick the first half, second half and spare area
    pub areas: bool,
    /// large-page parts: a read is confirmed with 0x30
    pub second_read: bool,
}

/// Samsung K9F1G08U0A: 1 Gbit, 2 KB + 64 B pages, 64 pages a block, 1024 blocks (uARM's TX).
pub const K9F1G08: NandSpecs = NandSpecs { bytes_per_page: 2112, blocks: 1024, pages_per_block_lg2: 6, id: &[0xec, 0xf1, 0x00, 0x95, 0x40], areas: false, second_read: true };

/// Samsung 0xEC/0x36, 512 Mbit (64 MB), 512 + 16 B pages, 32 pages a block, 4096 blocks: the
/// default of the three parts the Treo 755p's SPL knows (its table at SPL offset 0xa288).
pub const K9F1208: NandSpecs = NandSpecs { bytes_per_page: 528, blocks: 4096, pages_per_block_lg2: 5, id: &[0xec, 0x36, 0x00, 0x00], areas: true, second_read: false };

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Area {
    A,
    B,
    C,
}

pub struct Nand {
    areas: bool,
    second_read: bool,
    area: Area,
    area_size: u32,
    bpp: u32,
    blocks: u32,
    ppb_lg2: u32,
    id: Vec<u8>,
    byte_addr_bytes: u32,
    page_addr_bytes: u32,
    state: State,
    addr: [u8; 8],
    addr_rx: u32,
    /// 0xfe: address complete, page not loaded yet; 0xff: page loaded
    rd_mark: u8,
    page_no: u32,
    page_ofs: u32,
    busy: u32,
    page_buf: Vec<u8>,
    data: Vec<u8>,
    prog_start: u32,
    pub dirty: bool,
    pub file: Option<PathBuf>,
    pub log: bool,
}

impl Nand {
    pub fn new(spec: &NandSpecs, file: Option<PathBuf>) -> Nand {
        let pages = spec.blocks << spec.pages_per_block_lg2;
        let size = (spec.bytes_per_page * pages) as usize;
        let mut data = vec![0xffu8; size];
        if let Some(f) = &file {
            if let Ok(d) = std::fs::read(f) {
                if d.len() == size {
                    data = d;
                } else {
                    eprintln!("nand: {} is {} bytes, not {size}; starting erased", f.display(), d.len());
                }
            }
        }
        // as uARM: the byte address covers floor(log2(page size - 1)) bits, one fewer with areas
        let mut t = 31 - (spec.bytes_per_page - 1).leading_zeros();
        if spec.areas {
            t -= 1;
        }
        Nand {
            areas: spec.areas,
            second_read: spec.second_read,
            area: Area::A,
            area_size: 1 << t,
            bpp: spec.bytes_per_page,
            blocks: spec.blocks,
            ppb_lg2: spec.pages_per_block_lg2,
            id: spec.id.to_vec(),
            byte_addr_bytes: t.div_ceil(8),
            page_addr_bytes: (32 - (pages - 1).leading_zeros()).div_ceil(8),
            state: State::Reset,
            addr: [0; 8],
            addr_rx: 0,
            rd_mark: 0,
            page_no: 0,
            page_ofs: 0,
            busy: 1,
            page_buf: vec![0xff; spec.bytes_per_page as usize],
            data,
            prog_start: 0,
            dirty: false,
            file,
            log: std::env::var_os("PALM_NAND_LOG").is_some(),
        }
    }

    /// Write the contents back to the file if the guest changed them.
    pub fn save(&mut self) {
        if !self.dirty {
            return;
        }
        if let Some(f) = &self.file {
            let tmp = f.with_extension("tmp");
            if std::fs::write(&tmp, &self.data).and_then(|_| std::fs::rename(&tmp, f)).is_ok() {
                self.dirty = false;
            } else {
                eprintln!("nand: cannot write {}", f.display());
            }
        }
    }

    pub fn ready(&self) -> bool {
        self.busy == 0
    }

    pub fn periodic(&mut self) {
        if self.busy > 0 {
            self.busy -= 1;
        }
    }

    fn addr_val(&self, start: u32, n: u32) -> u32 {
        (0..n).rev().fold(0, |v, i| (v << 8) | self.addr[(start + i) as usize] as u32)
    }

    fn page_addr(&self, start: u32) -> u32 {
        self.addr_val(start, self.page_addr_bytes)
    }

    fn pages(&self) -> u32 {
        self.blocks << self.ppb_lg2
    }

    fn may_start(&self) -> bool {
        matches!(self.state, State::Reset | State::Reading | State::ReadId | State::Status)
    }

    pub fn write(&mut self, cle: bool, ale: bool, val: u8) {
        if cle && !ale {
            if self.log {
                eprintln!("nand: cmd {val:02x}");
            }
            match val {
                0x00 | 0x01 | 0x50 => {
                    if val != 0 && !self.areas {
                        eprintln!("nand: area command 0x{val:02x} on a large-page part");
                        return;
                    }
                    self.area = match val {
                        0x00 => Area::A,
                        0x01 => Area::B,
                        _ => Area::C,
                    };
                    self.state = State::Reading;
                    self.addr_rx = 0;
                    self.rd_mark = 0;
                }
                0x30 => {
                    if self.state == State::Reading && self.addr_rx == self.byte_addr_bytes + self.page_addr_bytes {
                        self.rd_mark = 0xfe;
                    }
                }
                0x60 if self.may_start() => {
                    self.state = State::EraseAddr;
                    self.addr_rx = 0;
                }
                0xd0 => {
                    if self.area == Area::B {
                        self.area = Area::A;
                    }
                    if self.state == State::EraseAddr && self.addr_rx == self.page_addr_bytes {
                        let a = self.page_addr(0);
                        if a & ((1 << self.ppb_lg2) - 1) == 0 && a < self.pages() {
                            let n = (self.bpp << self.ppb_lg2) as usize;
                            let o = a as usize * self.bpp as usize;
                            self.data[o..o + n].fill(0xff);
                            self.dirty = true;
                            if self.log {
                                eprintln!("nand: erase block {}", a >> self.ppb_lg2);
                            }
                        }
                        self.busy = 100;
                    }
                    self.state = State::Reset;
                    self.addr_rx = 0;
                }
                0x80 if self.may_start() => {
                    self.state = State::ProgramAddr;
                    self.addr_rx = 0;
                }
                0x10 => {
                    if self.area == Area::B {
                        self.area = Area::A;
                    }
                    if self.state == State::ProgramData {
                        let o = self.page_no as usize * self.bpp as usize;
                        for (d, s) in self.data[o..o + self.bpp as usize].iter_mut().zip(&self.page_buf) {
                            *d &= *s;
                        }
                        self.dirty = true;
                        if self.log {
                            eprintln!("nand: program page {} bytes {}..{}", self.page_no, self.prog_start, self.page_ofs);
                        }
                        self.busy = 10;
                    }
                    self.state = State::Reset;
                    self.addr_rx = 0;
                }
                0x90 if self.may_start() => {
                    self.state = State::ReadId;
                    self.addr_rx = 0;
                }
                0x70 => {
                    self.state = State::Status;
                    self.addr_rx = 0;
                }
                0xff => {
                    self.area = Area::A;
                    self.state = State::Reset;
                    self.addr_rx = 0;
                }
                _ => eprintln!("nand: unknown command 0x{val:02x} in {:?}", self.state),
            }
        } else if ale && !cle {
            let full = self.byte_addr_bytes + self.page_addr_bytes;
            match self.state {
                State::ReadId if self.addr_rx >= 1 => return,
                State::ProgramAddr | State::Reading if self.addr_rx >= full => return,
                State::EraseAddr if self.addr_rx >= self.page_addr_bytes => return,
                State::ReadId | State::ProgramAddr | State::Reading | State::EraseAddr => {}
                _ => return,
            }
            if self.state == State::Reading && self.addr_rx == full - 1 {
                self.busy = 1;
            }
            self.addr[self.addr_rx as usize] = val;
            self.addr_rx += 1;
        } else if !cle && !ale {
            match self.state {
                State::ProgramAddr => {
                    if self.addr_rx != self.byte_addr_bytes + self.page_addr_bytes {
                        return;
                    }
                    self.page_no = self.page_addr(self.byte_addr_bytes);
                    if self.page_no >= self.pages() {
                        return;
                    }
                    self.state = State::ProgramData;
                    self.page_buf.fill(0xff);
                    self.page_ofs = self.area_start() + self.addr_val(0, self.byte_addr_bytes);
                    self.prog_start = self.page_ofs;
                    if self.area == Area::B {
                        self.area = Area::A;
                    }
                    self.program_byte(val);
                }
                State::ProgramData => self.program_byte(val),
                _ => {}
            }
        }
    }

    fn area_start(&self) -> u32 {
        match self.area {
            Area::A => 0,
            Area::B => self.area_size,
            Area::C => 2 * self.area_size,
        }
    }

    fn program_byte(&mut self, val: u8) {
        if self.page_ofs < self.bpp {
            self.page_buf[self.page_ofs as usize] = val;
            self.page_ofs += 1;
        }
    }

    pub fn read(&mut self) -> u8 {
        match self.state {
            State::ReadId => {
                if self.addr_rx != 1 {
                    return 0;
                }
                let i = self.addr[0] as usize;
                self.addr[0] = self.addr[0].wrapping_add(1);
                self.id.get(i).copied().unwrap_or(0)
            }
            State::Status => {
                if self.busy > 0 {
                    0x00
                } else {
                    if crate::compat() { 0x40 } else { 0xc0 } // ready, not write-protected
                }
            }
            State::Reading => {
                if !self.second_read && self.rd_mark == 0 && self.addr_rx == self.byte_addr_bytes + self.page_addr_bytes {
                    self.rd_mark = 0xfe;
                }
                if self.rd_mark == 0xfe {
                    self.page_no = self.page_addr(self.byte_addr_bytes);
                    self.rd_mark = 0xff;
                    if self.page_no >= self.pages() {
                        return 0xff;
                    }
                    let o = self.page_no as usize * self.bpp as usize;
                    self.page_buf.copy_from_slice(&self.data[o..o + self.bpp as usize]);
                    self.page_ofs = self.area_start() + self.addr_val(0, self.byte_addr_bytes);
                    if self.area == Area::B {
                        self.area = Area::A;
                    }
                    if self.log {
                        eprintln!("nand: read page {} from {}", self.page_no, self.page_ofs);
                    }
                }
                if self.rd_mark != 0xff {
                    return 0xff;
                }
                if self.page_ofs >= self.bpp {
                    self.page_no += 1;
                    self.page_ofs = if self.area == Area::C { 2 * self.area_size } else { 0 };
                    if self.page_no < self.pages() {
                        let o = self.page_no as usize * self.bpp as usize;
                        self.page_buf.copy_from_slice(&self.data[o..o + self.bpp as usize]);
                    }
                }
                let v = self.page_buf[self.page_ofs as usize];
                self.page_ofs += 1;
                v
            }
            _ => 0xff,
        }
    }
}
