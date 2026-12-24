/* The whole image runs from RAM.
 *
 * The stock bootloader copies the first 0x5000 bytes at flash 0x8000 to the RAM
 * and restarts the CPU there. So code and constants have the addresses 0 to
 * 0x5000, which are RAM once the start-up code has set the size of the RAM code.
 * The flash below may then be erased while this runs.
 */
MEMORY
{
    IMAGE : ORIGIN = 0, LENGTH = 0x5000
    RAM   : ORIGIN = 0x840000, LENGTH = 0x10000
}

ENTRY(_reset_vector);

SECTIONS
{
    .image :
    {
        KEEP(*(.vectors));
        KEEP(*(.vectors.*));
        *(.ram_code .ram_code.*);
        *(.text .text.*);
        *(.rodata .rodata.*);
        . = ALIGN(4);
    } > IMAGE

    /* Nothing to initialize: there is no copy left in the flash to do it from. */
    .data : { *(.data .data.*) } > IMAGE
    _assert_no_data = ASSERT(SIZEOF(.data) == 0, "ERROR: initialized variables");

    _bin_size_ = SIZEOF(.image);
    _ramcode_size_div_256_ = (_bin_size_ + 255) / 256;
    _ramcode_size_div_16_align_256_ = _ramcode_size_div_256_ * 16;

    _ictag_start_ = 0x840000 + _ramcode_size_div_256_ * 256;
    .bss _ictag_start_ + 0x900 (NOLOAD) :
    {
        . = ALIGN(16);
        _sbss = .;
        *(.bss .bss.*);
        *(COMMON);
        . = ALIGN(4);
        _ebss = .;
    } > RAM
    _sdata = 0;
    _edata = 0;
    _etext = 0;

    _svc_stack_top = 0x84FC00;
    _irq_stack_top = 0x850000;
    _assert_stack = ASSERT(_ebss + 0x4000 <= _svc_stack_top, "ERROR: stack too small");

    /DISCARD/ : { *(.ARM.exidx .ARM.exidx.*) *(.ARM.attributes) *(.comment) }
}
