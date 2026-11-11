//! Sv39 virtual memory: three-level page-table walk, permission checks,
//! hardware-managed A/D bits, and a direct-mapped TLB.
//!
//! Translation applies when `satp.MODE = Sv39` and the effective privilege
//! is S or U. For loads and stores, M-mode with `mstatus.MPRV` set uses
//! `mstatus.MPP` instead.

use crate::cpu::{Cpu, MODE_MACHINE, MODE_USER};
use crate::csr;
use crate::trap::Exception;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Fetch,
    Load,
    Store,
}

impl Access {
    fn page_fault(self, va: u64) -> Exception {
        match self {
            Access::Fetch => Exception::InstructionPageFault(va),
            Access::Load => Exception::LoadPageFault(va),
            Access::Store => Exception::StorePageFault(va),
        }
    }

    pub fn access_fault(self, va: u64) -> Exception {
        match self {
            Access::Fetch => Exception::InstructionAccessFault(va),
            Access::Load => Exception::LoadAccessFault(va),
            Access::Store => Exception::StoreAccessFault(va),
        }
    }
}

pub const PTE_V: u64 = 1 << 0;
pub const PTE_R: u64 = 1 << 1;
pub const PTE_W: u64 = 1 << 2;
pub const PTE_X: u64 = 1 << 3;
pub const PTE_U: u64 = 1 << 4;
pub const PTE_A: u64 = 1 << 6;
pub const PTE_D: u64 = 1 << 7;
const PPN_MASK: u64 = (1 << 44) - 1;
const PAGE_SHIFT: u64 = 12;
const PAGE_OFFSET: u64 = (1 << PAGE_SHIFT) - 1;

// ---- TLB ------------------------------------------------------------------------

const TLB_SIZE: usize = 256;
const INVALID: u64 = u64::MAX;

#[derive(Clone, Copy)]
struct TlbEntry {
    /// Full virtual page number (va >> 12), or INVALID.
    vpn: u64,
    /// Physical 4 KiB frame number (superpages are cached one 4 KiB slice at a time).
    frame: u64,
    /// The leaf PTE's flag bits as last written (A always set; D maybe).
    pte: u64,
}

pub struct Tlb {
    entries: Box<[TlbEntry; TLB_SIZE]>,
    pub hits: u64,
    pub misses: u64,
}

impl Default for Tlb {
    fn default() -> Self {
        Tlb { entries: Box::new([TlbEntry { vpn: INVALID, frame: 0, pte: 0 }; TLB_SIZE]), hits: 0, misses: 0 }
    }
}

impl Tlb {
    /// `sfence.vma` and `satp` writes. We ignore ASIDs and flush everything.
    pub fn flush(&mut self) {
        for e in self.entries.iter_mut() {
            e.vpn = INVALID;
        }
    }

    #[inline(always)]
    fn slot(vpn: u64) -> usize {
        (vpn as usize) & (TLB_SIZE - 1)
    }
}

/// Whether a leaf PTE allows this access at this privilege.
#[inline(always)]
fn permits(pte: u64, access: Access, mode: u8, mstatus: u64) -> bool {
    let kind_ok = match access {
        Access::Fetch => pte & PTE_X != 0,
        // MXR: "make executable readable"
        Access::Load => pte & PTE_R != 0 || (mstatus & csr::MSTATUS_MXR != 0 && pte & PTE_X != 0),
        Access::Store => pte & PTE_W != 0,
    };
    if !kind_ok {
        return false;
    }
    let user_page = pte & PTE_U != 0;
    if mode == MODE_USER {
        user_page
    } else {
        // S-mode never executes user pages; it may load/store them only with SUM.
        !user_page || (access != Access::Fetch && mstatus & csr::MSTATUS_SUM != 0)
    }
}

impl Cpu {
    /// Privilege an access is checked against (MPRV applies to loads/stores only).
    #[inline(always)]
    fn effective_mode(&self, access: Access) -> u8 {
        let ms = self.csr.raw(csr::MSTATUS);
        if access != Access::Fetch && self.mode == MODE_MACHINE && ms & csr::MSTATUS_MPRV != 0 {
            ((ms & csr::MSTATUS_MPP) >> 11) as u8
        } else {
            self.mode
        }
    }

    /// Recompute the cached translation switches. Call after any change to
    /// satp, mstatus (MPRV/MPP) or the privilege mode.
    pub fn update_paging(&mut self) {
        let sv39 = self.csr.raw(csr::SATP) >> 60 == csr::SATP_MODE_SV39;
        self.xlate_fetch = sv39 && self.mode != MODE_MACHINE;
        self.xlate_data = sv39 && self.effective_mode(Access::Load) != MODE_MACHINE;
    }

    /// Virtual -> physical address. Inlined: with paging off it's one flag test.
    #[inline(always)]
    pub fn translate(&mut self, va: u64, access: Access) -> Result<u64, Exception> {
        let on = if access == Access::Fetch { self.xlate_fetch } else { self.xlate_data };
        if !on {
            return Ok(va);
        }
        self.translate_paged(va, access)
    }

    /// TLB lookup, then a page-table walk on a miss.
    #[inline(never)]
    fn translate_paged(&mut self, va: u64, access: Access) -> Result<u64, Exception> {
        let mode = self.effective_mode(access);
        let vpn = va >> PAGE_SHIFT;
        let e = self.tlb.entries[Tlb::slot(vpn)];
        if e.vpn == vpn
            && permits(e.pte, access, mode, self.csr.raw(csr::MSTATUS))
            && !(access == Access::Store && e.pte & PTE_D == 0)
        {
            self.tlb.hits += 1;
            return Ok(e.frame << PAGE_SHIFT | va & PAGE_OFFSET);
        }
        // Miss, permission failure (the walk reports the right fault), or a
        // first store to a clean page (the walk sets D).
        self.walk(va, access, mode)
    }

    #[cold]
    fn walk(&mut self, va: u64, access: Access, mode: u8) -> Result<u64, Exception> {
        self.tlb.misses += 1;
        let fault = access.page_fault(va);
        // Bits 63:39 must equal bit 38.
        if ((va as i64) << 25 >> 25) as u64 != va {
            return Err(fault);
        }
        let mstatus = self.csr.raw(csr::MSTATUS);
        let mut table = (self.csr.raw(csr::SATP) & PPN_MASK) << PAGE_SHIFT;

        for level in (0..3u64).rev() {
            let index = (va >> (PAGE_SHIFT + 9 * level)) & 0x1ff;
            let pte_addr = table + index * 8;
            let pte = self.bus.load(pte_addr, 8).map_err(|_| access.access_fault(va))?;

            // Invalid, W-without-R (reserved), or reserved/PBMT/NAPOT bits set.
            if pte & PTE_V == 0 || (pte & PTE_R == 0 && pte & PTE_W != 0) || pte >> 54 != 0 {
                return Err(fault);
            }
            let ppn = (pte >> 10) & PPN_MASK;
            if pte & (PTE_R | PTE_X) == 0 {
                // Pointer to the next level.
                if level == 0 {
                    return Err(fault);
                }
                table = ppn << PAGE_SHIFT;
                continue;
            }

            // Leaf.
            if !permits(pte, access, mode, mstatus) {
                return Err(fault);
            }
            let superpage_mask = (1u64 << (9 * level)) - 1;
            if ppn & superpage_mask != 0 {
                return Err(fault); // misaligned superpage
            }
            // Hardware A/D update (Svadu-style), only after the checks pass.
            let mut updated = pte | PTE_A;
            if access == Access::Store {
                updated |= PTE_D;
            }
            if updated != pte {
                self.bus.store(pte_addr, 8, updated).map_err(|_| access.access_fault(va))?;
            }
            let frame = ppn | ((va >> PAGE_SHIFT) & superpage_mask);
            let vpn = va >> PAGE_SHIFT;
            self.tlb.entries[Tlb::slot(vpn)] = TlbEntry { vpn, frame, pte: updated };
            return Ok(frame << PAGE_SHIFT | va & PAGE_OFFSET);
        }
        Err(fault)
    }

    /// Load through the MMU.
    #[inline(always)]
    pub fn read(&mut self, va: u64, size: u8) -> Result<u64, Exception> {
        if va & PAGE_OFFSET > PAGE_OFFSET + 1 - size as u64 {
            return self.read_split(va, size);
        }
        let pa = self.translate(va, Access::Load)?;
        self.bus.load(pa, size).map_err(|_| Exception::LoadAccessFault(va))
    }

    /// Store through the MMU.
    #[inline(always)]
    pub fn write(&mut self, va: u64, size: u8, value: u64) -> Result<(), Exception> {
        if va & PAGE_OFFSET > PAGE_OFFSET + 1 - size as u64 {
            return self.write_split(va, size, value);
        }
        let pa = self.translate(va, Access::Store)?;
        self.bus.store(pa, size, value).map_err(|_| Exception::StoreAccessFault(va))
    }

    /// A misaligned load that straddles a page boundary: byte by byte.
    #[cold]
    #[inline(never)]
    fn read_split(&mut self, va: u64, size: u8) -> Result<u64, Exception> {
        let mut v = 0;
        for i in 0..size as u64 {
            let a = va.wrapping_add(i);
            let pa = self.translate(a, Access::Load)?;
            v |= self.bus.load(pa, 1).map_err(|_| Exception::LoadAccessFault(a))? << (8 * i);
        }
        Ok(v)
    }

    /// A straddling store: check both pages before writing anything.
    #[cold]
    #[inline(never)]
    fn write_split(&mut self, va: u64, size: u8, value: u64) -> Result<(), Exception> {
        self.translate(va, Access::Store)?;
        self.translate(va.wrapping_add(size as u64 - 1), Access::Store)?;
        for i in 0..size as u64 {
            let a = va.wrapping_add(i);
            let pa = self.translate(a, Access::Store)?;
            self.bus.store(pa, 1, value >> (8 * i)).map_err(|_| Exception::StoreAccessFault(a))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{Bus, DRAM_BASE};
    use crate::cpu::{MODE_SUPERVISOR, MODE_USER};

    const ROOT: u64 = DRAM_BASE + 0x1_0000;
    const L1: u64 = DRAM_BASE + 0x1_1000;
    const L0: u64 = DRAM_BASE + 0x1_2000;
    const FRAME: u64 = DRAM_BASE + 0x2_0000;
    const VA: u64 = 0x4000_1000; // VPN2 = 1, VPN1 = 0, VPN0 = 1

    fn pointer(table: u64) -> u64 {
        (table >> 12) << 10 | PTE_V
    }

    /// A CPU with VA -> FRAME mapped by a leaf with `flags`, paging on, in `mode`.
    fn setup(flags: u64, mode: u8) -> Cpu {
        let mut cpu = Cpu::new(Bus::new(1 << 20));
        cpu.bus.store(ROOT + 8, 8, pointer(L1)).unwrap();
        cpu.bus.store(L1, 8, pointer(L0)).unwrap();
        cpu.bus.store(L0 + 8, 8, (FRAME >> 12) << 10 | flags | PTE_V).unwrap();
        cpu.csr.set_raw(csr::SATP, 8 << 60 | ROOT >> 12);
        cpu.mode = mode;
        cpu.update_paging();
        cpu
    }

    fn leaf(cpu: &mut Cpu) -> u64 {
        cpu.bus.load(L0 + 8, 8).unwrap()
    }

    #[test]
    fn user_page_translates_and_sets_a_then_d() {
        let mut cpu = setup(PTE_R | PTE_W | PTE_U, MODE_USER);
        assert_eq!(cpu.translate(VA + 0x123, Access::Load), Ok(FRAME + 0x123));
        assert_eq!(leaf(&mut cpu) & (PTE_A | PTE_D), PTE_A, "load sets A only");
        cpu.write(VA, 8, 0xdead_beef).unwrap();
        assert_eq!(leaf(&mut cpu) & PTE_D, PTE_D, "first store sets D (through the TLB)");
        assert_eq!(cpu.bus.load(FRAME, 8).unwrap(), 0xdead_beef);
    }

    #[test]
    fn user_cannot_touch_supervisor_pages() {
        let mut cpu = setup(PTE_R | PTE_W | PTE_X, MODE_USER);
        assert_eq!(cpu.translate(VA, Access::Load), Err(Exception::LoadPageFault(VA)));
        assert_eq!(cpu.translate(VA, Access::Fetch), Err(Exception::InstructionPageFault(VA)));
        assert_eq!(leaf(&mut cpu) & PTE_A, 0, "no A update on a failed access");
    }

    #[test]
    fn supervisor_needs_sum_for_user_pages_and_never_executes_them() {
        let mut cpu = setup(PTE_R | PTE_W | PTE_X | PTE_U, MODE_SUPERVISOR);
        assert_eq!(cpu.translate(VA, Access::Load), Err(Exception::LoadPageFault(VA)));
        cpu.csr.set_raw(csr::MSTATUS, csr::MSTATUS_SUM);
        assert_eq!(cpu.translate(VA, Access::Load), Ok(FRAME));
        assert_eq!(cpu.translate(VA, Access::Fetch), Err(Exception::InstructionPageFault(VA)));
    }

    #[test]
    fn mxr_makes_execute_only_pages_readable() {
        let mut cpu = setup(PTE_X, MODE_SUPERVISOR);
        assert_eq!(cpu.translate(VA, Access::Load), Err(Exception::LoadPageFault(VA)));
        cpu.csr.set_raw(csr::MSTATUS, csr::MSTATUS_MXR);
        assert_eq!(cpu.translate(VA, Access::Load), Ok(FRAME));
        assert_eq!(cpu.translate(VA, Access::Store), Err(Exception::StorePageFault(VA)));
    }

    #[test]
    fn write_only_pte_is_reserved() {
        let mut cpu = setup(PTE_W | PTE_U, MODE_USER);
        assert_eq!(cpu.translate(VA, Access::Store), Err(Exception::StorePageFault(VA)));
    }

    #[test]
    fn non_canonical_address_faults() {
        let mut cpu = setup(PTE_R | PTE_U, MODE_USER);
        let bad = VA | 1 << 40; // bit 40 set but bit 38 clear
        assert_eq!(cpu.translate(bad, Access::Load), Err(Exception::LoadPageFault(bad)));
    }

    #[test]
    fn misaligned_superpage_faults() {
        let mut cpu = setup(PTE_R | PTE_U, MODE_USER);
        // Make the L1 entry a 2 MiB leaf whose PPN isn't 2 MiB aligned.
        cpu.bus.store(L1, 8, ((FRAME + 0x1000) >> 12) << 10 | PTE_R | PTE_U | PTE_V).unwrap();
        cpu.tlb.flush();
        assert_eq!(cpu.translate(VA, Access::Load), Err(Exception::LoadPageFault(VA)));
    }

    #[test]
    fn superpage_maps_the_whole_region() {
        let mut cpu = setup(PTE_R | PTE_U, MODE_USER);
        cpu.bus.store(L1, 8, (DRAM_BASE >> 12) << 10 | PTE_R | PTE_U | PTE_V).unwrap();
        cpu.tlb.flush();
        assert_eq!(cpu.translate(VA + 0x5678, Access::Load), Ok(DRAM_BASE + 0x1000 + 0x5678));
    }

    #[test]
    fn tlb_keeps_old_mapping_until_sfence() {
        let mut cpu = setup(PTE_R | PTE_U, MODE_USER);
        assert_eq!(cpu.translate(VA, Access::Load), Ok(FRAME));
        cpu.bus.store(L0 + 8, 8, ((FRAME + 0x1000) >> 12) << 10 | PTE_R | PTE_U | PTE_V).unwrap();
        assert_eq!(cpu.translate(VA, Access::Load), Ok(FRAME), "stale until sfence.vma");
        cpu.tlb.flush();
        assert_eq!(cpu.translate(VA, Access::Load), Ok(FRAME + 0x1000));
    }

    #[test]
    fn mprv_makes_machine_mode_loads_use_mpp() {
        let mut cpu = setup(PTE_R | PTE_U, crate::cpu::MODE_MACHINE);
        assert_eq!(cpu.translate(VA, Access::Load), Ok(VA), "M-mode is untranslated");
        cpu.csr.set_raw(csr::MSTATUS, csr::MSTATUS_MPRV); // MPP = 0 (U)
        cpu.update_paging();
        assert_eq!(cpu.translate(VA, Access::Load), Ok(FRAME));
        assert_eq!(cpu.translate(VA, Access::Fetch), Ok(VA), "MPRV never affects fetches");
    }

    #[test]
    fn straddling_store_checks_both_pages_first() {
        let mut cpu = setup(PTE_R | PTE_W | PTE_U, MODE_USER); // next page unmapped
        let va = VA + 0xffc;
        assert_eq!(cpu.write(va, 8, u64::MAX), Err(Exception::StorePageFault(va + 7)));
        assert_eq!(cpu.bus.load(FRAME + 0xffc, 4).unwrap(), 0, "nothing written");
    }
}
