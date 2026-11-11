GUEST_ELF  := guest/hello/target/riscv64gc-unknown-none-elf/release/hello
KERNEL_ELF := guest/kernel/target/riscv64gc-unknown-none-elf/release/kernel
EMU       := target/release/riscv-emu

.PHONY: guest cli run kernel trace qemu qemu-kernel test riscv-tests wasm web-assets dev build clean

## Build the guest programs (bare-metal hello + the mini kernel)
guest:
	cd guest/hello && cargo build --release
	cd guest/kernel && cargo build --release

## Build the native emulator
cli:
	cargo build --release -p riscv-emu-cli

## Run the guest in the native emulator (interactive)
run: guest cli
	$(EMU) $(GUEST_ELF)

## Boot the preemptive mini kernel in the native emulator
kernel: guest cli
	$(EMU) $(KERNEL_ELF)

## Trace the first 200 instructions
trace: guest cli
	$(EMU) $(GUEST_ELF) --trace --max-steps 200

## Run the same guest on QEMU for comparison (Ctrl-A X to quit)
qemu: guest
	qemu-system-riscv64 -machine virt -bios none -nographic -kernel $(GUEST_ELF)

## Same kernel on QEMU
qemu-kernel: guest
	qemu-system-riscv64 -machine virt -bios none -nographic -kernel $(KERNEL_ELF)

## Unit tests
test:
	cargo test -p riscv-emu-core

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
	rm -rf web/src/pkg web/dist web/public/*.elf
