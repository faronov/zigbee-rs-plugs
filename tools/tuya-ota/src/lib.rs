//! Wireless installation on a stock Tuya TLSR8258 plug, and back: the file, and
//! a simulation of everything that happens to it.
//!
//! [`file`] builds an OTA file that the stock client accepts. [`flash`] is the
//! plug's flash with its write lock, power cuts and protected ranges. [`stock`]
//! runs the stock client's and the stock bootloader's own code, taken from a
//! dump, on the interpreter in [`chip`]. [`bootloader`] is a model of that
//! bootloader for tests without a dump.
//!
//! No stock code is in this repository. See `README.md`.

pub mod bootloader;
pub mod chip;
pub mod file;
pub mod flash;
pub mod place;
pub mod stock;

/// Start of the application, and of the area the stock client stages into.
pub const APP: u32 = 0x8000;
pub const STAGING: u32 = 0x7_0000;
/// The bootloader's order to copy: `source + state`, `source`, `state`.
pub const MARKER: u32 = 0xF_7000;
