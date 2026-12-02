//! (`VICTORY_HW_RT`) Darner's page map of title memory, as far as `crate::hwrt` names it: DILIH
//! has none, so it is off and declaring is a no-op.

/// Pages that hold an acceleration structure.
pub(crate) const ACCEL: u8 = 1;

/// Whether the page map is kept (never, here).
pub(crate) fn on() -> bool {
    false
}

/// Notes `[at, at + len)` as `kind` (no-op).
pub(crate) fn declare(_at: u64, _len: u64, _kind: u8) {}

/// Forgets `[at, at + len)` (no-op).
pub(crate) fn undeclare(_at: u64, _len: u64) {}
