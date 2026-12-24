//! Shared TLSR8258 flash-partition and Zigbee persistence wiring.
//!
//! Every TLSR8258 smart-plug product in this workspace shares the partition
//! boundaries recorded in [`zigbee_plug_hardware::FlashLayout`]: the plug
//! state's eight-sector ring directly above the firmware image, and four
//! two-sector journals (APS tables, Green Power Proxy Table, child table,
//! security counters). This
//! crate turns that shared catalog into one reusable, type-safe mechanism
//! instead of duplicating near-identical `NorFlash` wrappers per product.
//!
//! # Ownership model
//!
//! Each board crate ([`tlsr8258_legacy_bl0937`],
//! [`tlsr8258_ts011f_bl0942`], and
//! [`tlsr8258_zbeacon_ts011f_bl0937`]) exposes its own zero-sized `OnboardFlash`
//! token, constructible only inside that board's `BoardResources::take()`
//! (itself gated to succeed at most once per boot by
//! `tlsr8258_hal::peripherals::Peripherals::take`). [`split_onboard_flash`]
//! consumes that single token by value and returns the disjoint, single-use
//! [`Partitions`] that the `flash` module turns into journals. Because the board token cannot be cloned or reconstructed,
//! and each partition token is itself consumed exactly once, a product can
//! never safely build two overlapping raw-flash accessors over one board's
//! onboard flash.
//!
//! [`OnboardFlashToken`] is sealed: only the three board crates above may
//! stand in for genuine, singleton-gated onboard flash ownership, so an
//! arbitrary zero-sized value (e.g. `()`) cannot be substituted for it.
//!
//! # Stock records
//!
//! 1 MiB parts keep the stock firmware's network storage, pin configuration
//! and credentials in [`zigbee_plug_hardware::FlashLayout::stock_protected`].
//! This crate deliberately provides no accessor for that region.
//!
//! # Validation status
//!
//! Host-tested only: partition-bounds arithmetic and token-splitting are
//! covered by this crate's unit tests. The `flash` module's `NorFlash`
//! wrappers compile only for `target_arch = "tc32"` and have not been
//! exercised on real TLSR8258 hardware from this crate.
#![no_std]

#[cfg(target_arch = "tc32")]
pub mod flash;
#[cfg(target_arch = "tc32")]
pub mod stack_guard;

mod sealed {
    /// Sealed so only this crate can grant [`super::OnboardFlashToken`].
    pub trait Sealed {}
}

/// Marker for a board's exclusively-owned onboard TLSR8258 flash token.
///
/// Implemented in this crate for each supported board's own zero-sized
/// `OnboardFlash` type. Being sealed means an arbitrary caller cannot
/// fabricate a substitute token merely by naming this trait — only the
/// board crates below, which gate construction behind their singleton
/// `BoardResources::take()`, can produce a value that satisfies it.
pub trait OnboardFlashToken: sealed::Sealed {}

impl sealed::Sealed for tlsr8258_legacy_bl0937::OnboardFlash {}
impl OnboardFlashToken for tlsr8258_legacy_bl0937::OnboardFlash {}

impl sealed::Sealed for tlsr8258_ts011f_bl0942::OnboardFlash {}
impl OnboardFlashToken for tlsr8258_ts011f_bl0942::OnboardFlash {}

impl sealed::Sealed for tlsr8258_zbeacon_ts011f_bl0937::OnboardFlash {}
impl OnboardFlashToken for tlsr8258_zbeacon_ts011f_bl0937::OnboardFlash {}

/// Exclusive right to build the APS binding/group/link-key journal. Reserved:
/// no image opens it yet (see the firmware README's RAM budget).
pub struct ApsTablePartition(());
/// Exclusive right to build the Green Power Proxy Table journal. Reserved, as
/// [`ApsTablePartition`].
pub struct GpProxyPartition(());
/// Exclusive right to build the Zigbee child-table journal.
pub struct ChildTablePartition(());
/// Exclusive right to build the product's application-NV log.
pub struct AppNvPartition(());
/// Exclusive right to build the Zigbee security-counter journal.
pub struct SecurityPartition(());

/// One token per disjoint product partition.
pub struct Partitions {
    pub aps_tables: ApsTablePartition,
    pub gp_proxy: GpProxyPartition,
    pub children: ChildTablePartition,
    pub app_nv: AppNvPartition,
    pub security: SecurityPartition,
}

/// Split a board's single onboard-flash ownership token into the disjoint
/// partition tokens this workspace's products use.
///
/// `token` is consumed by value and no partition token is `Clone`/`Copy`, so
/// safe code cannot derive two independent accessors over the same physical
/// region.
pub fn split_onboard_flash<T: OnboardFlashToken>(_token: T) -> Partitions {
    Partitions {
        aps_tables: ApsTablePartition(()),
        gp_proxy: GpProxyPartition(()),
        children: ChildTablePartition(()),
        app_nv: AppNvPartition(()),
        security: SecurityPartition(()),
    }
}

/// Compute the physical flash address for a `length`-byte access at
/// `offset` within a `region_size`-byte partition starting at
/// `region_start`, or `None` if the access would leave the partition or
/// overflow an address.
///
/// This is the host-testable model of the partition bounds rule that the
/// HAL `FlashRegion` behind `flash::PartitionFlash` enforces on the `tc32`
/// target; it is plain,
/// `const`-friendly arithmetic with no hardware dependency, so it is
/// exercised directly by this crate's host tests even though the `NorFlash`
/// wrappers themselves only build for `target_arch = "tc32"`.
pub const fn checked_partition_offset(
    region_start: u32,
    region_size: usize,
    offset: u32,
    length: usize,
) -> Option<u32> {
    let fits = match (offset as usize).checked_add(length) {
        Some(end) => end <= region_size,
        None => false,
    };
    if !fits {
        return None;
    }
    region_start.checked_add(offset)
}

#[cfg(test)]
mod tests {
    // This crate is `#![no_std]` for the tc32 firmware build, but its host
    // test binary always links `std` anyway (the test harness requires
    // it); declaring it explicitly here just lets these tests use
    // `std::format!` for the linker-script cross-check below.
    extern crate std;

    use super::*;
    use core::mem::size_of;
    use std::string::String;
    use zigbee_plug_hardware::{TLSR8258_1M_LAYOUT, TLSR8258_512K_LAYOUT};

    /// A host-only stand-in for a genuine board token, used solely to
    /// exercise the sealed-trait dispatch in this crate's own tests. It
    /// deliberately lives in `tests` rather than at module scope so
    /// production code can never construct partition tokens from it.
    struct TestToken;
    impl sealed::Sealed for TestToken {}
    impl OnboardFlashToken for TestToken {}

    #[test]
    fn partition_tokens_are_zero_sized() {
        assert_eq!(size_of::<Partitions>(), 0);
    }

    #[test]
    fn split_onboard_flash_yields_all_partition_tokens() {
        let Partitions {
            aps_tables: _,
            gp_proxy: _,
            children: _,
            app_nv: _,
            security: _,
        } = split_onboard_flash(TestToken);
    }

    #[test]
    fn bounds_check_accepts_in_range_access_and_rejects_overflow() {
        // Child-table journal: 0x2000 bytes starting at 0x70000.
        assert_eq!(
            checked_partition_offset(0x7_0000, 0x2000, 0, 512),
            Some(0x7_0000)
        );
        assert_eq!(
            checked_partition_offset(0x7_0000, 0x2000, 0x1E00, 512),
            Some(0x7_1E00)
        );
        assert_eq!(
            checked_partition_offset(0x7_0000, 0x2000, 0x1E00, 513),
            None
        );
        // Security journal: 0x2000 bytes starting at 0x74000.
        assert_eq!(
            checked_partition_offset(0x7_4000, 0x2000, 0, 128),
            Some(0x7_4000)
        );
        assert_eq!(
            checked_partition_offset(0x7_4000, 0x2000, 0x1F80, 128),
            Some(0x7_5F80)
        );
        // One byte past the partition end must be rejected.
        assert_eq!(
            checked_partition_offset(0x7_4000, 0x2000, 0x1F80, 129),
            None
        );
        assert_eq!(checked_partition_offset(0x7_4000, 0x2000, 0x2000, 1), None);
        // An address computation that overflows u32 must also be rejected.
        assert_eq!(checked_partition_offset(u32::MAX, 4096, 1, 1), None);
    }

    /// Assert that `needle` (an assignment like `_app_nv_start_ = 0x64000;`)
    /// appears verbatim in `script`. Kept deliberately dumb (substring, not
    /// a linker-script parser) so it fails loudly and specifically the
    /// moment either side drifts, without pulling in a parsing dependency.
    fn assert_symbol_assignment(script: &str, symbol: &str, value: u32) {
        let needle = alloc_symbol_line(symbol, value);
        assert!(
            script.to_lowercase().contains(&needle.to_lowercase()),
            "expected canonical linker script to contain `{needle}` (case-insensitive)"
        );
    }

    fn alloc_symbol_line(symbol: &str, value: u32) -> String {
        std::format!("{symbol} = {value:#x};")
    }

    /// Ties the literal addresses in both canonical linker scripts back to
    /// `zigbee_plug_hardware`'s `FlashLayout` constants, so the two
    /// representations of the same partition catalog cannot silently drift
    /// apart. This is a text-substring check, not a linker-script parser —
    /// it only guards against accidental edits, not a from-scratch layout
    /// redesign.
    #[test]
    fn linker_scripts_match_flash_layout_catalog() {
        for (script, layout) in [
            (
                include_str!("../../link/tlsr8258-512k.x"),
                TLSR8258_512K_LAYOUT,
            ),
            (include_str!("../../link/tlsr8258-1m.x"), TLSR8258_1M_LAYOUT),
        ] {
            for (name, region) in [
                ("aps_nv", layout.aps_table_journal),
                ("gp_nv", layout.gp_proxy_journal),
                ("child_nv", layout.child_table_journal),
                ("app_nv", layout.application_nv),
                ("security_nv", layout.security_journal),
                ("factory_data", layout.factory_data),
            ] {
                assert_symbol_assignment(script, &std::format!("_{name}_start_"), region.start);
                assert_symbol_assignment(script, &std::format!("_{name}_end_"), region.end);
            }
            assert_symbol_assignment(script, "_flash_capacity_", layout.capacity);
            match layout.stock_protected {
                Some(stock) => {
                    assert_symbol_assignment(script, "_stock_protected_start_", stock.start);
                    assert_symbol_assignment(script, "_stock_protected_end_", stock.end);
                }
                None => assert!(!script.contains("_stock_protected_")),
            }
            assert!(script.contains("ASSERT(_bin_size_ < _app_nv_start_"));
            // The router stack and its margin are safety limits, not tunables.
            assert!(script.contains("_svc_stack_bottom = 0x0084AC00;"));
            assert!(script.contains("_min_static_gap_  = 4096;"));
        }
    }

    /// The build/check helper is documentation as much as it is a script:
    /// this pins its documented command/layout vocabulary so the usage
    /// text cannot silently drift from what the `case` statement actually
    /// accepts, without needing to execute the script (which requires a
    /// TC32 toolchain this host does not have).
    #[test]
    fn firmware_script_documents_its_commands_and_layouts() {
        let script = include_str!("../../scripts/tlsr8258-firmware.sh");
        for documented in ["check", "build", "512k", "1m"] {
            assert!(
                script.contains(documented),
                "expected scripts/tlsr8258-firmware.sh to document `{documented}`"
            );
        }
        assert!(
            !script.contains("\"flash\")") && !script.contains("'flash')"),
            "scripts/tlsr8258-firmware.sh must not implement a device-flashing command"
        );
        assert!(
            script.contains("TLSR8258_LINKER_SCRIPT"),
            "the helper must pass the canonical linker script through build.rs"
        );
        assert!(
            !script.contains("cp \"$link_script\" \"${crate_dir}/memory.x\""),
            "the helper must not generate memory.x inside the source tree"
        );
        assert!(
            script.to_lowercase().contains("experimental"),
            "scripts/tlsr8258-firmware.sh must label its output experimental"
        );
        assert!(
            script.contains("if (( size >= app_nv_start )); then"),
            "the helper must reject an image ending at the plug state"
        );
    }
}
