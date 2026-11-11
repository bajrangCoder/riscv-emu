OUTPUT_ARCH(riscv)
ENTRY(_start)

MEMORY
{
  RAM (rwx) : ORIGIN = 0x80000000, LENGTH = 64M
}

/* Laid out in page-aligned regions so each task's Sv39 page table can map
 * exactly what user mode may touch:
 *   [_text_start, _rx_end)     code + read-only data      U R X
 *   [_udata_start, _udata_end) data shared by user tasks  U R W
 *   everything else (kernel .data/.bss, page tables, other tasks' stacks,
 *   the kernel stack) is not mapped for user mode at all. */
SECTIONS
{
  .text : {
    _text_start = .;
    KEEP(*(.text.init))   /* _start must be the first thing at 0x80000000 */
    *(.text .text.*)
  } > RAM

  .rodata : ALIGN(8) {
    *(.rodata .rodata.*)
    *(.srodata .srodata.*)
    *(.data.rel.ro .data.rel.ro.*)   /* vtables, fn-pointer tables */
  } > RAM
  . = ALIGN(4096);
  _rx_end = .;

  .udata : ALIGN(4096) {
    _udata_start = .;
    *(.udata .udata.*)
    . = ALIGN(4096);
    _udata_end = .;
  } > RAM

  .data : ALIGN(4096) {
    *(.data .data.*)
    *(.sdata .sdata.*)
  } > RAM

  .bss (NOLOAD) : ALIGN(8) {
    _bss_start = .;
    *(.sbss .sbss.*)
    *(.bss .bss.*)
    *(COMMON)
    . = ALIGN(8);
    _bss_end = .;
  } > RAM

  . = ALIGN(16);
  . += 64K;
  _stack_top = .;
  _end = .;

  /DISCARD/ : { *(.eh_frame) *(.eh_frame_hdr) }
}
