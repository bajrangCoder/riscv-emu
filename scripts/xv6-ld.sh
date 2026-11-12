#!/bin/sh
# ld.lld wrapper for building xv6, papering over three GNU ld behaviours xv6
# relies on:
#
#  - user/user.ld has no ENTRY(). GNU ld then falls back to a symbol named
#    `start` (ulib.c's wrapper that calls main and exit); lld doesn't, so
#    entry would silently be 0. Pass -e start for user programs only (the
#    kernel's linker script has its own ENTRY(_entry)).
#  - GNU ld keeps .rodata in the text segment; lld gives it its own segment
#    at an unaligned address, which xv6's exec() rejects (vaddr % PGSIZE).
#    --no-rosegment restores the GNU layout.
#  - forktest is linked with -Ttext 0, below lld's default image base.
extra=""
case " $* " in *" -T user/user.ld "*) extra="-e start --no-rosegment" ;; esac
case " $* " in *" -Ttext 0 "*) extra="$extra --image-base=0 --no-rosegment" ;; esac
exec "${XV6_LLD:-ld.lld}" $extra "$@"
