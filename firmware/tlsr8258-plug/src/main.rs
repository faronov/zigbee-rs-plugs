//! TLSR8258 smart-plug firmware entry point.
//!
//! Exactly one product feature selects the firmware image built here (see
//! the `compile_error!` guards below). It selects one product crate, which
//! names its board, and one meter module, so an image only ever links one
//! metering driver, one board crate, and one product crate. [`app`] is the
//! composition shared by all of them.
//!
//! EXPERIMENTAL: no image built from this crate has been run on TLSR8258
//! hardware. See `README.md` in this directory and the workspace's
//! `docs/safety.md` for the manual bring-up procedure this repository
//! currently requires.

#![no_std]
#![no_main]

// --- Exactly-one-product-feature guard -------------------------------------
//
// Zero features: every module below is `#[cfg]`'d out, so `_rust_entry`
// would have nothing to call — fail at compile time instead, with a message
// naming the expected features, rather than leaving a confusing "function
// not found" error or (worse) a firmware image with no application logic.
#[cfg(not(any(
    feature = "tz3000-gjnozsaz-1m",
    feature = "tz3000-gjnozsaz-512k",
    feature = "tz3000-w0qqde0g",
    feature = "tz3000-zloso4jk",
    feature = "legacy-bl0937-pd6",
    feature = "zbeacon-ts011f-512k",
)))]
compile_error!(
    "tlsr8258-plug requires exactly one product feature: \
     tz3000-gjnozsaz-1m, tz3000-gjnozsaz-512k, tz3000-w0qqde0g, \
     tz3000-zloso4jk, legacy-bl0937-pd6, or zbeacon-ts011f-512k"
);

// Two or more features: every pairwise combination of the six is rejected
// explicitly, rather than silently building whichever `#[cfg]` branch the
// compiler picks first — a multi-feature build must never link two
// products' worth of persistence/flash-layout assumptions into one image.
macro_rules! reject_pair {
    ($a:literal, $b:literal) => {
        #[cfg(all(feature = $a, feature = $b))]
        compile_error!(concat!(
            "tlsr8258-plug requires exactly one product feature, both '",
            $a,
            "' and '",
            $b,
            "' are enabled"
        ));
    };
}
reject_pair!("tz3000-gjnozsaz-1m", "tz3000-gjnozsaz-512k");
reject_pair!("tz3000-gjnozsaz-1m", "tz3000-w0qqde0g");
reject_pair!("tz3000-gjnozsaz-1m", "tz3000-zloso4jk");
reject_pair!("tz3000-gjnozsaz-1m", "legacy-bl0937-pd6");
reject_pair!("tz3000-gjnozsaz-1m", "zbeacon-ts011f-512k");
reject_pair!("tz3000-gjnozsaz-512k", "tz3000-w0qqde0g");
reject_pair!("tz3000-gjnozsaz-512k", "tz3000-zloso4jk");
reject_pair!("tz3000-gjnozsaz-512k", "legacy-bl0937-pd6");
reject_pair!("tz3000-gjnozsaz-512k", "zbeacon-ts011f-512k");
reject_pair!("tz3000-w0qqde0g", "tz3000-zloso4jk");
reject_pair!("tz3000-w0qqde0g", "legacy-bl0937-pd6");
reject_pair!("tz3000-w0qqde0g", "zbeacon-ts011f-512k");
reject_pair!("tz3000-zloso4jk", "legacy-bl0937-pd6");
reject_pair!("tz3000-zloso4jk", "zbeacon-ts011f-512k");
reject_pair!("legacy-bl0937-pd6", "zbeacon-ts011f-512k");

mod app;
mod local_control;
#[cfg(feature = "meter-bl0937")]
#[path = "bl0937_task.rs"]
mod meter_task;
#[cfg(feature = "meter-bl0942")]
#[path = "bl0942_task.rs"]
mod meter_task;
mod plug_platform;
mod router_support;

#[cfg(feature = "legacy-bl0937-pd6")]
use legacy_bl0937_pd6 as product;
#[cfg(feature = "tz3000-gjnozsaz-1m")]
use tz3000_gjnozsaz_1m as product;
#[cfg(feature = "tz3000-gjnozsaz-512k")]
use tz3000_gjnozsaz_512k as product;
#[cfg(feature = "tz3000-w0qqde0g")]
use tz3000_w0qqde0g as product;
#[cfg(feature = "tz3000-zloso4jk")]
use tz3000_zloso4jk as product;
#[cfg(feature = "zbeacon-ts011f-512k")]
use zbeacon_ts011f_512k as product;

use tlsr8258_rt as _;

/// Relay off, fault LED on, no further progress.
#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    local_control::enter_fault()
}

/// Combined IRQ vector. Radio's own handler **must** run before capture's —
/// see `tlsr8258_hal::capture`'s module docs' "ISR ordering" section — so
/// this order is not incidental.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".ram_code")]
pub extern "C" fn irq_handler() {
    tlsr8258_hal::radio::handle_irq();
    #[cfg(feature = "meter-bl0937")]
    meter_task::handle_capture_irq();
    local_control::handle_timer_irq();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _rust_entry() -> ! {
    app::run()
}
