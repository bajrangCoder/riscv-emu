#!/usr/bin/env bash
# Fetch and build the official riscv-tests (physical-memory "p" environment)
# with LLVM clang + ld.lld. Output: tests/riscv-tests/build/<suite>-p-<test>
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="$ROOT/tests/riscv-tests/src"
OUT="$ROOT/tests/riscv-tests/build"
SUITES="${SUITES:-rv64ui rv64um rv64ua rv64uc rv64mi rv64si}"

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
built=0; failed=0
for suite in $SUITES; do
  # Compressed tests need C; everything else is built without it so the
  # 32-bit encodings get exercised.
  march=rv64g; [ "$suite" = rv64uc ] && march=rv64gc
  for src in "$SRC/isa/$suite"/*.S; do
    name="$suite-p-$(basename "$src" .S)"
    flags=(--target=riscv64-unknown-elf -march=$march -mabi=lp64 -mno-relax)
    # riscv_test.h declares the trap handlers .weak and some tests re-declare
    # them .global; GNU as accepts that, clang's assembler doesn't. Preprocess,
    # drop the redeclaration (a defined weak symbol links the same), assemble.
    if "$CLANG" "${flags[@]}" -E -x assembler-with-cpp -I"$SRC/env/p" -I"$SRC/isa/macros/scalar" \
          -I"$(dirname "$src")" "$src" 2>"$OUT/$name.log" \
        | sed -E 's/\.glob[a-z]*[[:space:]]+(m|s)tvec_handler[[:space:]]*;?//' > "$OUT/$name.s" \
      && "$CLANG" "${flags[@]}" -static -mcmodel=medany -nostdlib -nostartfiles -fuse-ld=lld \
          -T"$SRC/env/p/link.ld" -x assembler "$OUT/$name.s" -o "$OUT/$name" 2>>"$OUT/$name.log"; then
      rm -f "$OUT/$name.s"
      rm -f "$OUT/$name.log"; built=$((built + 1))
    else
      echo "  build failed: $name (see $OUT/$name.log)"; failed=$((failed + 1))
    fi
  done
done
echo "built $built tests into $OUT ($failed failed to build)"
