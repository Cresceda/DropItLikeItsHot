//! The gray stand-ins a texture slot shows while its texture is not there yet (waiting for
//! its upload, not made, let go): one per kind of view, made once.
//!
//! Why every kind (`DILIH_NEUTRAL_ALL_KINDS`, on unless `0`): a null view reads as zeros.
//! A cube or a volume a program samples while its texture is not there read black where a
//! 2D one already read gray, and the title's lighting samples cubes and volumes (sky and
//! reflection cubes, light volumes) in the passes that light what its rays hit: black there
//! is light that a temporal pass then keeps for seconds. With the switch off only 2D views
//! and arrays have a stand-in, as before.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::View;
use crate::host::host;

/// The kinds of view a stand-in is made for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// 1x1: 2D views and arrays.
    Flat,
    /// One texel: 1D views and arrays.
    Line,
    /// 1x1x1: 3D views.
    Volume,
    /// 1x1, six faces: cube views and cube arrays.
    Cube,
}

/// Since the start: slots given a stand-in, by [`Kind`] (2D, 1D, 3D, cube).
pub(crate) static SHOWN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// `DILIH_NEUTRAL_ALL_KINDS` (on unless `0`): 1D, 3D and cube views get a stand-in of
/// their kind too, not a null view.
fn all_kinds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_NEUTRAL_ALL_KINDS"))
}

// The title's view dimensions (its records' second word), as `View` keeps them.
const TEXTURE1D: u32 = 2;
const TEXTURE1D_ARRAY: u32 = 3;
const TEXTURE2D: u32 = 4;
const TEXTURE2D_ARRAY: u32 = 5;
const TEXTURE3D: u32 = 8;
const TEXTURECUBE: u32 = 9;
const TEXTURECUBE_ARRAY: u32 = 10;

/// The stand-in a view of the title's dimension `dimension` gets, if any: 2D views and
/// arrays always; 1D, 3D and cube views with `all`.
pub(super) fn kind_for(dimension: u32, all: bool) -> Option<Kind> {
    match dimension {
        TEXTURE2D | TEXTURE2D_ARRAY => Some(Kind::Flat),
        TEXTURE1D | TEXTURE1D_ARRAY if all => Some(Kind::Line),
        TEXTURE3D if all => Some(Kind::Volume),
        TEXTURECUBE | TEXTURECUBE_ARRAY if all => Some(Kind::Cube),
        _ => None,
    }
}

/// The host view of a stand-in for the title's dimension `dimension` (one level, one
/// layer or cube), of the kind [`kind_for`] gives.
fn desc_for(dimension: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let (view, anonymous) = match dimension {
        TEXTURE2D_ARRAY => (
            D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                    MipLevels: 1,
                    ArraySize: 1,
                    ..Default::default()
                },
            },
        ),
        TEXTURE1D => (
            D3D12_SRV_DIMENSION_TEXTURE1D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture1D: D3D12_TEX1D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        ),
        TEXTURE1D_ARRAY => (
            D3D12_SRV_DIMENSION_TEXTURE1DARRAY,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture1DArray: D3D12_TEX1D_ARRAY_SRV {
                    MipLevels: 1,
                    ArraySize: 1,
                    ..Default::default()
                },
            },
        ),
        TEXTURE3D => (
            D3D12_SRV_DIMENSION_TEXTURE3D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture3D: D3D12_TEX3D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        ),
        TEXTURECUBE => (
            D3D12_SRV_DIMENSION_TEXTURECUBE,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                TextureCube: D3D12_TEXCUBE_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        ),
        TEXTURECUBE_ARRAY => (
            D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV {
                    MipLevels: 1,
                    NumCubes: 1,
                    ..Default::default()
                },
            },
        ),
        _ => (
            D3D12_SRV_DIMENSION_TEXTURE2D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        ),
    };
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: view,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: anonymous,
    }
}

/// The gray (0x80 in every channel) stand-in of `kind`, made once.
pub(super) fn texture(kind: Kind) -> Option<&'static ID3D12Resource> {
    static MADE: [OnceLock<Option<ID3D12Resource>>; 4] = [const { OnceLock::new() }; 4];
    MADE[kind as usize].get_or_init(|| make(kind)).as_ref()
}

/// Makes the stand-in of `kind`: one level of R8G8B8A8 0x80, every face of a cube filled,
/// waited for before it is handed out.
fn make(kind: Kind) -> Option<ID3D12Resource> {
    let (dimension, layers) = match kind {
        Kind::Flat => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 1u16),
        Kind::Line => (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 1),
        Kind::Volume => (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 1),
        Kind::Cube => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 6),
    };
    let host = host()?;
    let device = &host.device;
    let (from, data) = host.upload_buffer(256)?;
    crate::host::vidbook::kind(&from, crate::host::vidbook::Kind::Descriptors);
    // SAFETY: the buffer's mapping; plain creation and recording, waited for before what
    // it names goes.
    unsafe {
        std::ptr::write_bytes(data, 0x80, 256);
        let mut made: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: dimension,
                    Width: 1,
                    Height: 1,
                    DepthOrArraySize: layers,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut made,
            )
            .ok()?;
        let made = made?;
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })
            .ok()?;
        let allocator: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)
            .ok()?;
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)
            .ok()?;
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Width: 1,
                Height: 1,
                Depth: 1,
                RowPitch: 256,
            },
        };
        let source = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&from),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        // Each face of a cube from the same texel (a volume's one slice is one subresource).
        for sub in 0..u32::from(layers) {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&made),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: sub,
                },
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &source, None);
        }
        list.Close().ok()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
        queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&list).ok()?)]);
        queue.Signal(&fence, 1).ok()?;
        // (Without an event: this waits.)
        fence
            .SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default())
            .ok()?;
        if kind != Kind::Flat {
            tracing::info!(
                ?kind,
                "textures: a gray stand-in made for views of this kind (DILIH_NEUTRAL_ALL_KINDS=0: a null view)"
            );
        }
        Some(made)
    }
}

/// Makes the descriptor of a stand-in for a slot of `view` at `at` and returns its texture
/// (to be kept while the slot shows it), if the view's kind has one ([`kind_for`]); else
/// a null view of its kind.
pub(super) fn neutral_for(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<ID3D12Resource> {
    let dimension = match view {
        View::Shader(_, Some(desc)) => desc[1],
        View::Placed(false, resource, desc) if resource[0] != 1 => desc[1],
        _ => 0,
    };
    let made =
        kind_for(dimension, all_kinds()).and_then(|kind| Some((kind, texture(kind)?, host()?)));
    let Some((kind, texture, host)) = made else {
        super::null_for(view, at);
        return None;
    };
    // SAFETY: a slot of our heap, a live texture of the view's kind.
    unsafe {
        host.device
            .CreateShaderResourceView(texture, Some(&desc_for(dimension)), at)
    };
    SHOWN[kind as usize].fetch_add(1, Ordering::Relaxed);
    Some(texture.clone())
}

#[cfg(test)]
mod tests {
    use super::{Kind, kind_for};

    #[test]
    fn every_kind_of_texture_view_has_a_stand_in_with_the_switch() {
        assert_eq!(kind_for(4, true), Some(Kind::Flat));
        assert_eq!(kind_for(5, true), Some(Kind::Flat));
        assert_eq!(kind_for(2, true), Some(Kind::Line));
        assert_eq!(kind_for(3, true), Some(Kind::Line));
        assert_eq!(kind_for(8, true), Some(Kind::Volume));
        assert_eq!(kind_for(9, true), Some(Kind::Cube));
        assert_eq!(kind_for(10, true), Some(Kind::Cube));
        // Buffers and anything unknown: a null view.
        assert_eq!(kind_for(1, true), None);
        assert_eq!(kind_for(0, true), None);
    }

    #[test]
    fn without_the_switch_only_flat_views_have_one() {
        assert_eq!(kind_for(4, false), Some(Kind::Flat));
        assert_eq!(kind_for(5, false), Some(Kind::Flat));
        for dimension in [2, 3, 8, 9, 10] {
            assert_eq!(kind_for(dimension, false), None, "{dimension}");
        }
    }
}
