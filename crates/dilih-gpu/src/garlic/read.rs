//! Reads of garlic memory on the card through the card (`DILIH_GARLIC_CARD`): a copy on a copy
//! queue of our own into read-back memory, waited for, then read from there at the PC's memory
//! speed. A CPU load through the BAR reads 0.01 GB/s; this is the only way the layer reads the
//! region.
//!
//! shortcut: one reader at a time (a lock), and a read does not wait for writes of submissions
//! still on the card (the CPU read it replaces did not either); the contributed module's
//! register of writes in flight and its pool of readers are the next step if the line shows
//! reads waiting on each other.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::{REGION, covers};

/// The largest piece one copy reads back, and the read-back buffer's largest size.
const MOST_READ: usize = 64 << 20;
/// How long a read waits for the card, in milliseconds.
const WAIT_MS: u32 = 2_000;

/// Since the last line: reads, their bytes, their microseconds, those that failed.
pub(super) static READS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

struct Reader {
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    value: u64,
    event: HANDLE,
    /// The read-back buffer, mapped for good, and its size.
    back: Option<(ID3D12Resource, *const u8, usize)>,
}

// SAFETY: D3D12 objects are free-threaded; the reader is used under [`READER`]'s lock alone.
unsafe impl Send for Reader {}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: our own event, closed once; nothing waits on it any more.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

static READER: Mutex<Option<Reader>> = Mutex::new(None);

fn make(device: &ID3D12Device) -> windows::core::Result<Reader> {
    // SAFETY: plain creation of objects of our own.
    unsafe {
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() })?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
        list.Close()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        crate::host::name(&queue, || "garlic memory reads (DILIH_GARLIC_CARD)".to_owned());
        Ok(Reader { queue, allocator, list, fence, value: 0, event, back: None })
    }
}

/// Waits up to [`WAIT_MS`] for `fence` to reach `value`.
fn wait(fence: &ID3D12Fence, value: u64, event: HANDLE) -> bool {
    // SAFETY: a live fence and our own event.
    unsafe { fence.GetCompletedValue() >= value || fence.SetEventOnCompletion(value, event).is_ok() && WaitForSingleObject(event, WAIT_MS).0 == 0 }
}

/// Signals a fence of its own behind all work sent to `queue` so far and waits for it.
pub(super) fn signal_and_wait(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> windows::core::Result<()> {
    // SAFETY: plain creation, a signal of our own fence, our own event closed once.
    unsafe {
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        queue.Signal(&fence, 1)?;
        let reached = wait(&fence, 1, event);
        if reached {
            let _ = CloseHandle(event);
            Ok(())
        } else {
            // (The event too: the fence may still set it.)
            std::mem::forget(fence);
            Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))
        }
    }
}

impl Reader {
    /// The read-back buffer of `len` bytes or more, made or grown.
    fn back(&mut self, device: &ID3D12Device, len: usize) -> windows::core::Result<*const u8> {
        if let Some((_, data, size)) = &self.back
            && *size >= len
        {
            return Ok(*data);
        }
        let size = len.next_power_of_two().clamp(1 << 20, MOST_READ);
        let mut made: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation; a read-back buffer stays mapped for its life.
        unsafe {
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC { Width: size as u64, Flags: D3D12_RESOURCE_FLAG_NONE, ..super::buffer_desc(0) },
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut made,
            )?;
            let made = made.ok_or_else(windows::core::Error::empty)?;
            made.Map(0, None, Some(&mut data))?;
            self.back = Some((made, data.cast_const().cast(), size));
        }
        Ok(data.cast_const().cast())
    }

    /// Copies `dst.len()` bytes of `buffer` from `offset` into `dst` through the card.
    fn fetch(&mut self, device: &ID3D12Device, buffer: &ID3D12Resource, offset: u64, dst: &mut [u8]) -> windows::core::Result<bool> {
        for (k, part) in dst.chunks_mut(MOST_READ).enumerate() {
            let data = self.back(device, part.len())?;
            let back = self.back.as_ref().map(|b| b.0.clone()).ok_or_else(windows::core::Error::empty)?;
            self.value += 1;
            // SAFETY: our own list and queue, one copy at a time under the reader's lock; both
            // ranges inside their buffers.
            unsafe {
                self.allocator.Reset()?;
                self.list.Reset(&self.allocator, None)?;
                self.list.CopyBufferRegion(&back, 0, buffer, offset + (k * MOST_READ) as u64, part.len() as u64);
                self.list.Close()?;
                self.queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&self.list)?)]);
                self.queue.Signal(&self.fence, self.value)?;
            }
            if !wait(&self.fence, self.value, self.event) {
                return Ok(false);
            }
            // SAFETY: the copy is done; the read-back buffer holds `part.len()` bytes.
            unsafe { std::ptr::copy_nonoverlapping(data, part.as_mut_ptr(), part.len()) };
        }
        Ok(true)
    }
}

/// [`Reader::fetch`] under the reader's lock, the reader made on first use. A reader that timed
/// out is left to the card (it may still copy into its buffer) and a new one made next time.
pub(super) fn fetch(buffer: &ID3D12Resource, offset: u64, dst: &mut [u8]) -> bool {
    let Some(host) = crate::host::host() else {
        return false;
    };
    let began = Instant::now();
    let mut reader = READER.lock().unwrap_or_else(|e| e.into_inner());
    if reader.is_none() {
        *reader = make(&host.device).ok();
    }
    let done = match reader.as_mut().map(|r| r.fetch(&host.device, buffer, offset, dst)) {
        Some(Ok(true)) => true,
        Some(Ok(false)) => {
            std::mem::forget(reader.take());
            false
        }
        _ => false,
    };
    drop(reader);
    READS[0].fetch_add(1, Ordering::Relaxed);
    READS[1].fetch_add(dst.len() as u64, Ordering::Relaxed);
    READS[2].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    READS[3].fetch_add(u64::from(!done), Ordering::Relaxed);
    done
}

/// Reads `dst.len()` bytes of title memory at `at` through the card where all of them lie in
/// garlic memory on the card; false (nothing read) elsewhere, or where the card did not answer.
pub(crate) fn read(at: usize, dst: &mut [u8]) -> bool {
    if !covers(at, dst.len()) {
        return false;
    }
    let Some(region) = REGION.get() else {
        return false;
    };
    fetch(&region.buffer, (at - region.at) as u64, dst)
}
