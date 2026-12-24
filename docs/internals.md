# Internals

## Memory map

The layout follows QEMU's `virt` machine, so guests run on both. That makes
QEMU the reference when something looks off.

| Address       | Device                                                            |
|---------------|-------------------------------------------------------------------|
| `0x0010_0000` | SiFive test finisher (power off, reboot, exit code)               |
| `0x0200_0000` | CLINT: `mtime` (10 MHz), `mtimecmp`, `msip`                       |
| `0x0c00_0000` | PLIC: contexts for M-mode and S-mode                              |
| `0x1000_0000` | NS16550A UART, PLIC source 10                                     |
| `0x1000_1000` | virtio-mmio v2: disk, network, keyboard, tablet, PLIC sources 1–4 |
| `0x4000_0000` | 640×480 linear framebuffer (not on QEMU)                          |
| `0x8000_0000` | RAM                                                               |

## CPU

[cpu.rs](../core/src/cpu.rs) and [csr.rs](../core/src/csr.rs).

- Compressed instructions are expanded through a table of all 65,536 encodings,
  built once, so the rest of the CPU only sees 32-bit instructions.
- Traps go to M-mode unless `medeleg`/`mideleg` delegate them to S-mode.
  Interrupts follow the spec's priority order and can be vectored.
- `sstatus`, `sie` and `sip` are masked views of the machine-mode registers.
- `wfi` stalls the CPU until an interrupt is pending, and the host sleeps.
- Sstc (`stimecmp`) lets the supervisor set its own timer.

**Time.** While the guest runs, `mtime` advances one tick per 10 instructions.
While it sleeps in `wfi`, wall-clock time passes. Scripted CLI runs skip idle
time instead.

## Virtual memory

[mmu.rs](../core/src/mmu.rs) has three layers, fastest first:

1. **Direct map.** Guest page to host pointer, for RAM pages whose translation
   and permissions have been checked, kept per privilege context. The
   interpreter and generated code both use it. Anything it can't serve goes on
   to the next layer.
2. **TLB.** 256 entries, which also cover device pages.
3. **Page-table walk.** Three-level Sv39 with all the spec's validity checks.
   Accessed and dirty bits are set in hardware, after the permission check.

`sfence.vma` with an address drops one page, or everything if the address may
lie in a superpage. ASIDs are ignored, so every `satp` write flushes.

Accesses that straddle two pages are split, and a straddling store checks both
pages before writing anything.

## Floating point

[fpu.rs](../core/src/fpu.rs). RISC-V needs five rounding modes and exact
exception flags, which host floats don't expose. Results are computed exactly
as integers and rounded once. When the inexact flag is already set and the
result is an ordinary number, a host operation gives the same answer, so the
common case uses one.

## JIT

[jit.rs](../core/src/jit.rs) translates hot guest code to WebAssembly modules,
which the host instantiates against the emulator's own memory and function
table.

- **Regions.** The unit is every basic block reachable by direct jumps from a
  hot entry point without leaving its 4 KiB page. Loops run inside one function.
- **Memory.** RAM accesses are inlined against the direct map. Device accesses
  and page faults call back into the emulator.
- **Traps** have one implementation. An instruction that faults, or that isn't
  translated (CSR accesses, for example), ends the region before it executes,
  and the interpreter takes over there.
- **Self-modifying code.** Pages with translated code are left out of the
  direct map for stores. A CPU store or a device write to one discards its
  regions.

`make test-jit` runs riscv-tests with everything translated, then random
programs both ways, comparing registers, memory, floating-point state and
instruction counts.

## Devices

- [virtio.rs](../core/src/devices/virtio.rs) implements the transport and
  virtqueues once; each device only sees complete buffer chains. Requests
  finish as soon as the driver rings the doorbell.
- [virtio_net.rs](../core/src/devices/virtio_net.rs) includes the built-in
  gateway at 10.0.2.2 (ARP, DHCP, ping, and one page over HTTP). With
  `?net=ws://host:port`, raw Ethernet frames go over the WebSocket instead, one
  per binary message.

## Booting Linux

1. OpenSBI starts in M-mode at `0x8000_0000`. QEMU's `fw_dynamic` build works
   as is.
2. It starts the kernel in S-mode and passes it the device tree built by
   [fdt.rs](../core/src/fdt.rs).
3. Linux binds its stock drivers, including `simpledrm` for the framebuffer.

[build-linux.sh](../scripts/build-linux.sh) downloads two Alpine packages,
checks their SHA-256, and packs an initramfs from the root filesystem, the
virtio modules and [linux-init](../scripts/linux-init). There is a shell on the
serial port and another on the screen.

## Building xv6 without GCC

[build-xv6.sh](../scripts/build-xv6.sh) builds a pinned xv6 commit with clang
and lld. xv6 relies on three things GNU ld does and lld doesn't, which
[xv6-ld.sh](../scripts/xv6-ld.sh) supplies:

- an implicit `start` entry symbol for user programs
- read-only data in the text segment, so every segment is page-aligned
- `-Ttext 0`, which is below lld's default image base

## The mini kernel

[guest/kernel](../guest/kernel/src) is about 1,000 lines of Rust and a 50-line
trap entry in assembly. The kernel runs in M-mode and its tasks in U-mode.

- **Scheduling:** round robin with a 10 ms time slice. Two `counter` tasks spin
  forever without yielding, and the shell stays responsive.
- **Input:** a UART interrupt hands the CPU straight to the task waiting in
  `read()`.
- **Idle:** with only sleepers left, the timer is set to the next wake-up
  instead of ticking.
- **Isolation:** each task's page table maps the program's code, a shared data
  section and the task's own stack. System calls check that user pointers stay
  inside that.

Two programs try to break out. `spawn crasher` reads a machine-mode register,
and `spawn snoop` reads the shell's stack; the kernel kills both.

## Conformance tests

`make riscv-tests` builds the
[official suite](https://github.com/riscv-software-src/riscv-tests) in two
environments:

- **p:** each test runs directly on physical memory.
- **v:** the user-level tests run under a small supervisor that demand-pages
  them in at random physical addresses.
