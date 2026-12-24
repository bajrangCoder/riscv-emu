//! A linear framebuffer in its own memory region (not DRAM), described to
//! the guest as a `simple-framebuffer`. 32 bits per pixel, `0x00RRGGBB`.

pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 480;
pub const SIZE: usize = WIDTH * HEIGHT * 4;

pub struct Framebuffer {
    pub pixels: Vec<u8>,
    /// Written since the host last looked.
    dirty: bool,
}

impl Default for Framebuffer {
    fn default() -> Self {
        Framebuffer { pixels: vec![0; SIZE], dirty: false }
    }
}

impl Framebuffer {
    pub fn read(&self, offset: usize, size: u8) -> Option<u64> {
        let bytes = self.pixels.get(offset..offset + size as usize)?;
        Some(bytes.iter().rev().fold(0, |v, &b| v << 8 | b as u64))
    }

    pub fn write(&mut self, offset: usize, size: u8, value: u64) -> Option<()> {
        let n = size as usize;
        self.pixels.get_mut(offset..offset + n)?.copy_from_slice(&value.to_le_bytes()[..n]);
        self.dirty = true;
        Some(())
    }

    /// Whether anything was drawn since the last call.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
}
