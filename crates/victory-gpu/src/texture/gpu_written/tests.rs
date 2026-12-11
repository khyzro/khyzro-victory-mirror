use super::*;
use windows::Win32::Graphics::Dxgi::Common::*;

fn desc(layers: u16, levels: u16) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 8,
        Height: 8,
        DepthOrArraySize: layers,
        MipLevels: levels,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    }
}

#[test]
fn recording_a_copy_does_not_publish_an_unsubmitted_list() {
    let written = GpuWritten::of(&desc(1, 3));
    let bits = written.record(Some(1));
    assert_eq!(bits, 2);
    assert_eq!(written.submitted_of(0, 3), 0);
    written.submit(bits);
    assert_eq!(written.submitted_of(0, 3), 2);
    assert!(written.title_levels_left(0));
}

#[test]
fn staging_needs_every_part_written_before_the_upload() {
    let written = GpuWritten::of(&desc(1, 5));
    let mip = |i| written.record(Some(i));
    let prefix = mip(1);
    let later = mip(3);
    written.submit(mip(2));

    // Recording all the writes does not make their results available.
    assert!(!written.covers_upload(1, 3, 0));
    assert!(!written.covers_upload(1, 3, prefix));
    assert!(written.covers_upload(1, 3, prefix | later));
    assert!(!written.covers_upload(0, 5, prefix | later));
    assert!(!GpuWritten::of(&desc(1, 5)).covers_upload(1, 3, prefix | later));

    let full = GpuWritten::of(&desc(8, 8));
    full.submit(full.record(None));
    assert!(full.covers_upload(0, 64, 0));
    assert!(!full.covers_upload(0, 65, 0));
    assert!(!full.covers_upload(64, 1, u64::MAX));
    assert!(!full.covers_upload(0, 0, 0));
}

#[test]
fn layers_partial_mips_and_new_host_copies_keep_separate_state() {
    let written = GpuWritten::of(&desc(2, 3));
    written.submit(written.record(Some(2)));
    written.submit(written.record(Some(5)));
    assert_eq!(written.submitted_of(0, 6), 0b100100);
    assert!(!written.title_levels_left(2));
    assert!(written.title_levels_left(1));
    assert_eq!(GpuWritten::of(&desc(2, 3)).submitted_of(0, 6), 0);
    written.submit(written.record(None));
    assert_eq!(written.submitted_of(0, 6), 63);
    assert!(!written.title_levels_left(0));
}

#[test]
fn all_64_bits_work_and_long_arrays_keep_the_previous_whole_texture_rule() {
    let written = GpuWritten::of(&desc(8, 8));
    written.submit(written.record(Some(63)));
    assert_eq!(written.submitted_of(63, 1), 1);
    assert_eq!(written.record(Some(64)), 0);
    assert_eq!(GpuWritten::of(&desc(9, 8)).record(None), 0);
}

fn location(texture: &ID3D12Resource, sub: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: the test keeps the resource alive until GPU completion.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: sub,
        },
    }
}

fn footprint(
    buffer: &ID3D12Resource,
    part: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: the test keeps the buffer alive until GPU completion.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: part,
        },
    }
}

#[test]
fn native_reordered_upload_preserves_gpu_pixels_and_uploads_the_other_mip() {
    let host = crate::host::host().expect("D3D12 hardware device");
    let tracking_on = enabled();
    // 0 reproduces the old corruption. 1 protects already submitted copies.
    // 2 records the same copies but never submits them, so every upload must run.
    for scenario in 0..3 {
        let desc = desc(1, 3);
        let mut texture: Option<ID3D12Resource> = None;
        unsafe {
            host.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut texture,
                )
                .unwrap();
        }
        let texture = texture.unwrap();
        assert_eq!(GpuWritten::for_texture(&texture).is_some(), tracking_on,
            "disabled tracking must not allocate a texture tracker");
        let mut parts = [D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); 3];
        let mut bytes = 0;
        unsafe {
            host.device.GetCopyableFootprints(
                &desc,
                0,
                3,
                0,
                Some(parts.as_mut_ptr()),
                None,
                None,
                Some(&mut bytes),
            );
        }
        let (stale, stale_data) = host.upload_buffer(bytes).unwrap();
        let (baked, baked_data) = host.upload_buffer(bytes).unwrap();
        for (i, part) in parts.iter().enumerate() {
            for row in 0..part.Footprint.Height {
                for col in 0..part.Footprint.Width {
                    let at = part.Offset as usize
                        + row as usize * part.Footprint.RowPitch as usize
                        + col as usize * 4;
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            [17 + i as u8, 235, 9, 255].as_ptr(),
                            stale_data.add(at),
                            4,
                        );
                        std::ptr::copy_nonoverlapping(
                            [131, 29 + i as u8, 211, 255].as_ptr(),
                            baked_data.add(at),
                            4,
                        );
                    }
                }
            }
        }
        let written = Arc::new(GpuWritten::of(&desc));
        // The stale upload is recorded before any bake copy exists.
        let upload = host.new_list().unwrap();
        let guard = if scenario != 0 {
            UploadGuard::new(&upload, &written, 0, 3)
        } else {
            None
        };
        assert_eq!(guard.is_some(), scenario != 0 && tracking_on,
            "disabled tracking must not create upload predicates");
        for (i, part) in parts.iter().enumerate() {
            if let Some(guard) = &guard {
                guard.bind(&upload, i);
            }
            unsafe {
                upload.list.CopyTextureRegion(
                    &location(&texture, i as u32),
                    0,
                    0,
                    0,
                    &footprint(&stale, *part),
                    None,
                );
            }
        }
        if guard.is_some() {
            UploadGuard::clear(&upload);
        }
        // The final predicate suppresses mip 2. This copy must still execute.
        let control = host.read_back_buffer(16).unwrap();
        unsafe {
            upload.list.CopyBufferRegion(&control, 0, &stale, 0, 16);
        }
        let output = host.read_back_buffer(bytes).unwrap();
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(&texture) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
        };
        unsafe {
            upload.list.ResourceBarrier(&[barrier]);
            for (i, part) in parts.iter().enumerate() {
                upload.list.CopyTextureRegion(
                    &footprint(&output, *part),
                    0,
                    0,
                    0,
                    &location(&texture, i as u32),
                    None,
                );
            }
            upload
                .list
                .Close()
                .unwrap_or_else(|error| panic!("upload close {error}: {:?}", host.log_messages()));
        }
        let bake = host.new_list().unwrap();
        for i in 1..3 {
            publish_copy(&bake, &written, Some(i as u32));
            unsafe {
                bake.list.CopyTextureRegion(
                    &location(&texture, i as u32),
                    0,
                    0,
                    0,
                    &footprint(&baked, parts[i]),
                    None,
                );
            }
        }
        unsafe {
            bake.list
                .Close()
                .unwrap_or_else(|error| panic!("bake close {error}: {:?}", host.log_messages()));
        }
        if scenario != 2 {
            host.execute_sync_internal(&bake);
        }
        host.execute_sync_internal(&upload);
        if !tracking_on {
            assert_eq!(written.recorded.load(Ordering::Relaxed), 0);
            assert_eq!(written.submitted_of(0, 3), 0,
                "disabled tracking must not publish GPU writes");
        }
        let mut data = std::ptr::null_mut();
        unsafe {
            output
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: bytes as usize,
                    }),
                    Some(&mut data),
                )
                .unwrap();
            for (i, part) in parts.iter().enumerate() {
                let expected = if tracking_on && scenario == 1 && i != 0 {
                    [131, 29 + i as u8, 211, 255]
                } else {
                    [17 + i as u8, 235, 9, 255]
                };
                for row in 0..part.Footprint.Height {
                    for col in 0..part.Footprint.Width {
                        let at = part.Offset as usize
                            + row as usize * part.Footprint.RowPitch as usize
                            + col as usize * 4;
                        assert_eq!(
                            std::slice::from_raw_parts(data.cast::<u8>().add(at), 4),
                            expected,
                            "scenario {scenario}, mip {i}, pixel {col},{row}"
                        );
                    }
                }
            }
            output.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            control.Map(0, None, Some(&mut data)).unwrap();
            assert_eq!(
                std::slice::from_raw_parts(data.cast::<u8>(), 16),
                std::slice::from_raw_parts(stale_data, 16)
            );
            control.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
}
