GUEST_ELF  := guest/hello/target/riscv64gc-unknown-none-elf/release/hello
KERNEL_ELF := guest/kernel/target/riscv64gc-unknown-none-elf/release/kernel
DEVICE_ELF := guest/devices/target/riscv64gc-unknown-none-elf/release/devices
XV6        := third_party/xv6-riscv
LINUX      := third_party/linux
LINUX_ARGS := console=tty0 console=ttyS0 fbcon=font:VGA8x8
EMU        := target/release/riscv-emu
# OpenSBI ships with QEMU (brew install qemu); override to use another build.
OPENSBI    ?= $(firstword $(wildcard /opt/homebrew/share/qemu/opensbi-riscv64-generic-fw_dynamic.bin /usr/local/share/qemu/opensbi-riscv64-generic-fw_dynamic.bin /usr/share/qemu/opensbi-riscv64-generic-fw_dynamic.bin))

.PHONY: guest cli run kernel devices qemu-devices xv6 run-xv6 qemu-xv6 linux run-linux qemu-linux trace qemu qemu-kernel test test-jit riscv-tests wasm web-assets dev build clean

## Build the guest programs (bare-metal hello, the mini kernel, the device demo)
guest:
	cd guest/hello && cargo build --release
	cd guest/kernel && cargo build --release
	cd guest/devices && cargo build --release

## Build the native emulator
cli:
	cargo build --release -p riscv-emu-cli

## Run the guest in the native emulator (interactive)
run: guest cli
	$(EMU) $(GUEST_ELF)

## Boot the preemptive mini kernel in the native emulator
kernel: guest cli
	$(EMU) $(KERNEL_ELF)

## Boot the device demo under OpenSBI (S-mode, FP, network, framebuffer)
devices: guest cli
	$(EMU) $(DEVICE_ELF) --bios $(OPENSBI)

## Same demo on QEMU, which has no such framebuffer
qemu-devices: guest
	qemu-system-riscv64 -machine virt -m 128M -nographic -global virtio-mmio.force-legacy=false -kernel $(DEVICE_ELF) \
	  -netdev user,id=n -device virtio-net-device,netdev=n,bus=virtio-mmio-bus.1 \
	  -device virtio-keyboard-device,bus=virtio-mmio-bus.2 -device virtio-tablet-device,bus=virtio-mmio-bus.3

## Trace the first 200 instructions
trace: guest cli
	$(EMU) $(GUEST_ELF) --trace --max-steps 200

## Run the same guest on QEMU for comparison (Ctrl-A X to quit)
qemu: guest
	qemu-system-riscv64 -machine virt -bios none -nographic -kernel $(GUEST_ELF)

## Fetch + build xv6-riscv (kernel + fs.img) with LLVM
xv6:
	./scripts/build-xv6.sh

## Boot xv6 in the native emulator (Ctrl-C to quit)
run-xv6: cli
	$(EMU) $(XV6)/kernel/kernel --disk $(XV6)/fs.img

## Same xv6 on QEMU, for comparison (Ctrl-A X to quit)
qemu-xv6:
	qemu-system-riscv64 -machine virt -bios none -m 128M -smp 1 -nographic -kernel $(XV6)/kernel/kernel \
	  -global virtio-mmio.force-legacy=false \
	  -drive file=$(XV6)/fs.img,if=none,format=raw,id=x0 -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0

## Download + assemble Linux (Alpine kernel and root filesystem, 64 MB)
linux:
	./scripts/build-linux.sh

## Boot Linux in the native emulator (poweroff -f to quit)
run-linux: cli
	$(EMU) $(LINUX)/Image --bios $(OPENSBI) --initrd $(LINUX)/initramfs.cpio.gz --mem 256 --append "$(LINUX_ARGS)"

## Same Linux on QEMU, for comparison (poweroff -f, or Ctrl-A X to quit)
qemu-linux:
	qemu-system-riscv64 -machine virt -m 256M -nographic -global virtio-mmio.force-legacy=false \
	  -kernel $(LINUX)/Image -initrd $(LINUX)/initramfs.cpio.gz -append "console=ttyS0" \
	  -netdev user,id=n -device virtio-net-device,netdev=n -device virtio-keyboard-device -device virtio-tablet-device

## Same kernel on QEMU
qemu-kernel: guest
	qemu-system-riscv64 -machine virt -bios none -nographic -kernel $(KERNEL_ELF)

## Unit tests
test:
	cargo test -p riscv-emu-core

## Check the JIT against the interpreter in Node: riscv-tests + random programs
test-jit: wasm
	node web/test/jit.mjs

## Fetch + build the official riscv-tests (needs Homebrew llvm + lld), then run them all
riscv-tests: cli
	./scripts/build-riscv-tests.sh
	./target/release/riscv-tests tests/riscv-tests/build

## Build the wasm package into web/src/pkg
wasm:
	wasm-pack build wasm --release --target web --out-dir ../web/src/pkg --out-name riscv_emu_wasm

## Wasm package + guest ELF for the web app
web-assets: wasm guest
	mkdir -p web/public
	cp $(GUEST_ELF) web/public/hello.elf
	cp $(KERNEL_ELF) web/public/kernel.elf
	@if [ -n "$(OPENSBI)" ]; then cp "$(OPENSBI)" web/public/opensbi.bin && cp $(DEVICE_ELF) web/public/devices.elf; \
	else echo "(no OpenSBI found: install QEMU or set OPENSBI=... for the device demo and Linux)"; fi
	@if [ -f $(XV6)/kernel/kernel ]; then \
	  cp $(XV6)/kernel/kernel web/public/xv6-kernel.elf && cp $(XV6)/fs.img web/public/xv6-fs.img; \
	else echo "(xv6 not built: run 'make xv6' to add it to the web app)"; fi
	@if [ -f $(LINUX)/Image ]; then \
	  cp $(LINUX)/Image web/public/linux-Image && cp $(LINUX)/initramfs.cpio.gz web/public/linux-initramfs.cpio.gz; \
	else echo "(Linux not built: run 'make linux' to add it to the web app)"; fi

## Start the web app (http://localhost:5173)
dev: web-assets
	cd web && npm install && npm run dev

## Production build into web/dist
build: web-assets
	cd web && npm install && npm run build

clean:
	cargo clean
	cd guest/hello && cargo clean
	cd guest/kernel && cargo clean
	cd guest/devices && cargo clean
	rm -rf web/src/pkg web/dist web/public
