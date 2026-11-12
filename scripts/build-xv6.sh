#!/usr/bin/env bash
# Fetch and build xv6-riscv (MIT's teaching Unix) with LLVM, no GCC needed.
#
# This runs xv6's own Makefile, which on the host:
#   - compiles and runs mkfs (a small C program that builds fs.img)
#   - runs usys.pl (Perl) to generate the syscall stubs
# Everything else it builds is RISC-V code that only runs inside an emulator.
#
# Output: third_party/xv6-riscv/kernel/kernel and third_party/xv6-riscv/fs.img
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="$ROOT/third_party/xv6-riscv"
# Pinned: the version whose hardware needs (Sstc, Svadu, virtio-mmio v2)
# this emulator was built against.
COMMIT=fa2ddcb7ca87a77af579380a6eafd5aff163b44f

LLVM="${LLVM:-}"
if [ -z "$LLVM" ]; then
  for d in /opt/homebrew/opt/llvm/bin /usr/local/opt/llvm/bin; do
    [ -x "$d/clang" ] && LLVM="$d" && break
  done
fi
[ -n "$LLVM" ] || { echo "need LLVM with the RISC-V backend (brew install llvm lld)"; exit 1; }
XV6_LLD="$(command -v ld.lld || echo "$LLVM/ld.lld")"
export XV6_LLD

if [ ! -d "$SRC/.git" ]; then
  git clone -q --depth 1 https://github.com/mit-pdos/xv6-riscv.git "$SRC"
fi
if [ "$(git -C "$SRC" rev-parse HEAD)" != "$COMMIT" ]; then
  git -C "$SRC" fetch -q --depth 1 origin "$COMMIT"
  git -C "$SRC" checkout -q "$COMMIT"
fi

# -mno-relax: lld and GNU-style relaxation of xv6's linker script don't mix.
# lp64 (soft-float ABI): the emulator has no F/D yet, and xv6 never uses floats.
make -C "$SRC" -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" \
  TOOLPREFIX= \
  CC="$LLVM/clang --target=riscv64-unknown-elf -mabi=lp64 -mno-relax" \
  LD="$ROOT/scripts/xv6-ld.sh" \
  OBJCOPY="$LLVM/llvm-objcopy" \
  OBJDUMP="$LLVM/llvm-objdump" \
  kernel/kernel fs.img

ls -l "$SRC/kernel/kernel" "$SRC/fs.img"
