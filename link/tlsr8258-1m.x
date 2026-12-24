/* Canonical TLSR8258 linker script for 1 MiB parts.
 *
 * Shared across every 1 MiB product in this workspace — do not fork a
 * per-product copy. Model-specific selection happens in each firmware
 * crate's own `build.rs`, which copies exactly one of the two canonical
 * scripts under `link/` to `OUT_DIR/memory.x` (see `link/README.md`).
 *
 * Cache/RAM/RF-DMA/stack layout follows the router image of zigbee-rs
 * `products/tlsr8258-tb04/link/memory.x`:
 *   0x840000 + A         RAM-code backing end / I-cache tag start
 *   0x840100 + A         I-cache tag end / I-cache data start
 *   0x840900 + A         I-cache data end / .data start
 *   >= 4096 bytes        unused gap between the last static byte and the guard
 *   0x84ABC0             SVC stack guard (64 bytes)
 *   0x84AC00             SVC stack bottom (20 KiB)
 *   0x84FC00             SVC stack top / IRQ stack bottom (1 KiB)
 *   0x850000             top of SRAM
 * A is the RAM-code preload size rounded up to 256 bytes.
 *
 * Flash partitions (`zigbee_plug_hardware::TLSR8258_1M_LAYOUT`):
 *   firmware              0x000000..0x064000  (this script's FLASH region)
 *   application NV        0x064000..0x06C000  (plug state, ring of 8 sectors)
 *   APS-table journal     0x06C000..0x06E000  (bindings, groups, link keys)
 *   GP Proxy Table        0x06E000..0x070000  (Green Power Proxy Basic)
 *   child-table journal   0x070000..0x072000
 *   security journal      0x074000..0x076000  (Zigbee security counters)
 *   stock records         0x0D8000..0x0FE000  (never written, see below)
 *   factory/read-only     0x0FE000..0x100000  (documented, not writable here)
 *   capacity              0x100000
 *
 * Every other journal is two 4 KiB sectors. The firmware image must end strictly
 * before `_app_nv_start_`.
 *
 * `0xD8000..0xFE000` holds the stock firmware's network storage, bootloader
 * marker, pin configuration, per-device record and credentials. No product
 * may write it; the symbols exist so the build helper can check that.
 */
MEMORY
{
    FLASH : ORIGIN = 0x00000000, LENGTH = 0x64000
    RAM   : ORIGIN = 0x00840000, LENGTH = 0x10000
}

ENTRY(_reset_vector);

SECTIONS
{
    .vectors :
    {
        KEEP(*(.vectors));
        KEEP(*(.vectors.*));
    } > FLASH

    .ram_code :
    {
        _ramcode_start_ = .;
        *(.ram_code .ram_code.*);
        _ramcode_end_ = .;
    } > FLASH
    . = ALIGN(4);
    _rstored_ = .;
    _ramcode_size_ = .;
    _ramcode_size_div_16_ = (. + 15) / 16;
    _ramcode_size_div_256_ = (. + 255) / 256;
    _ramcode_size_div_16_align_256_ = ((. + 255) / 256) * 16;
    _ramcode_size_align_256_ = _ramcode_size_div_16_align_256_ * 16;

    .text 0x8000 :
    {
        *(.text._start);
        *(.text._start.*);
        *(.text .text.*);
        *(.rodata .rodata.*);
        *(.ARM.exidx .ARM.exidx.*);
    } > FLASH
    . = ALIGN(4);
    _dstored_ = .;
    _code_size_ = .;

    _ictag_start_ = 0x840000 + _ramcode_size_align_256_;
    _ictag_end_ = _ictag_start_ + 0x100;
    _icache_data_start_ = _ictag_end_;
    _icache_data_end_ = _icache_data_start_ + 0x800;
    _sram_data_start_ = 0x840900 + _ramcode_size_align_256_;

    .data _sram_data_start_ : AT(_dstored_)
    {
        _sdata = .;
        *(.data .data.*);
        . = ALIGN(4);
        _edata = .;
    } > RAM

    .bss (NOLOAD) :
    {
        . = ALIGN(4);
        _sbss = .;
        *(.bss .bss.*);
        *(.bss.irq_stk);
        *(COMMON);
        . = ALIGN(4);
        _ebss = .;
    } > RAM

    .rf_dma (NOLOAD) :
    {
        . = ALIGN(4);
        _rf_dma_start_ = .;
        KEEP(*(.rf_dma));
        . = ALIGN(4);
        _rf_dma_end_ = .;
    } > RAM

    /* 20 KiB SVC stack with a 64-byte guard below it and a 1 KiB IRQ stack at
     * the top of SRAM. The 4 KiB gap below the guard is margin, not stack. */
    _min_static_gap_  = 4096;
    _svc_stack_bottom = 0x0084AC00;
    _svc_stack_top    = 0x0084FC00;
    _svc_stack_guard_end = _svc_stack_bottom;
    _svc_stack_guard_start = _svc_stack_bottom - 64;
    _irq_stack_bottom = 0x0084FC00;
    _irq_stack_top    = 0x00850000;
    _stack_top = _svc_stack_top;

    _bin_size_ = _code_size_ + SIZEOF(.data);
    _bin_size_div_16 = (_bin_size_ + 15) / 16;
    _etext = _dstored_;

    /* Product-owned flash partitions. Keep in sync with
     * `zigbee_plug_hardware::TLSR8258_1M_LAYOUT`. */
    _app_nv_start_ = 0x64000;
    _app_nv_end_ = 0x6C000;
    _aps_nv_start_ = 0x6C000;
    _aps_nv_end_ = 0x6E000;
    _gp_nv_start_ = 0x6E000;
    _gp_nv_end_ = 0x70000;
    _child_nv_start_ = 0x70000;
    _child_nv_end_ = 0x72000;
    _security_nv_start_ = 0x74000;
    _security_nv_end_ = 0x76000;
    /* Stock records: never written, see file header. */
    _stock_protected_start_ = 0xD8000;
    _stock_protected_end_ = 0xFE000;
    _factory_data_start_ = 0xFE000;
    _factory_data_end_ = 0x100000;
    _flash_capacity_ = 0x100000;

    _ramcode_stored_ = LOADADDR(.ram_code);
    _start_data_ = _sdata;
    _end_data_ = _edata;
    _start_bss_ = _sbss;
    _end_bss_ = _ebss;
    _stack_end_ = _stack_top;
    _custom_stored_ = _etext;
    _start_custom_data_ = _edata;
    _end_custom_data_ = _edata;
    _start_custom_bss_ = _ebss;
    _end_custom_bss_ = _ebss;

    _assert_ramcode_fits = ASSERT(_ramcode_end_ <= 0x8000,
        "ERROR: .ram_code overflows the absolute .text base at FLASH+0x8000");
    _assert_cache_layout = ASSERT(_sdata >= _icache_data_end_,
        "ERROR: .data overlaps the TLSR8258 I-cache tag/data reservation");
    _assert_bss_under_stack = ASSERT(_ebss <= _svc_stack_bottom,
        "ERROR: .bss/.data extends into the SVC stack region");
    _assert_dma_outside_cache = ASSERT(_rf_dma_start_ >= _icache_data_end_,
        "ERROR: .rf_dma overlaps the TLSR8258 I-cache tag/data reservation");
    _assert_dma_under_stack = ASSERT(_rf_dma_end_ <= _svc_stack_bottom,
        "ERROR: .rf_dma extends into the SVC stack region");
    _assert_static_gap = ASSERT(
        _svc_stack_guard_start >= _rf_dma_end_ + _min_static_gap_ &&
        _svc_stack_guard_start >= _ebss + _min_static_gap_,
        "ERROR: less than 4 KiB between static RAM and the SVC stack guard");
    _assert_image_below_app_nv = ASSERT(_bin_size_ < _app_nv_start_,
        "ERROR: firmware image must end before the plug state at 0x64000");
    _assert_partitions_ordered = ASSERT(
        _app_nv_start_ <= _app_nv_end_
        && _app_nv_end_ == _aps_nv_start_
        && _aps_nv_start_ <= _aps_nv_end_
        && _aps_nv_end_ == _gp_nv_start_
        && _gp_nv_start_ <= _gp_nv_end_
        && _gp_nv_end_ == _child_nv_start_
        && _child_nv_start_ <= _child_nv_end_
        && _child_nv_end_ <= _security_nv_start_
        && _security_nv_start_ <= _security_nv_end_
        && _security_nv_end_ <= _stock_protected_start_
        && _stock_protected_start_ <= _stock_protected_end_
        && _stock_protected_end_ <= _factory_data_start_
        && _factory_data_start_ <= _factory_data_end_
        && _factory_data_end_ <= _flash_capacity_,
        "ERROR: flash partitions are not disjoint and ascending");

    /DISCARD/ :
    {
        *(.ARM.attributes);
        *(.comment);
    }
}
