# riscv-emu

A RISC-V computer in Rust that boots Linux, natively or in a browser tab.

It emulates an RV64GC CPU with an MMU, and the devices of QEMU's `virt`
machine. In the browser it translates hot guest code to WebAssembly as it runs,
about ten times faster than interpreting it.

![Alpine Linux running in the browser](docs/linux.jpg)

## Getting started

You need [Rust](https://rustup.rs), [Node.js](https://nodejs.org),
[wasm-pack](https://rustwasm.github.io/wasm-pack/), and QEMU, whose package
includes the OpenSBI firmware that Linux boots through.

```bash
rustup target add wasm32-unknown-unknown riscv64gc-unknown-none-elf
brew install wasm-pack qemu

make linux   # optional: download Alpine's kernel and root filesystem (64 MB)
make dev     # http://localhost:5173
```

Pick a guest in the terminal's header. Linux reaches a shell in about 7 seconds.

## Guests

| Guest | What it is | Run natively | Compare on QEMU |
|---|---|---|---|
| **Linux** | Unmodified Alpine kernel with a BusyBox shell | `make linux run-linux` | `make qemu-linux` |
| **xv6** | [xv6-riscv](https://github.com/mit-pdos/xv6-riscv), MIT's teaching Unix, on a virtio disk | `make xv6 run-xv6` | `make qemu-xv6` |
| **kernel** | A small preemptive kernel: user-mode tasks, each in its own address space | `make kernel` | `make qemu-kernel` |
| **devices** | Draws a Mandelbrot set you can paint on; uses the FPU, screen, mouse and network | `make devices` | `make qemu-devices` |
| **hello** | A bare-metal shell | `make run` | `make qemu` |

<img src="docs/devices.jpg" width="640" alt="The devices guest drawing a Mandelbrot set">

Building xv6 and the conformance tests also needs `brew install llvm lld`.
After building xv6 or Linux, `make web-assets` adds it to the browser's menu.

You can load your own RISC-V ELF in the web app, or run it with
`target/release/riscv-emu`. `--help` lists its options, including disk images,
scripted input, instruction traces and screenshots.

## What's inside

- **CPU:** RV64GC with machine, supervisor and user modes, Sv39 paging, and
  IEEE-exact floating point in all five rounding modes.
- **Devices:** timer, interrupt controller, UART, and virtio disk, network,
  keyboard and tablet, plus a 640×480 framebuffer.
- **Network:** a gateway inside the emulator answers DHCP and ping and serves a
  web page at `http://10.0.2.2/`. It doesn't reach the internet. To use a relay
  instead, open the web app with `?net=ws://host:port`.
- **JIT:** loops and branches within a page become one WebAssembly function,
  with guest registers in locals. The native build always interprets.

[docs/internals.md](docs/internals.md) explains how each part works.

```
core/      the machine: CPU, MMU, FPU, JIT, devices, device tree
cli/       native runner, and a runner for riscv-tests
wasm/      WebAssembly bindings
web/       browser UI; web/test/ has the Node tests
guest/     the hello, kernel and devices guests
scripts/   fetch and build riscv-tests, xv6 and Linux
```

## Tests

```bash
make test          # unit tests
make riscv-tests   # the official conformance suite: 244/244
make test-jit      # JIT against interpreter: riscv-tests and random programs

node web/test/xv6.mjs     # xv6's usertests under the JIT: all 69 pass
node web/test/linux.mjs   # boot Linux, use it, power it off
```

## Performance

Approximate, in Node 24 on Apple silicon:

| Workload | Interpreter | JIT |
|---|---|---|
| Counting primes in `hello` | 65 MIPS | 900 MIPS |
| xv6: boot and shell commands | 60 MIPS | 600 MIPS |
| xv6 `usertests -q` (27 billion instructions) | | 50 s |
| Linux: boot, run commands, power off | | 9 s |

## Limits

- One CPU core.
- Physical memory protection (PMP) registers exist but aren't enforced, so a
  guest kernel can overwrite its firmware.
- Disk writes stay in memory. The image file is never modified.
