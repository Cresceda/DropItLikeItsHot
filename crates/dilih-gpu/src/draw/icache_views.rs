//! (`DILIH_ICACHE_TRACE`, `DILIH_ICACHE_BARRIER`; `crate::icache`) The buffer views a dispatch of
//! the irradiance cache's chain was bound with, and the barriers around its dispatches.

use dilih_shader::{ResourceType, RootType};

use super::{HostPipeline, Root, State};
use crate::host::HostList;
use crate::icache::{Role, ViewNote};

impl State {
    /// The shader and unordered access buffer views `p`'s program reads through its tables and
    /// root views, as bound now: title range, host copy, bytes an element.
    pub(super) fn icache_views(&self, p: &HostPipeline) -> Vec<ViewNote> {
        let Some(t) = p.stages.first().map(|s| s.translated()) else { return Vec::new() };
        let roots = self.roots_ref(true);
        t.used
            .iter()
            .filter_map(|u| {
                let write = match u.kind {
                    ResourceType::Uav => true,
                    ResourceType::Srv => false,
                    _ => return None,
                };
                let note = |address, len, copy, element| ViewNote { write, register: u.lower_bound, address, len, copy, element };
                match (u.root, roots.get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let view = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4)?;
                        // (The copy the bind found: made then, so this finds it again.)
                        let (copy, address, len) = crate::descriptor::host::buffer_copy(&view)?;
                        let element = crate::descriptor::host::view_elements(&view).map_or(0, |(stride, raw, format)| {
                            if raw {
                                4
                            } else if stride > 0 {
                                u64::from(stride)
                            } else {
                                crate::resource::element(format).map_or(0, |e| e.0)
                            }
                        });
                        Some(note(address, len, Some(copy.id()), element))
                    }
                    (RootType::Descriptor, Some(Root::View(address))) => {
                        Some(note(*address, 0, crate::shadow::peek(*address, 1).map(|c| c.id()), 0))
                    }
                    _ => None,
                }
            })
            .collect()
    }
}

/// (`DILIH_ICACHE_BARRIER=1`) A UAV barrier for every resource, before or after a dispatch of
/// `role`, where it is one of the cache's passes.
pub(super) fn fence(list: &HostList, role: Role) {
    if crate::icache::barrier(role) {
        // SAFETY: an open list.
        unsafe { list.list.ResourceBarrier(&[crate::dxr_decode::uav_barrier()]) };
    }
}
