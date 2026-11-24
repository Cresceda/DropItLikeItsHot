//! Allocation-failure diagnostics without allocating memory themselves.
use std::ffi::c_void;
use std::fmt::{self, Write};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetStdHandle(which: u32) -> *mut c_void;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn WriteFile(handle: *mut c_void, data: *const u8, size: u32, written: *mut u32, overlapped: *mut c_void) -> i32;
    fn RtlCaptureStackBackTrace(skip: u32, count: u32, frames: *mut *mut c_void, hash: *mut u32) -> u16;
}

struct Buffer {
    bytes: [u8; 2048],
    used: usize,
}

impl Write for Buffer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.used.checked_add(text.len()).filter(|&n| n <= self.bytes.len()).ok_or(fmt::Error)?;
        self.bytes[self.used..end].copy_from_slice(text.as_bytes());
        self.used = end;
        Ok(())
    }
}

pub(crate) fn failed(size: usize) {
    let mut frames = [std::ptr::null_mut(); 32];
    let mut buffer = Buffer { bytes: [0; 2048], used: 0 };
    // SAFETY: fixed stack buffers; these kernel calls do not depend on the Rust allocator.
    unsafe {
        let count = RtlCaptureStackBackTrace(0, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut());
        let base = GetModuleHandleW(std::ptr::null()) as usize;
        let _ = writeln!(buffer, "ProjectAmericas allocation failure: {size} bytes; executable base {base:#x}");
        for frame in &frames[..count as usize] {
            let address = *frame as usize;
            let _ = writeln!(buffer, "  {address:#x} (executable RVA {:#x})", address.wrapping_sub(base));
        }
        let mut written = 0;
        let _ = WriteFile(GetStdHandle(-12i32 as u32), buffer.bytes.as_ptr(), buffer.used as u32, &mut written, std::ptr::null_mut());
    }
}
