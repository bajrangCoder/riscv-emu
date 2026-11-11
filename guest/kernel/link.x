OUTPUT_ARCH(riscv)
ENTRY(_start)

MEMORY
{
  RAM (rwx) : ORIGIN = 0x80000000, LENGTH = 64M
}

SECTIONS
{
  .text : {
    KEEP(*(.text.init))   /* _start must be the first thing at 0x80000000 */
    *(.text .text.*)
  } > RAM

  .rodata : ALIGN(8) {
    *(.rodata .rodata.*)
    *(.srodata .srodata.*)
  } > RAM

  .data : ALIGN(8) {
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

  /DISCARD/ : { *(.eh_frame) *(.eh_frame_hdr) }
}
