//! A Palm Treo 755p emulator: an Intel PXA270 (XScale, ARMv5TE) machine with the Treo's
//! keyboard, screen, touch codec and a cellular modem. A Rust port of the PXA27x parts of Dmitry
//! Grinberg's uARM (GPL v3), plus the boards (Treo 755p, Centro) and the radio, which uARM does
//! not have.

pub mod fileio;
pub mod board;
pub mod hci;
pub mod nat;
pub mod periph;
pub mod position;
pub mod ppp;
pub mod radio;
pub mod radio_usb;
pub mod smspdu;
pub mod soc;
pub mod voice;

pub use board::{Key, Model, Palm};
pub use soc::{Machine, RunStop};

// The CPU, its MMU and instruction cache, and the bus they use live in the shared arm-core
// crate (the sibling repository armCore); re-exported under their old paths.
pub use arm_core::{compat, cpu, icache, mmu, Bus, UARM_COMPAT};
