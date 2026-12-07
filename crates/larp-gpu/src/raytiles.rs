//! The title's sort of its volumetric ray tiles (`CS_SortRayTiles`, a1bf269d5b19f025).

#[cfg(test)]
mod tests {
    //! The sort as the host runs it (`LARP_RAY_TILES_DXIL`: its compiled replacement, not part of
    //! the repository), over lists of many lengths and keys: every word must come back once.
    use std::mem::ManuallyDrop;

    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::Interface;

    const ROOM: u32 = 8192;
    /// Heap slots: the counts (raw), A, B (typed), the constants (raw).
    const COUNTS: u32 = 1;
    const LIST_A: u32 = 2;
    const LIST_B: u32 = 3;
    const CONSTS: u32 = 4;
    /// The tables' byte bases (each entry a dword at byte / 32 of t252).
    const TABLE0: u32 = 0;
    const TABLE1: u32 = 32 * 16;

    fn buffer(device: &ID3D12Device, size: u64, kind: D3D12_HEAP_TYPE) -> ID3D12Resource {
        let (state, flags) = match kind {
            D3D12_HEAP_TYPE_UPLOAD => (D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE),
            D3D12_HEAP_TYPE_READBACK => (D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE),
            _ => (
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ),
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: kind,
            ..Default::default()
        };
        let mut made = None;
        // SAFETY: a plain buffer; the descriptions live through the call.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                state,
                None,
                &mut made,
            )
        }
        .unwrap();
        made.unwrap()
    }

    fn write(buffer: &ID3D12Resource, words: &[u32]) {
        let mut p = std::ptr::null_mut();
        // SAFETY: an upload buffer at least as big as the words.
        unsafe {
            buffer.Map(0, None, Some(&mut p)).unwrap();
            std::ptr::copy_nonoverlapping(words.as_ptr(), p.cast::<u32>(), words.len());
            buffer.Unmap(0, None);
        }
    }

    struct Card {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        value: u64,
        root: ID3D12RootSignature,
        pso: ID3D12PipelineState,
        heap: ID3D12DescriptorHeap,
        /// Counts, A, B (card); user data, tables, shifts + constants (upload); words up; words back.
        buffers: Vec<ID3D12Resource>,
    }

    impl Card {
        /// The sort with its lists' views in `format` (the title's: R32_FLOAT).
        fn new(dxil: &[u8], format: DXGI_FORMAT) -> Card {
            // SAFETY: plain creation; every description lives through its call.
            unsafe {
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
                let device = device.unwrap();
                let root_param = |kind, register, space| D3D12_ROOT_PARAMETER {
                    ParameterType: kind,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR {
                            ShaderRegister: register,
                            RegisterSpace: space,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                };
                let params = [
                    root_param(D3D12_ROOT_PARAMETER_TYPE_CBV, 0, 0),
                    root_param(D3D12_ROOT_PARAMETER_TYPE_SRV, 252, 1),
                    root_param(D3D12_ROOT_PARAMETER_TYPE_SRV, 253, 1),
                ];
                let desc = D3D12_ROOT_SIGNATURE_DESC {
                    NumParameters: params.len() as u32,
                    pParameters: params.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
                    ..Default::default()
                };
                let versioned = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
                    Version: D3D_ROOT_SIGNATURE_VERSION_1_0,
                    Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_0: desc },
                };
                let mut blob = None;
                D3D12SerializeVersionedRootSignature(&versioned, &mut blob, None).unwrap();
                let blob = blob.unwrap();
                let root: ID3D12RootSignature = device
                    .CreateRootSignature(
                        0,
                        std::slice::from_raw_parts(
                            blob.GetBufferPointer().cast(),
                            blob.GetBufferSize(),
                        ),
                    )
                    .unwrap();
                let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: ManuallyDrop::new(Some(root.clone())),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: dxil.as_ptr().cast(),
                        BytecodeLength: dxil.len(),
                    },
                    ..Default::default()
                };
                let pso = device.CreateComputePipelineState(&pso_desc).unwrap();
                drop(ManuallyDrop::into_inner(pso_desc.pRootSignature));
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    })
                    .unwrap();
                let allocator: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .unwrap();
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                    .unwrap();
                list.Close().unwrap();
                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 8,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .unwrap();
                let bytes = u64::from(ROOM) * 4;
                let buffers = vec![
                    buffer(&device, bytes, D3D12_HEAP_TYPE_DEFAULT),
                    buffer(&device, bytes, D3D12_HEAP_TYPE_DEFAULT),
                    buffer(&device, bytes, D3D12_HEAP_TYPE_DEFAULT),
                    buffer(&device, 256, D3D12_HEAP_TYPE_UPLOAD),
                    buffer(&device, 4096, D3D12_HEAP_TYPE_UPLOAD),
                    buffer(&device, 16384, D3D12_HEAP_TYPE_UPLOAD),
                    buffer(&device, bytes * 2, D3D12_HEAP_TYPE_UPLOAD),
                    buffer(&device, bytes, D3D12_HEAP_TYPE_READBACK),
                ];
                let step = device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                    as usize;
                let base = heap.GetCPUDescriptorHandleForHeapStart();
                let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: base.ptr + i as usize * step,
                };
                for (slot, b) in [(COUNTS, 0), (LIST_A, 1), (LIST_B, 2)] {
                    let (f, flags) = if slot == COUNTS {
                        (DXGI_FORMAT_R32_TYPELESS, D3D12_BUFFER_UAV_FLAG_RAW)
                    } else {
                        (format, D3D12_BUFFER_UAV_FLAG_NONE)
                    };
                    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: f,
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_UAV {
                                NumElements: ROOM,
                                Flags: flags,
                                ..Default::default()
                            },
                        },
                    };
                    device.CreateUnorderedAccessView(
                        &buffers[b],
                        None::<&ID3D12Resource>,
                        Some(&desc),
                        at(slot),
                    );
                }
                // The constants: a raw view of the shifts' buffer's second half (0x970: c0, c1).
                let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV {
                            FirstElement: 2048,
                            NumElements: 2048,
                            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                device.CreateShaderResourceView(&buffers[5], Some(&srv), at(CONSTS));
                // User data: dwords 4 to 6 are table 0, table 1, the first group.
                write(&buffers[3], &[0, 0, 0, 0, TABLE0, TABLE1, 0, 0]);
                let mut tables = vec![0u32; 1024];
                tables[(TABLE0 + 0xca0) as usize / 32] = CONSTS;
                tables[TABLE1 as usize / 32] = COUNTS;
                tables[(TABLE1 + 0x20) as usize / 32] = LIST_A;
                tables[(TABLE1 + 0x40) as usize / 32] = LIST_B;
                write(&buffers[4], &tables);
                // Shifts all 0; the constants c0 = c1 = 1.
                let mut shifts = vec![0u32; 4096];
                shifts[2048 + 0x970 / 4] = 1;
                shifts[2048 + 0x974 / 4] = 1;
                write(&buffers[5], &shifts);
                let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                Card {
                    device,
                    queue,
                    allocator,
                    list,
                    fence,
                    value: 0,
                    root,
                    pso,
                    heap,
                    buffers,
                }
            }
        }

        /// List B after one dispatch of the sort (32 groups, as the title's).
        fn sort(&mut self, keys: &[u32]) -> Vec<u32> {
            let bytes = u64::from(ROOM) * 4;
            let b = &self.buffers;
            let mut words = vec![0u32; ROOM as usize * 2];
            words[0] = keys.len() as u32;
            words[ROOM as usize..][..keys.len()].copy_from_slice(keys);
            write(&b[6], &words);
            // SAFETY: our own list and resources, waited for before they are used again.
            unsafe {
                self.allocator.Reset().unwrap();
                self.list.Reset(&self.allocator, &self.pso).unwrap();
                self.list.CopyBufferRegion(&b[0], 0, &b[6], 0, bytes);
                self.list.CopyBufferRegion(&b[2], 0, &b[6], bytes, bytes);
                let (copied, uav) = (
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
                self.list.ResourceBarrier(&[
                    crate::host::transition(&b[0], copied, uav),
                    crate::host::transition(&b[2], copied, uav),
                    crate::host::transition(&b[1], D3D12_RESOURCE_STATE_COMMON, uav),
                ]);
                self.list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
                self.list.SetComputeRootSignature(&self.root);
                self.list
                    .SetComputeRootConstantBufferView(0, b[3].GetGPUVirtualAddress());
                self.list
                    .SetComputeRootShaderResourceView(1, b[4].GetGPUVirtualAddress());
                self.list
                    .SetComputeRootShaderResourceView(2, b[5].GetGPUVirtualAddress());
                self.list.Dispatch(32, 1, 1);
                self.list.ResourceBarrier(&[
                    crate::host::transition(&b[2], uav, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    crate::host::transition(&b[0], uav, D3D12_RESOURCE_STATE_COMMON),
                    crate::host::transition(&b[1], uav, D3D12_RESOURCE_STATE_COMMON),
                ]);
                self.list.CopyBufferRegion(&b[7], 0, &b[2], 0, bytes);
                self.list.ResourceBarrier(&[crate::host::transition(
                    &b[2],
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
                self.list.Close().unwrap();
                self.queue
                    .ExecuteCommandLists(&[Some(self.list.cast().unwrap())]);
                self.value += 1;
                self.queue.Signal(&self.fence, self.value).unwrap();
                let began = std::time::Instant::now();
                while self.fence.GetCompletedValue() < self.value {
                    assert!(began.elapsed().as_secs() < 20, "the card does not answer");
                    std::thread::yield_now();
                }
                self.device.GetDeviceRemovedReason().unwrap();
                let mut p = std::ptr::null_mut();
                b[7].Map(0, None, Some(&mut p)).unwrap();
                let out = std::slice::from_raw_parts(p.cast::<u32>(), keys.len()).to_vec();
                b[7].Unmap(0, None);
                out
            }
        }
    }

    /// Keys as the title makes them: a ray length (half float) over tile y and x.
    fn keys(count: u32, length: impl Fn(u32) -> u32) -> Vec<u32> {
        (0..count)
            .map(|i| (length(i) << 16) | ((i / 60) << 8) | (i % 60))
            .collect()
    }

    /// How many of `keys` the sort lost (each word must come back once); panics if what came
    /// back is not in order of its top byte, longest rays first (so the sort did run; a pass is
    /// not stable, so the order within a top byte is not the length's).
    fn lost(card: &mut Card, keys: &[u32]) -> usize {
        let mut out = card.sort(keys);
        assert!(
            out.windows(2).all(|w| w[0] >> 24 >= w[1] >> 24),
            "not sorted ({} tiles)",
            keys.len()
        );
        out.sort_unstable();
        let mut all = keys.to_vec();
        all.sort_unstable();
        all.iter().zip(out.iter()).filter(|(a, b)| a != b).count()
    }

    #[test]
    #[ignore = "needs the sort's compiled replacement (LARP_RAY_TILES_DXIL) and a D3D12 card"]
    fn the_sort_keeps_every_tile() {
        let path = std::env::var_os("LARP_RAY_TILES_DXIL").expect("LARP_RAY_TILES_DXIL");
        let dxil = std::fs::read(path).unwrap();
        let lengths: [(&str, Box<dyn Fn(u32) -> u32>); 3] = [
            (
                "lengths above 1",
                Box::new(|i: u32| 0x3c00 + i.wrapping_mul(2_654_435_761) % 0x3000),
            ),
            (
                "some lengths 0",
                Box::new(|i: u32| {
                    if i.is_multiple_of(3) {
                        0
                    } else {
                        0x3c00 + i % 0x3000
                    }
                }),
            ),
            (
                "lengths below 2^-14 (word a float denormal)",
                Box::new(|i: u32| i % 0x80),
            ),
        ];
        let mut bad = Vec::new();
        for (name, format) in [
            ("R32_FLOAT", DXGI_FORMAT_R32_FLOAT),
            ("R32_UINT", DXGI_FORMAT_R32_UINT),
        ] {
            let mut card = Card::new(&dxil, format);
            for (what, length) in &lengths {
                for count in (1..=40)
                    .map(|i| i * 97)
                    .chain([256, 257, 449, 512, 674, 1020, 1024, 1799, 1800, 4080])
                {
                    let k = keys(count, length);
                    let l: Vec<usize> = (0..3).map(|_| lost(&mut card, &k)).collect();
                    if l.iter().any(|&n| n > 0) {
                        bad.push(format!("{name}, {what}, {count} tiles: lost {l:?}"));
                    }
                }
            }
        }
        for b in &bad {
            println!("{b}");
        }
        assert!(bad.is_empty(), "{} cases lost tiles", bad.len());
    }
}
