# Boot code and the trap entry/exit path.
#
# Every task has a Frame (x0..x31, then pc) and mscratch always points at the
# running task's frame. On a trap we swap t6 with mscratch, spill all
# registers into the frame, and call into Rust on the kernel stack. Rust
# returns the frame to resume (possibly another task's) and we restore it.

    .section .text.init
    .globl _start
_start:
    la   sp, _stack_top
    la   t0, _bss_start
    la   t1, _bss_end
1:  bgeu t0, t1, 2f
    sd   zero, 0(t0)
    addi t0, t0, 8
    j    1b
2:  call kmain
3:  j    3b

    .section .text
    .align 4                      # mtvec (direct mode) needs 4-byte alignment
    .globl trap_entry
trap_entry:
    csrrw t6, mscratch, t6        # t6 = frame, mscratch = task's t6
    .irp n, 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30
    sd   x\n, \n*8(t6)
    .endr
    csrr t5, mscratch
    sd   t5, 31*8(t6)             # the task's real t6 (x31)
    csrr t5, mepc
    sd   t5, 32*8(t6)             # frame.pc
    la   sp, _stack_top           # kernel stack (traps never nest: MIE=0 here)
    mv   a0, t6
    call trap_handler             # -> a0 = frame to resume

    .globl restore_frame
restore_frame:                    # a0 = frame; mstatus.MPP already set by Rust
    csrw mscratch, a0
    ld   t5, 32*8(a0)
    csrw mepc, t5
    mv   t6, a0
    .irp n, 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30
    ld   x\n, \n*8(t6)
    .endr
    ld   x31, 31*8(t6)
    mret
