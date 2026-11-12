# riscv-emu

A RISC-V emulator written from scratch in Rust that runs natively or in the
browser via WebAssembly. It boots bare-metal programs, a small preemptive
kernel written for it, and **xv6-riscv**, MIT's teaching Unix, from a virtio disk.

```
core/           emulator core: CPU (RV64IMAC, M/S/U), Sv39 MMU + TLB, CLINT, PLIC, UART, virtio-blk
cli/            native runner and the riscv-tests runner
wasm/           wasm-bindgen wrapper around core
web/            Vite + TypeScript UI, rioterm terminal, emulator in a Web Worker
guest/hello/    bare-metal shell (polling UART, no interrupts)
guest/kernel/   preemptive mini kernel: U-mode tasks in their own Sv39 address spaces
scripts/        build riscv-tests and xv6 with LLVM (no GCC needed)
```

The memory map copies QEMU's `virt` machine, so every guest also runs on
`qemu-system-riscv64`. Use that to check behaviour when something looks off.

| Address       | Device                                           |
|---------------|--------------------------------------------------|
| `0x0010_0000` | SiFive test finisher (power off / exit code)     |
| `0x0200_0000` | CLINT: `mtime` (10 MHz), `mtimecmp`, `msip`      |
| `0x0c00_0000` | PLIC: 2 contexts (M → MEIP, S → SEIP)             |
| `0x1000_0000` | NS16550A UART, PLIC source 10                    |
| `0x1000_1000` | virtio-mmio v2 block device, PLIC source 1       |
| `0x8000_0000` | DRAM                                             |

## Quick start

```bash
rustup target add riscv64gc-unknown-none-elf wasm32-unknown-unknown
make kernel        # native: boot the mini kernel in your terminal
make run           # native: the bare-metal hello shell
make dev           # browser: http://localhost:5173 (pick a guest in the terminal header)
make qemu-kernel   # same kernel on QEMU (Ctrl-A X to quit)
make test          # unit tests

make xv6           # fetch + build xv6-riscv and its fs.img (needs: brew install llvm lld)
make run-xv6       # boot xv6 natively; `make web-assets` adds it to the browser picker
make qemu-xv6      # same xv6 on QEMU
```

## xv6-riscv

[xv6](https://github.com/mit-pdos/xv6-riscv) boots unmodified from the virtio
disk, with its shell, pipes, redirection, `mkdir` and file writes. It also
passes its own `usertests -q` torture suite: 69 tests of fork/exec, pipes,
memory exhaustion, filesystem limits and kill races, about 27 billion guest
instructions in ~7 minutes natively, ending in `ALL TESTS PASSED`. [scripts/build-xv6.sh](scripts/build-xv6.sh) pins
the xv6 commit and builds it with clang and ld.lld instead of a GCC
cross-toolchain. [scripts/xv6-ld.sh](scripts/xv6-ld.sh) papers over three
places where xv6's build relies on GNU ld behaviour that lld doesn't share:

- the implicit `start` entry symbol for user programs
- read-only data merged into the text segment, so every segment is page-aligned for `exec()`
- `-Ttext 0` below lld's default image base

Current xv6 needs some newer hardware, all implemented here:

- **Sstc** (`stimecmp`, `menvcfg.STCE`): the supervisor sets its own timer, and
  STIP follows `time >= stimecmp`
- **Svadu** (`menvcfg.ADUE`): hardware A/D bit updates, which the MMU already did
- **virtio-mmio v2 block device**
  ([core/src/devices/virtio_blk.rs](core/src/devices/virtio_blk.rs)): feature
  negotiation and a split virtqueue (descriptor table, available ring, used
  ring) in guest RAM. Requests complete synchronously on `QueueNotify`, then
  raise PLIC source 1.

The CLI takes `--disk FILE`. Guest writes stay in memory, so the image file
never changes; in the browser, Reset restores the original disk.

## The mini kernel

[guest/kernel](guest/kernel/src) is about 1,000 lines of Rust plus a 50-line
trap entry in assembly:

- The kernel runs in M-mode and tasks run in U-mode (the idle task runs in
  M-mode because `wfi` is illegal in U-mode). One trap path saves every
  register into the current task's frame through `mscratch`, and Rust decides
  which frame to resume.
- **Preemption:** a 10 ms CLINT time slice with round-robin scheduling. Two
  `counter` tasks spin forever and never yield, yet the shell stays responsive.
- **Interrupt-driven input:** UART RX goes to the PLIC, then MEIP, then the
  kernel, and the kernel hands the CPU straight to the task blocked in `read()`.
- **Tickless idle:** when only sleepers remain, the timer is set to the next
  wake-up instead of every 10 ms, so the emulator can sleep.
- **System calls** via `ecall`: `read`, `write`, `sleep`, `yield`, `exit`,
  `kill`, `spawn`, `task_info`, `poweroff`.
- **Address spaces:** every task has its own Sv39 page table
  ([vm.rs](guest/kernel/src/vm.rs)) mapping only kernel text and rodata (R+X),
  the shared `.udata` section (R+W) and its own stack. Kernel data, page
  tables and other tasks' stacks aren't mapped. Syscalls check user pointers
  against the caller's mappings.
- **Protection:**
  - `spawn crasher` reads `mstatus` from U-mode and is killed by an
    illegal-instruction trap.
  - `spawn snoop` reads the shell's stack and is killed by a load page fault.

Shell commands: `ps`, `top`, `spawn counter|clock|primes|crasher|snoop`, `kill`, `sleep`, `uptime`.

**Time model:** while the guest runs, `mtime` advances one tick per 10
instructions (10 MHz, about real time at 100 MIPS). While it sleeps in `wfi`
the host lets wall-clock time pass, so `sleep 1000` takes about one second in
the browser and in the CLI. Scripted CLI runs (`--input`) skip idle time
instead, so they finish fast.

Scripted input for quick checks:

```bash
target/release/riscv-emu guest/hello/target/riscv64gc-unknown-none-elf/release/hello \
  --input 'info\nmandel\npoweroff\n'
```

## Conformance: riscv-tests

```bash
brew install llvm lld   # clang with the RISC-V backend + ld.lld; no GCC needed
make riscv-tests        # fetch, build, and run the official suite
```

[`scripts/build-riscv-tests.sh`](scripts/build-riscv-tests.sh) clones
[riscv-software-src/riscv-tests](https://github.com/riscv-software-src/riscv-tests)
into `tests/riscv-tests/` and builds two environments:

- **`p`:** the test runs on physical memory in M, S or U mode.
- **`v`:** the same user-level tests run in U-mode under a small S-mode
  kernel (`env/v/vm.c`) with Sv39 paging, demand-faulting pages in at random
  physical addresses.

Tests report results through HTIF (the `tohost`/`fromhost` words, found in the
ELF symbol table): exit codes, console characters and proxied `write`
syscalls. `target/release/riscv-tests <dir> [filter]` runs them:

```
✔ rv64mi-p    17/17
✔ rv64si-p     7/7
✔ rv64ua-p    19/19
✔ rv64ua-v    19/19
✔ rv64uc-p     1/1
✔ rv64uc-v     1/1
✔ rv64ui-p    54/54
✔ rv64ui-v    54/54
✔ rv64um-p    13/13
✔ rv64um-v    13/13

198/198 passed
```

## Privilege model

M, S and U modes are implemented ([core/src/cpu.rs](core/src/cpu.rs), [core/src/csr.rs](core/src/csr.rs)):

- **Traps** go to M-mode unless the cause is delegated in `medeleg`/`mideleg`
  and the hart is in S or U, in which case they go to `stvec`. Vectored mode
  is supported for interrupts.
- **Interrupts** are checked before every instruction, in the spec's priority
  order (MEI > MSI > MTI > SEI > SSI > STI). The CLINT drives MTIP and MSIP,
  and the PLIC drives MEIP and SEIP. `wfi` stalls the hart until something is
  pending, and the host sleeps meanwhile.
- **`sstatus`, `sie` and `sip`** are masked views of `mstatus`, `mie` and `mip`, not separate registers.
- **Privilege checks:** CSR address bits enforce the minimum mode and
  read-only ranges. Counters are gated by `mcounteren`/`scounteren`, and
  `satp`/`SFENCE.VMA`/`WFI`/`SRET` obey TVM, TW and TSR.

## Virtual memory (Sv39)

[core/src/mmu.rs](core/src/mmu.rs):

- **Three-level page-table walk** with the spec's leaf checks: reserved
  W-without-R encodings, misaligned superpages, non-canonical addresses and
  reserved PTE bits all page-fault.
- **Permissions:** U pages for U-mode only. S-mode can load and store them
  only with `SUM` and never executes them. `MXR` makes execute-only pages
  readable. `MPRV` makes M-mode loads and stores use `MPP`'s privilege.
- **A/D bits are updated in hardware** after the permission check passes.
- **TLB:** a 256-entry direct-mapped cache of 4 KiB translations, flushed by
  `sfence.vma` and `satp` writes. A store to a clean page re-walks to set D.
  Accesses that straddle a page are split, and a straddling store checks both
  pages before writing anything.
- **Cost when paging is off:** none. Whether translation is on is cached in
  two flags, recomputed only when `satp`, `mstatus` or the mode changes.
  Compressed instructions decode through a 64K-entry table built once. The
  hello benchmark runs at ~100 MIPS natively, the same as before the MMU.
- The CLI prints TLB statistics after a run that used paging.

## Roadmap

| # | Milestone | Status |
|---|-----------|--------|
| 1 | RV64I + M + A + C, UART, test finisher, ELF loading, bare-metal Rust guest | ✅ |
| 2 | Official `riscv-tests` (rv64ui/um/ua/uc/mi): CSR privilege checks, WARL `mstatus`, U-mode | ✅ |
| 3 | S-mode, trap delegation (`medeleg`/`mideleg`), `sret`, interrupt delivery, `rv64si` tests | ✅ |
| 4 | CLINT timer + PLIC, UART interrupts, real WFI, preemptive mini kernel guest | ✅ |
| 5 | Sv39 MMU + TLB, riscv-tests `v` env, per-task address spaces in the kernel | ✅ |
| 6 | Sstc, virtio-blk, boot **xv6-riscv** (shell + usertests), in the CLI and the browser | ✅ |
| 7 | F/D floating point, device tree, OpenSBI → boot **Linux** | ⬜ |
| 8 | Framebuffer / virtio-gpu, input, networking, a JIT | ⬜ |
