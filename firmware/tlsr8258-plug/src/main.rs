//! TLSR8258 smart-plug firmware entry point.
//!
//! Exactly one product feature selects the firmware image built here. It
//! selects one product crate, which names its board, flash layout and
//! protection limits. [`app`] is the composition shared by all of them.
//! Products that must not be built name the reason in their own crate.
//!
//! EXPERIMENTAL: no image built from this crate has been run on TLSR8258
//! hardware. See `README.md` in this directory and the workspace's
//! `docs/safety.md` for the manual bring-up procedure this repository
//! currently requires.

#![no_std]
#![no_main]

#[cfg(not(any(feature = "tz3000-gjnozsaz-1m", feature = "tz3000-w0qqde0g")))]
compile_error!(
    "tlsr8258-plug requires exactly one product feature: \
     tz3000-w0qqde0g or tz3000-gjnozsaz-1m"
);
#[cfg(all(feature = "tz3000-gjnozsaz-1m", feature = "tz3000-w0qqde0g"))]
compile_error!("tlsr8258-plug requires exactly one product feature, both are enabled");

mod app;
mod local_control;
mod meter;
mod plug_platform;
mod router_support;

#[cfg(feature = "tz3000-gjnozsaz-1m")]
use tz3000_gjnozsaz_1m as product;
#[cfg(feature = "tz3000-w0qqde0g")]
use tz3000_w0qqde0g as product;

const _: () = assert!(
    product::PRODUCT.disabled.is_none(),
    "no image is built for a disabled product"
);

use tlsr8258_rt as _;

/// Relay off, fault LED on, then a restart that keeps the relay open.
#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    local_control::enter_fault()
}

/// Shared interrupt vector. The radio goes first: its acknowledgement has a
/// turnaround time to meet.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".ram_code")]
pub extern "C" fn irq_handler() {
    tlsr8258_hal::radio::handle_irq();
    local_control::handle_timer_irq();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _rust_entry() -> ! {
    app::run()
}
