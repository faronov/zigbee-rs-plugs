//! SVC stack guard for the plug linker layout (defense in depth).
//!
//! `link/tlsr8258-*.x` reserves 64 bytes directly below the SVC stack. The
//! firmware arms them at startup and checks them from the main loop and before
//! every flash erase/program, as the zigbee-rs TB-04 router does. A damaged
//! guard panics, and the firmware's panic handler forces the relay off.
//!
//! The guard only detects an overflow. The budget itself is enforced by the
//! static stack gate in `scripts/tlsr8258-firmware.sh`.

const GUARD_WORD: u32 = 0x5AC3_3CA5;

#[allow(unsafe_code)]
unsafe extern "C" {
    static mut _svc_stack_guard_start: u32;
    static _svc_stack_guard_end: u32;
}

fn guard_words() -> (*mut u32, usize) {
    let start = &raw mut _svc_stack_guard_start;
    let end = &raw const _svc_stack_guard_end;
    let words = (end as usize - start as usize) / core::mem::size_of::<u32>();
    (start, words)
}

/// Write the guard pattern. Call once, first thing after reset.
#[allow(unsafe_code)]
pub fn arm() {
    let (start, words) = guard_words();
    for index in 0..words {
        // SAFETY: the linker reserves this word-aligned range for the guard
        // and nothing else names it.
        unsafe { core::ptr::write_volatile(start.add(index), GUARD_WORD) };
    }
}

/// Panic if the guard was overwritten.
#[allow(unsafe_code)]
#[inline(never)]
pub fn check() {
    let (start, words) = guard_words();
    let intact = (0..words).all(|index| {
        // SAFETY: as for `arm`.
        unsafe { core::ptr::read_volatile(start.add(index)) == GUARD_WORD }
    });
    assert!(intact, "SVC stack overflow");
}
