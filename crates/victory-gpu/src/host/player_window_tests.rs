//! Exercise the player features without opening another game or taking keyboard focus.
use super::*;
use std::time::{Duration, Instant};

#[test]
#[ignore = "requires a Windows desktop, D3D12, and a dedicated VICTORY_SCREENSHOT_DIR"]
fn player_hotkey_saves_the_composed_image_and_updates_the_caption() {
    let folder = std::path::PathBuf::from(victory_core::env::var_os("VICTORY_SCREENSHOT_DIR").unwrap());
    let host = host().expect("D3D12 device");
    let (width, height) = (73, 41);
    let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            w!("Americas test"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            160,
            90,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        SetWindowLongPtrW(hwnd, GWLP_WNDPROC, window_proc as *const () as isize);
        let presenter = host
            .presenter_for(hwnd, width, height, DXGI_FORMAT_R8G8B8A8_UNORM)
            .unwrap();
        *host.presenter.lock().unwrap() = Some(presenter);
        let clear = host.new_list().unwrap();
        let make_plane = |color: [f32; 4]| {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(width),
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let mut res: Option<ID3D12Resource> = None;
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, target, None, &mut res)
                .unwrap();
            let res = res.unwrap();
            clear
                .list
                .ClearRenderTargetView(host.rtv(Some(&res), None), &color, None);
            res
        };
        let scene = make_plane([0., 0., 1., 1.]);
        let overlay = make_plane([0.5, 0., 0., 0.5]);
        clear.close();
        host.execute_sync_internal(&clear);
        let key = WPARAM(crate::SCREENSHOT_KEY as usize);
        SendMessageW(hwnd, WM_KEYDOWN, Some(key), Some(LPARAM(0)));
        SendMessageW(hwnd, WM_KEYDOWN, Some(key), Some(LPARAM(1 << 30)));
        SendMessageW(hwnd, WM_KEYUP, Some(key), Some(LPARAM(0)));
        let mut title = String::new();
        let start = Instant::now();
        let mut frame = 0;
        while start.elapsed() < Duration::from_secs(10) {
            frame += 1;
            assert!(
                host.present_planes(
                    &scene,
                    target.0 as u32,
                    Some((&overlay, target.0 as u32)),
                    frame
                )
                .is_some()
            );
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = DispatchMessageW(&msg);
            }
            let mut units = [0; 512];
            let len = GetWindowTextW(hwnd, &mut units);
            title = String::from_utf16_lossy(&units[..len as usize]);
            if start.elapsed() > Duration::from_secs(3)
                && title.contains("VRAM ")
                && !title.contains("GPU --")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(35));
        }
        assert!(
            title.starts_with("Americas test | VIctory")
                && title.contains("prep ")
                && title.contains("PSO skip")
                && title.contains("CPU ")
                && title.contains("GPU ")
                && title.contains("RAM ")
                && title.contains("VRAM "),
            "{title}"
        );
        assert!(
            !title.contains("RAM --") && !title.contains("CPU --"),
            "{title}"
        );
        let files: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .filter(|p| {
                p.file_name()
                    .to_string_lossy()
                    .contains(&format!("-p{}-", std::process::id()))
            })
            .collect();
        assert_eq!(files.len(), 1);
        let path = files[0].path();
        let png = std::fs::read(&path).unwrap();
        assert_eq!(&png[16..24], &[0, 0, 0, 73, 0, 0, 0, 41]);
        // First filtered byte of every row is zero. Check every composed pixel, including the last padded row.
        let len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let mut raw = vec![0; (1 + 73 * 3) * 41];
        let (data, rc) = zlib_rs::decompress_slice(
            &mut raw,
            &png[41..41 + len],
            zlib_rs::InflateConfig::default(),
        );
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        for row in data.chunks_exact(1 + 73 * 3) {
            assert_eq!(row[0], 0);
            assert!(
                row[1..].chunks_exact(3).all(|p| (127..=128).contains(&p[0])
                    && p[1] == 0
                    && (127..=128).contains(&p[2]))
            );
        }
        println!(
            "player caption: {title}\ncomposed screenshot: {}",
            path.display()
        );
        host.presenter.lock().unwrap().take();
        DestroyWindow(hwnd).unwrap();
    }
}
