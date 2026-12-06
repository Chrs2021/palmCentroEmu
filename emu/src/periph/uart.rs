//! A PXA UART (16550-like, 64-entry FIFOs). Ported from uARM's pxa_UART.c, with the host side
//! as two queues instead of callbacks: `tx` collects what the guest sent, `rx` holds what the
//! host wants the guest to receive. DMA mode, which uARM refuses with an abort, is logged and
//! ignored.

use super::ic::Ic;
use std::collections::VecDeque;

pub const CHAR_BREAK: u16 = 0x800;

const DEPTH: usize = 64;

const IER_DMAE: u32 = 0x80;
const IER_UUE: u32 = 0x40;
const IER_RTOIE: u32 = 0x10;
const IER_RLSE: u32 = 0x04;
const IER_TIE: u32 = 0x02;
const IER_RAVIE: u32 = 0x01;
const IIR_FIFOES: u32 = 0xC0;
const IIR_RECV_ERR: u32 = 0x06;
const IIR_RECV_DATA: u32 = 0x04;
const IIR_RCV_TIMEOUT: u32 = 0x0C;
const IIR_SEND_DATA: u32 = 0x02;
const IIR_NOINT: u32 = 0x01;
const FCR_RESETTF: u32 = 0x04;
const FCR_RESETRF: u32 = 0x02;
const FCR_TRFIFOE: u32 = 0x01;
const LCR_DLAB: u32 = 0x80;
const LCR_SB: u32 = 0x40;
const LSR_FIFOE: u32 = 0x80;
const LSR_TEMT: u32 = 0x40;
const LSR_TDRQ: u32 = 0x20;
const LSR_BI: u32 = 0x10;
const LSR_FE: u32 = 0x08;
const LSR_PE: u32 = 0x04;
const LSR_OE: u32 = 0x02;
const LSR_DR: u32 = 0x01;
const MCR_LOOP: u32 = 0x10;
const MCR_OUT2: u32 = 0x08;
const MSR_CTS: u32 = 0x10;

pub struct Uart {
    irq_line: u8,
    tx_fifo: VecDeque<u16>,
    rx_fifo: VecDeque<u16>,
    shift: u16,
    holding: u16,
    rx_holding: u16,
    since_recv: u32,
    ier: u32,
    iir: u32,
    fcr: u32,
    lcr: u32,
    lsr: u32,
    mcr: u32,
    msr: u32,
    spr: u32,
    dll: u32,
    dlh: u32,
    isr: u32,
    /// sent by the guest
    pub tx: VecDeque<u16>,
    /// to be received by the guest
    pub rx: VecDeque<u16>,
}

impl Uart {
    pub fn new(irq_line: u8) -> Uart {
        Uart {
            irq_line,
            tx_fifo: VecDeque::new(),
            rx_fifo: VecDeque::new(),
            shift: 0,
            holding: 0,
            rx_holding: 0,
            since_recv: 0,
            ier: IER_UUE | 0x20,
            iir: IIR_NOINT,
            fcr: 0,
            lcr: 0,
            lsr: LSR_TEMT | LSR_TDRQ,
            mcr: 0,
            msr: MSR_CTS,
            spr: 0,
            dll: 0,
            dlh: 0,
            isr: 0,
            tx: VecDeque::new(),
            rx: VecDeque::new(),
        }
    }

    fn send_char(&mut self, v: u16) {
        if self.lsr & LSR_TEMT != 0 {
            self.shift = v;
            self.lsr &= !LSR_TEMT;
        } else if self.fcr & FCR_TRFIFOE != 0 {
            if self.tx_fifo.len() < DEPTH {
                self.tx_fifo.push_back(v);
            }
            if self.tx_fifo.len() > DEPTH / 2 {
                self.lsr &= !LSR_TDRQ;
            }
        } else if self.lsr & LSR_TDRQ != 0 {
            self.holding = v;
            self.lsr &= !LSR_TDRQ;
        }
    }

    pub fn read(&mut self, ic: &mut Ic, off: u32) -> u32 {
        let dlab = self.lcr & LCR_DLAB != 0;
        let mut recalc = false;
        let v = match off >> 2 {
            0 => {
                if dlab {
                    self.dll
                } else if self.lsr & LSR_DR == 0 {
                    0
                } else if self.fcr & FCR_TRFIFOE != 0 {
                    let v = self.rx_fifo.pop_front().unwrap_or(0xFFFF) as u32;
                    if self.rx_fifo.is_empty() {
                        self.lsr &= !LSR_DR;
                    }
                    recalc = true;
                    v
                } else {
                    self.lsr &= !LSR_DR;
                    self.rx_holding as u32
                }
            }
            1 => {
                if dlab {
                    self.dlh
                } else {
                    self.ier
                }
            }
            2 => self.iir,
            3 => self.lcr,
            4 => self.mcr,
            5 => self.lsr,
            6 => self.msr,
            7 => self.spr,
            8 => self.isr,
            // FOR: bytes in the receive FIFO (the PXA27x's; uARM has none)
            9 if !crate::compat() => self.rx_fifo.len() as u32,
            _ => 0,
        };
        if recalc {
            self.recalc(ic);
        }
        v & 0xff
    }

    /// A 32-bit read of RBR with FCR's BUS bit set: up to four bytes from the receive FIFO, low
    /// first (the guest reads words while FOR shows four or more, then single bytes).
    pub fn wide(&self) -> bool {
        !crate::compat() && self.fcr & 0x20 != 0 && self.fcr & FCR_TRFIFOE != 0 && self.lcr & LCR_DLAB == 0
    }

    pub fn read_rbr32(&mut self, ic: &mut Ic) -> Option<u32> {
        if !self.wide() {
            return None;
        }
        let mut v = 0u32;
        for k in 0..4 {
            match self.rx_fifo.pop_front() {
                Some(c) => v |= ((c & 0xff) as u32) << (8 * k),
                None => break,
            }
        }
        if self.rx_fifo.is_empty() {
            self.lsr &= !LSR_DR;
        }
        self.recalc(ic);
        Some(v)
    }

    /// A 32-bit write to THR with FCR's BUS bit set (the PXA27x's 32-bit peripheral bus mode):
    /// four bytes, low first. False when this isn't that case.
    pub fn write_thr32(&mut self, ic: &mut Ic, val: u32) -> bool {
        if crate::compat() || self.fcr & 0x20 == 0 || self.lcr & LCR_DLAB != 0 {
            return false;
        }
        for b in val.to_le_bytes() {
            self.send_char(b as u16);
        }
        self.recalc(ic);
        true
    }

    pub fn write(&mut self, ic: &mut Ic, off: u32, val: u32) {
        let dlab = self.lcr & LCR_DLAB != 0;
        let val = val & 0xff;
        match off >> 2 {
            0 => {
                if dlab {
                    self.dll = val;
                    return;
                }
                self.send_char(val as u16);
            }
            1 => {
                if dlab {
                    self.dlh = val;
                    return;
                }
                let mut t = self.ier ^ val;
                if t & IER_DMAE != 0 {
                    eprintln!("UART: DMA mode is not emulated");
                    t &= !IER_DMAE;
                }
                if t & IER_UUE != 0 && val & IER_UUE != 0 {
                    self.lsr = LSR_TEMT | LSR_TDRQ;
                    self.msr = MSR_CTS;
                }
                self.ier ^= t;
            }
            2 => {
                let t = self.fcr ^ val;
                if t & FCR_TRFIFOE != 0 {
                    if val & FCR_TRFIFOE != 0 {
                        if val & FCR_RESETRF != 0 {
                            self.rx_fifo.clear();
                        }
                        if val & FCR_RESETTF != 0 {
                            self.tx_fifo.clear();
                            self.lsr = LSR_TEMT | LSR_TDRQ;
                        }
                        self.iir = IIR_FIFOES | IIR_NOINT;
                    } else {
                        self.tx_fifo.clear();
                        self.rx_fifo.clear();
                        self.lsr = LSR_TEMT | LSR_TDRQ;
                        self.iir = IIR_NOINT;
                    }
                }
                self.fcr = val;
            }
            3 => {
                let t = self.lcr ^ val;
                if t & LCR_SB != 0 && val & LCR_SB == 0 {
                    self.send_char(CHAR_BREAK);
                }
                self.lcr = val;
            }
            4 => self.mcr = val,
            7 => self.spr = val,
            8 => self.isr = val,
            _ => {}
        }
        self.recalc(ic);
    }

    /// Move one character each way, as uARM's socUartProcess does.
    pub fn process(&mut self, ic: &mut Ic) {
        if self.lsr & LSR_TEMT == 0 {
            if self.tx.len() < 65536 {
                self.tx.push_back(self.shift);
            }
            if self.fcr & FCR_TRFIFOE != 0 {
                if let Some(v) = self.tx_fifo.pop_front() {
                    self.shift = v;
                    if self.tx_fifo.len() <= DEPTH / 2 {
                        self.lsr |= LSR_TDRQ;
                    }
                } else {
                    self.lsr |= LSR_TEMT;
                }
            } else if self.lsr & LSR_TDRQ != 0 {
                self.lsr |= LSR_TEMT;
            } else {
                self.shift = self.holding;
                self.lsr |= LSR_TDRQ;
            }
        }
        if let Some(v) = self.rx.pop_front() {
            self.since_recv = 0;
            if self.fcr & FCR_TRFIFOE != 0 {
                if self.rx_fifo.len() < DEPTH {
                    self.rx_fifo.push_back(v);
                } else {
                    self.lsr |= LSR_OE;
                }
            } else if self.lsr & LSR_DR != 0 {
                self.lsr |= LSR_OE;
            } else {
                self.rx_holding = v;
            }
            self.lsr |= LSR_DR;
        } else if self.since_recv <= 4 {
            self.since_recv += 1;
        }
        self.recalc(ic);
    }

    fn char_bits(&mut self, c: u16) {
        if c & 0x800 != 0 {
            self.lsr |= LSR_BI;
        }
        if c & 0x400 != 0 {
            self.lsr |= LSR_FE;
        }
        if c & 0x200 != 0 {
            self.lsr |= LSR_PE;
        }
    }

    fn recalc(&mut self, ic: &mut Ic) {
        let mut set = false;
        self.lsr &= !LSR_FIFOE;
        self.iir &= IIR_FIFOES;
        self.lsr &= !(LSR_BI | LSR_FE | LSR_PE);
        if self.fcr & FCR_TRFIFOE != 0 {
            if self.ier & IER_RLSE != 0 && self.rx_fifo.iter().any(|c| c >> 8 != 0) {
                self.lsr |= LSR_FIFOE;
                self.iir |= IIR_RECV_ERR;
                set = true;
            }
            let n = self.rx_fifo.len();
            if let Some(&c) = self.rx_fifo.front() {
                self.char_bits(c);
            }
            let level = match self.fcr & 0xC0 {
                0x00 => 1,
                0x40 => 8,
                0x80 => 16,
                _ => 32,
            };
            if n >= level && self.ier & IER_RAVIE != 0 && !set {
                set = true;
                self.iir |= IIR_RECV_DATA;
            }
            if n > 0 && self.since_recv >= 4 && self.ier & IER_RAVIE != 0 && !set {
                set = true;
                self.iir |= IIR_RCV_TIMEOUT;
            }
        } else if self.lsr & LSR_DR != 0 {
            let c = self.rx_holding;
            self.char_bits(c);
            if c >> 8 != 0 && self.ier & IER_RLSE != 0 {
                self.iir |= IIR_RECV_ERR;
                set = true;
            } else if self.ier & IER_RAVIE != 0 {
                self.iir |= IIR_RECV_DATA;
                set = true;
            }
        }
        if self.lsr & LSR_TDRQ != 0 && !set && self.ier & IER_TIE != 0 {
            set = true;
            self.iir |= IIR_SEND_DATA;
        }
        if !set {
            self.iir |= IIR_NOINT;
        }
        let _ = IER_RTOIE;
        ic.set(self.irq_line, self.mcr & MCR_LOOP == 0 && self.mcr & MCR_OUT2 != 0 && set);
    }
}
