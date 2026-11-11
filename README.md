# riscv-emu

A RISC-V emulator written from scratch in Rust that runs natively or in the
browser via WebAssembly, plus bare-metal guest programs (and, eventually, an OS)
that boot on it.

```
core/    emulator core: CPU (RV64IMAC + Zicsr), bus, UART, ELF loader
cli/     native runner, the fast way to develop and debug
wasm/    wasm-bindgen wrapper around core
web/     Vite + TypeScript UI, rioterm terminal, emulator in a Web Worker
guest/   programs that run *inside* the emulator (riscv64gc-unknown-none-elf)
```

The memory map copies QEMU's `virt` machine, so every guest also runs on
`qemu-system-riscv64`. Use that to check behaviour when something looks off.

## Quick start

```bash
rustup target add riscv64gc-unknown-none-elf wasm32-unknown-unknown
make run     # native: boots the guest shell in your terminal
make dev     # browser: http://localhost:5173
make qemu    # same guest on QEMU (Ctrl-A X to quit)
make test    # unit tests
```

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
into `tests/riscv-tests/` and builds the physical-memory (`p`) environment.
Tests report results through the HTIF `tohost` word, which the loader finds in
the ELF symbol table. `target/release/riscv-tests <dir> [filter]` runs them:

```
✔ rv64mi    17/17
✔ rv64ua    19/19
✔ rv64uc     1/1
✔ rv64ui    54/54
✔ rv64um    13/13

104/104 passed
```

Add `rv64si` to `SUITES` once S-mode exists (milestone 3).

## Roadmap

| # | Milestone | Status |
|---|-----------|--------|
| 1 | RV64I + M + A + C, UART, test finisher, ELF loading, bare-metal Rust guest | ✅ |
| 2 | Official `riscv-tests` (rv64ui/um/ua/uc/mi): CSR privilege checks, WARL `mstatus`, U-mode | ✅ |
| 3 | S-mode, trap delegation (`medeleg`/`mideleg`), `sret`, `rv64si` tests | ⬜ |
| 4 | CLINT timer + PLIC, UART interrupts, preemptive scheduling in a guest kernel | ⬜ |
| 5 | Sv39 MMU + TLB | ⬜ |
| 6 | virtio-blk → boot **xv6-riscv** | ⬜ |
| 7 | F/D floating point, device tree, OpenSBI → boot **Linux** | ⬜ |
| 8 | Framebuffer / virtio-gpu, input, networking, a JIT | ⬜ |
