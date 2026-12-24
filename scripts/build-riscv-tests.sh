#!/usr/bin/env bash
# Fetch and build the official riscv-tests with LLVM clang + ld.lld.
#
#   p env: physical memory, the test runs bare in M/S/U mode.
#   v env: the same user-level tests run in U-mode under a tiny S-mode
#          kernel (env/v/vm.c) with Sv39 paging and demand-faulted pages.
#
# Output: tests/riscv-tests/build/<suite>-<env>-<test>
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="$ROOT/tests/riscv-tests/src"
OUT="$ROOT/tests/riscv-tests/build"
SUITES="${SUITES:-rv64ui rv64um rv64ua rv64uc rv64uf rv64ud rv64mi rv64si}"
V_SUITES="${V_SUITES:-rv64ui rv64um rv64ua rv64uc rv64uf rv64ud}"

CLANG="${CLANG:-}"
if [ -z "$CLANG" ]; then
  for c in /opt/homebrew/opt/llvm/bin/clang /usr/local/opt/llvm/bin/clang clang; do
    if command -v "$c" >/dev/null && "$c" -print-targets 2>/dev/null | grep -q riscv64; then CLANG="$c"; break; fi
  done
fi
[ -n "$CLANG" ] || { echo "need a clang with the RISC-V backend (brew install llvm lld)"; exit 1; }

if [ ! -d "$SRC/.git" ]; then
  git clone --depth 1 --recurse-submodules --shallow-submodules \
    https://github.com/riscv-software-src/riscv-tests.git "$SRC"
fi

mkdir -p "$OUT"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# env/v includes a few libc headers but only needs declarations for the
# functions its own string.c defines. A freestanding target has no libc, so
# provide minimal shims.
mkdir -p "$TMP/include"
cat > "$TMP/include/string.h" <<'EOF'
#pragma once
#include <stddef.h>
void *memcpy(void *dest, const void *src, size_t len);
void *memset(void *dest, int byte, size_t len);
int memcmp(const void *s1, const void *s2, size_t n);
size_t strlen(const char *s);
int strcmp(const char *s1, const char *s2);
char *strcpy(char *dest, const char *src);
long atol(const char *str);
EOF
printf '#pragma once\n' > "$TMP/include/stdio.h"
printf '#pragma once\n' > "$TMP/include/ctype.h"

# Compressed tests need C; everything else is built without it so the 32-bit
# encodings get exercised.
march_for() { if [ "$1" = rv64uc ]; then echo rv64gc; else echo rv64g; fi; }

# riscv_test.h declares the trap handlers .weak and some tests re-declare them
# .global; GNU as accepts that, clang's assembler doesn't. Preprocess, drop the
# redeclaration (a defined weak symbol links the same), then assemble.
preprocess() { # <env> <march> <src> <out.s>
  "$CLANG" --target=riscv64-unknown-elf -march="$2" -mabi=lp64 -E -x assembler-with-cpp \
    -I"$SRC/env/$1" -I"$SRC/isa/macros/scalar" -I"$(dirname "$3")" "$3" \
    | sed -E 's/\.glob[a-z]*[[:space:]]+(m|s)tvec_handler[[:space:]]*;?//' > "$4"
}

LINK=(-static -mcmodel=medany -mno-relax -nostdlib -nostartfiles -fuse-ld=lld)

build_p() { # <suite> <src> <name>
  local march; march=$(march_for "$1")
  preprocess p "$march" "$2" "$TMP/$3.s" &&
    "$CLANG" --target=riscv64-unknown-elf -march="$march" -mabi=lp64 "${LINK[@]}" \
      -T"$SRC/env/p/link.ld" -x assembler "$TMP/$3.s" -o "$OUT/$3"
}

build_v() { # <suite> <src> <name>
  local march entropy obj="$TMP/$3"; march=$(march_for "$1")
  entropy="0x$(printf %s "$3" | (md5sum 2>/dev/null || md5) | cut -c1-7)"
  mkdir -p "$obj"
  # vm.c's inline asm names an F instruction (fssr), so F/D must be enabled
  # to assemble it; -mno-implicit-float stops clang using FP registers itself.
  local cflags=(--target=riscv64-unknown-elf -march=rv64imafd_zicsr_zifencei -mabi=lp64 -mcmodel=medany
    -mno-implicit-float
    -mno-relax -O2 -std=gnu99 -ffreestanding -fno-builtin -DENTROPY="$entropy"
    -I"$SRC/env/v" -I"$SRC/isa/macros/scalar" -isystem "$TMP/include")
  "$CLANG" "${cflags[@]}" -c "$SRC/env/v/vm.c" -o "$obj/vm.o" &&
    "$CLANG" "${cflags[@]}" -c "$SRC/env/v/string.c" -o "$obj/string.o" &&
    "$CLANG" "${cflags[@]}" -c "$SRC/env/v/entry.S" -o "$obj/entry.o" &&
    preprocess v "$march" "$2" "$obj/test.s" &&
    "$CLANG" --target=riscv64-unknown-elf -march="$march" -mabi=lp64 -mno-relax -c -x assembler \
      "$obj/test.s" -o "$obj/test.o" &&
    "$CLANG" --target=riscv64-unknown-elf -march="$march" -mabi=lp64 "${LINK[@]}" \
      -T"$SRC/env/v/link.ld" "$obj"/*.o -o "$OUT/$3"
}

build_suite() { # <env> <suite>
  for src in "$SRC/isa/$2"/*.S; do
    local name="$2-$1-$(basename "$src" .S)"
    rm -f "$OUT/$name.log"
    if ! "build_$1" "$2" "$src" "$name" 2>"$TMP/$name.log"; then
      cp "$TMP/$name.log" "$OUT/$name.log"
      echo "  build failed: $name (see $OUT/$name.log)"
      touch "$TMP/failed"
    fi
  done
}

# One job per suite.
for suite in $SUITES; do build_suite p "$suite" & done
for suite in $V_SUITES; do build_suite v "$suite" & done
wait
[ ! -e "$TMP/failed" ] || exit 1
echo "built $(find "$OUT" -type f ! -name '*.*' | wc -l | tr -d ' ') tests into $OUT"
