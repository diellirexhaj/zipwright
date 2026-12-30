//! libdeflate, the fastest deflate that was measured. The only code in another language.

use std::ffi::{c_int, c_void};
use std::ptr::NonNull;

#[repr(C)]
struct RawCompressor {
    _opaque: [u8; 0],
}
#[repr(C)]
struct RawDecompressor {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    fn libdeflate_alloc_compressor(level: c_int) -> *mut RawCompressor;
    fn libdeflate_free_compressor(c: *mut RawCompressor);
    fn libdeflate_deflate_compress(c: *mut RawCompressor, input: *const c_void, n: usize, out: *mut c_void, room: usize) -> usize;
    fn libdeflate_deflate_compress_bound(c: *mut RawCompressor, n: usize) -> usize;
    fn zipwright_deflate_compress_open(c: *mut RawCompressor, input: *const c_void, n: usize, out: *mut c_void, room: usize) -> usize;
    fn libdeflate_alloc_decompressor() -> *mut RawDecompressor;
    fn libdeflate_free_decompressor(d: *mut RawDecompressor);
    fn libdeflate_deflate_decompress(d: *mut RawDecompressor, input: *const c_void, n: usize, out: *mut c_void, room: usize, written: *mut usize) -> c_int;
}

/// Ends a stream that is made of pieces: an empty last block.
pub const END: [u8; 2] = [0x03, 0x00];

pub struct Compressor(NonNull<RawCompressor>);

// SAFETY: libdeflate keeps everything in the object itself and has no ties to a thread.
unsafe impl Send for Compressor {}

impl Compressor {
    /// `level` from 1 to 12
    pub fn new(level: u8) -> Self {
        // SAFETY: any number is allowed, a wrong one gives null.
        let raw = unsafe { libdeflate_alloc_compressor(level.clamp(1, 12).into()) };
        Self(NonNull::new(raw).expect("memory for the compressor"))
    }

    fn run(&mut self, input: &[u8], open: bool) -> Vec<u8> {
        let f = if open { zipwright_deflate_compress_open } else { libdeflate_deflate_compress };
        // SAFETY: `self.0` is alive.
        let room = unsafe { libdeflate_deflate_compress_bound(self.0.as_ptr(), input.len()) } + 32;
        let mut out: Vec<u8> = Vec::with_capacity(room);
        // SAFETY: both buffers are as long as it is said, and `n` bytes of `out` were written.
        unsafe {
            let n = f(self.0.as_ptr(), input.as_ptr().cast(), input.len(), out.as_mut_ptr().cast(), room);
            assert!(n > 0 && n <= room, "the output has room for the worst case");
            out.set_len(n);
        }
        out
    }

    /// A complete stream
    pub fn whole(&mut self, input: &[u8]) -> Vec<u8> {
        self.run(input, false)
    }

    /// A piece that others can follow. It does not need anything from the pieces before it.
    pub fn piece(&mut self, input: &[u8]) -> Vec<u8> {
        if input.len() < 64 { stored_piece(input) } else { self.run(input, true) }
    }
}

impl Drop for Compressor {
    fn drop(&mut self) {
        // SAFETY: made by libdeflate_alloc_compressor and freed once.
        unsafe { libdeflate_free_compressor(self.0.as_ptr()) }
    }
}

/// A piece without compression, for data that does not get smaller.
pub fn stored_piece(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() + 5 * input.len().div_ceil(65535));
    for block in input.chunks(65535) {
        let n = block.len() as u16;
        out.push(0);
        out.extend(n.to_le_bytes());
        out.extend((!n).to_le_bytes());
        out.extend(block);
    }
    out
}

pub struct Decompressor(NonNull<RawDecompressor>);

// SAFETY: as for the compressor.
unsafe impl Send for Decompressor {}

impl Default for Decompressor {
    fn default() -> Self {
        Self::new()
    }
}

impl Decompressor {
    pub fn new() -> Self {
        // SAFETY: no arguments, null when there is no memory.
        Self(NonNull::new(unsafe { libdeflate_alloc_decompressor() }).expect("memory for the decompressor"))
    }

    /// Fills `out` exactly. False if the stream is damaged or has another length.
    #[must_use]
    pub fn fill(&mut self, input: &[u8], out: &mut [u8]) -> bool {
        // SAFETY: both buffers are as long as it is said. With null for `written`, a stream that
        // does not fill `out` is an error.
        let r = unsafe {
            libdeflate_deflate_decompress(self.0.as_ptr(), input.as_ptr().cast(), input.len(), out.as_mut_ptr().cast(), out.len(), std::ptr::null_mut())
        };
        r == 0
    }
}

impl Drop for Decompressor {
    fn drop(&mut self) {
        // SAFETY: made by libdeflate_alloc_decompressor and freed once.
        unsafe { libdeflate_free_decompressor(self.0.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text, noise and long runs
    fn sample(n: usize) -> Vec<u8> {
        let mut x = 1u32;
        (0..n)
            .map(|i| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                match i / 5000 % 3 {
                    0 => b"the quick brown fox "[i % 20],
                    1 => (x >> 24) as u8,
                    _ => 0,
                }
            })
            .collect()
    }

    #[test]
    fn pieces_make_one_stream() {
        for level in [1, 2, 5, 9, 10, 12] {
            let mut c = Compressor::new(level);
            for size in [1, 63, 64, 65, 1000, 65535, 65536, 300_000, 1 << 20] {
                let data = sample(size * 3 + 17);
                let mut stream = Vec::new();
                for (k, part) in data.chunks(size).enumerate().take(400) {
                    let p = if k % 4 == 3 { stored_piece(part) } else { c.piece(part) };
                    let mut alone = p.clone();
                    alone.extend(END);
                    let mut out = vec![0; part.len()];
                    assert!(Decompressor::new().fill(&alone, &mut out), "level {level}, piece of {size}");
                    assert_eq!(out, part);
                    stream.extend(p);
                }
                stream.extend(END);
                let mut out = vec![0; data.len()];
                assert!(Decompressor::new().fill(&stream, &mut out));
                assert!(out == data);
                // And another program's decoder
                let mut again = Vec::new();
                std::io::Read::read_to_end(&mut flate2::read::DeflateDecoder::new(&stream[..]), &mut again).unwrap();
                assert!(again == data);
            }
        }
    }

    #[test]
    fn damage_is_an_error() {
        let data = sample(100_000);
        let good = Compressor::new(6).whole(&data);
        let mut out = vec![0; data.len()];
        assert!(!Decompressor::new().fill(&good[..good.len() / 2], &mut out));
        assert!(!Decompressor::new().fill(&good, &mut out[1..]));
        assert!(!Decompressor::new().fill(&[], &mut out));
    }
}
