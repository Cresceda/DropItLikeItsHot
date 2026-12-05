//! (`DILIH_INDIRECT_BATCH=3|4`, `crate::draw::batches`) What shaders of a list were declared to
//! write since its open batched clamp: a record in none of it is as the pass read it. From
//! OP-lite (after ProjectLeonida/mandy 120ffc2a), GPL-3.0-or-later.

use super::HostList;

impl HostList {
    /// A batched clamp was recorded: what shaders are declared to write from here on is noted
    /// for [`HostList::batch_written`].
    pub(crate) fn batch_opened(&self) {
        self.deferred().batch_writes = Some(crate::indirect::batch::WriteLog::default());
    }

    /// Shaders of the list may write `len` bytes from title `address` on.
    pub(crate) fn note_batch_write(&self, address: u64, len: u64) {
        if let Some(log) = &mut self.deferred().batch_writes {
            log.note(address, len);
        }
    }

    /// Whether shaders may have written any of `len` bytes from title `address` on since the
    /// last batched clamp (true if none was noted).
    pub(crate) fn batch_written(&self, address: u64, len: u64) -> bool {
        self.deferred().batch_writes.as_ref().is_none_or(|log| log.touches(address, len))
    }
}
