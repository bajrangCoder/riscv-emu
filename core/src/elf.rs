//! Just enough ELF64 to load a statically linked RISC-V executable.

use crate::bus::Bus;

const PT_LOAD: u32 = 1;
const EM_RISCV: u16 = 0xf3;

pub fn is_elf(image: &[u8]) -> bool {
    image.len() >= 4 && &image[..4] == b"\x7fELF"
}

fn u16_at(b: &[u8], o: usize) -> Result<u16, String> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes(s.try_into().unwrap())).ok_or("truncated ELF".into())
}
fn u32_at(b: &[u8], o: usize) -> Result<u32, String> {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or("truncated ELF".into())
}
fn u64_at(b: &[u8], o: usize) -> Result<u64, String> {
    b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap())).ok_or("truncated ELF".into())
}

/// Look up a symbol's value in the ELF's static symbol table.
pub fn symbol(image: &[u8], name: &str) -> Option<u64> {
    const SHT_SYMTAB: u32 = 2;
    let shoff = u64_at(image, 40).ok()? as usize;
    let shentsize = u16_at(image, 58).ok()? as usize;
    let shnum = u16_at(image, 60).ok()? as usize;
    let section = |i: usize| shoff + i * shentsize;

    for i in 0..shnum {
        let sh = section(i);
        if u32_at(image, sh + 4).ok()? != SHT_SYMTAB {
            continue;
        }
        let off = u64_at(image, sh + 24).ok()? as usize;
        let size = u64_at(image, sh + 32).ok()? as usize;
        let entsize = (u64_at(image, sh + 56).ok()? as usize).max(24);
        let strtab = section(u32_at(image, sh + 40).ok()? as usize);
        let str_off = u64_at(image, strtab + 24).ok()? as usize;

        for sym in (off..off + size).step_by(entsize) {
            let name_off = str_off + u32_at(image, sym).ok()? as usize;
            let bytes = image.get(name_off..)?;
            let end = bytes.iter().position(|&b| b == 0)?;
            if &bytes[..end] == name.as_bytes() {
                return u64_at(image, sym + 8).ok();
            }
        }
    }
    None
}

/// Copy every PT_LOAD segment to its physical address. Returns the entry point.
pub fn load(image: &[u8], bus: &mut Bus) -> Result<u64, String> {
    if image.get(4) != Some(&2) {
        return Err("not a 64-bit ELF".into());
    }
    if image.get(5) != Some(&1) {
        return Err("not a little-endian ELF".into());
    }
    if u16_at(image, 18)? != EM_RISCV {
        return Err("not a RISC-V ELF".into());
    }
    let entry = u64_at(image, 24)?;
    let phoff = u64_at(image, 32)? as usize;
    let phentsize = u16_at(image, 54)? as usize;
    let phnum = u16_at(image, 56)? as usize;

    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        if u32_at(image, ph)? != PT_LOAD {
            continue;
        }
        let offset = u64_at(image, ph + 8)? as usize;
        let paddr = u64_at(image, ph + 24)?;
        let filesz = u64_at(image, ph + 32)? as usize;
        let memsz = u64_at(image, ph + 40)? as usize;
        let data = image.get(offset..offset + filesz).ok_or("segment past end of file")?;
        bus.write_bytes(paddr, data)?;
        if memsz > filesz {
            bus.write_bytes(paddr + filesz as u64, &vec![0; memsz - filesz])?;
        }
    }
    Ok(entry)
}
