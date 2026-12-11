# Khyzro VIctory

**Khyzro VIctory** is a Windows Direct3D 12 compatibility layer based on **Cool Fox**, with runtime and rendering adaptations from **ReVIctory**, the **Khyzro Launcher**, and the **O49** Native 1440p player profile.

You need your own lawfully obtained game files. This source repository contains no game files or prebuilt executables. See the [asset policy](docs/asset-policy.md) and [license](LICENSE).

## Quick start

1. For a packaged build, extract the ZIP and open `Khyzro Launcher.exe`. Keep `victory.exe` beside it. For a source checkout, follow [Build on Windows](#build-on-windows).
2. In the launcher, select the folder containing your own `game_scarlett_master.exe`. The launcher remembers this path.
3. Keep **Native1440p60** selected and click **Play**. The first run may take longer while shaders and pipeline states compile. **Cache Warm** and **Full Warm** are available in the launcher.
4. In the game, press **F1** for the settings overlay or **F3** for the performance HUD.

The launcher stores its settings and logs under `%LOCALAPPDATA%\Khyzro\Launcher`. Runtime data and cache go under `%LOCALAPPDATA%\Khyzro\Victory` by default.

## Hardware compatibility

The runtime requires a Windows x64 system with an AVX2-capable CPU and a Direct3D 12 GPU supporting **Shader Model 6.6** and **Mesh Shaders**.

| GPU | Validation |
|---|---|
| AMD Radeon RX 6900 XT (16 GB) | Measured with the O49 player profile on Windows 11 |
| Other AMD Radeon cards with the required features | O49 results are unavailable |
| NVIDIA GeForce RTX and Intel Arc | Runtime compatibility and performance are unverified on this fork |
| GPUs without Mesh Shader support | Unsupported |

## Reference benchmarks (O49)

Measured on the original O49 release build `76ECDC08` with **Native1440p60**, native 2560×1440 at 1.0 scale, RT off, and upscaling and frame generation off. These measurements predate the vegetation and outdoor lighting changes below. Test system used an AMD Ryzen 9 7950X3D, AMD Radeon RX 6900 XT (16 GB), 48 GB RAM, and Windows 11 x64.

| Gas station scene | Avg FPS | Active GPU | p95 frame | p99 frame | Worst 1 s FPS | Recorded PSO waits |
|---|---:|---:|---:|---:|---:|---:|
| Stationary (70–90 s) | 43.48 | 22.205 ms | 25.413 ms | 28.641 ms | 41 | 0 |
| Camera turn | 42.14 | 22.035 ms | 34.831 ms | 44.033 ms | 37 | 0 |

## O49 player profile defaults

The launcher selects `Native1440p60` by default. The runtime applies these settings without manual overrides and reports profile-driven settings as `source="profile"`.

**Display → Night sky fill** controls the extra outdoor fill with ray tracing off. `Native1440p60` defaults to `0.055`, and **Custom settings** defaults to `0`. The new value applies at the next game launch.

| Setting | Native1440p60 default |
|---|---|
| Ray tracing | Off |
| Internal and output resolution | 2560 × 1440 at 1.0 scale |
| FSR, DLSS, frame generation and downscale | Off |
| World LOD and small-object culling | `0.30` and `3.5` |
| Ambient and terrain glints | Four-tap outdoor ambient with a restrained night sky contribution, standard interior ambient and terrain glints lite |
| Helper UAV synchronization | Mode `2` |
| Send snapshot and staging reserves | `64`, `128` and `256 MiB` plus `8 MiB` pre-warmed staging |
| Send stage, watch protection and mirror cache shards | On (`1`) |
| Deferred card-buffer trim | On (`1`) |
| Native q2, guest VRS, cascade 1024 and render DXIL | Off (`0`) |

## Core `KHYZRO_*` environment variables

A defined `KHYZRO_*` variable takes precedence over its mapped legacy `VICTORY_*` or `AMERICAS_*` name. With neither defined, the runtime uses its built-in defaults for the selected profile.

| Variable | Purpose | O49 value |
|---|---|---|
| `KHYZRO_LOD_SCALE` | World detail distance multiplier | `0.30` |
| `KHYZRO_SMALL_CULL` | Small-object culling cutoff | `3.5` |
| `KHYZRO_WATCH_VIEW_PROTECTION` | Track protection on watched views | `1` |
| `KHYZRO_MIRROR_CACHE_SHARDS` | Shard descriptor mirror caches to reduce contention | `1` |
| `KHYZRO_DEFER_CARD_TRIM` | Move ordinary card-buffer trimming to a background worker | `1` |
| `KHYZRO_SEND_STAGE` | Use the background submission worker | `1` |
| `KHYZRO_NATIVE60_AMBIENT_BYPASS` | Keep interior ambient and use the four-tap ambient path outdoors | `exterior-lite` |
| `KHYZRO_NATIVE60_EXTERIOR_SKY_FILL` | Extra night sky fill with ray tracing off, range `0–0.180` | `0.055` |
| `KHYZRO_NATIVE60_HELPER_UAV_TAIL` | Resource-scoped synchronization for named host compute helpers | `2` |
| `KHYZRO_NATIVE60_TERRAIN_GLINTS_LITE` | Reduced-cost terrain glints | `1` |
| `KHYZRO_NATIVE_Q2` | Experimental hardware queue 2 execution path | `0` |
| `KHYZRO_GUEST_VRS` | Experimental guest variable rate shading | `0` |
| `KHYZRO_CASCADE_1024` | Experimental 1024-pixel sun shadow cascades | `0` |
| `KHYZRO_RENDER_DXIL` | Experimental alternate render-shader DXIL path | `0` |

See the [complete compatibility map](docs/compatibility-map.md) for all environment aliases and their legacy spellings.

## Troubleshooting

| Symptom | Check |
|---|---|
| The game folder is rejected | Select the folder that directly contains `game_scarlett_master.exe`. |
| The game is slow to start the first time | Allow pipeline compilation to finish. Use **Cache Warm** or **Full Warm** to prepare caches from the launcher. |
| A laptop uses its integrated GPU | Set `victory.exe` to **High performance** under Windows **Settings → System → Display → Graphics**. |
| Windows reports an allocation failure | Check available RAM, free disk space and whether the system-managed pagefile can grow. |

## Build on Windows

Install the pinned Rust toolchain from `rust-toolchain.toml` and Visual Studio C++ Build Tools with the Windows SDK. From the checkout root, on the machine that will run the build:

```powershell
cargo build --release --locked -p victory
cargo build --release --locked --manifest-path baslatici/Cargo.toml
.\baslatici\target\release\khyzro-launcher.exe
```

The source checkout includes loader test fixtures under `tests/`. The player ZIP contains the launcher, the runtime and the license.

## Credits

- **VIctory** (`Marvisak/VIctory`) by **Marvisak and contributors** originated the compatibility layer that both Cool Fox and ReVIctory build on.
- **Cool Fox** (`DoubleGhosty/cool_fox`) by **codec_d and contributors** is the direct source base of this fork. Work inherited through Cool Fox includes contributions from **avatarmanz/VIctory-7900XTX**, **Belobug/VIctory-Belobug-AMD** and **romainhedouin**, **fxceless/victory-fork**, and **FQY55kai/ZJOU-VICTORY**.
- **ReVIctory** by **ReTerryDavis and contributors** supplied code and designs adapted into this fork, including command preparation and rendering work. ReVIctory also credits **fxceless/victory-fork** in its upstream lineage. [ReVIctory project and credits](https://github.com/ReTerryDavis/ReVIctory#credits)
- **ReVictory-RDNA3** by **VGLALALA and contributors** supplied the approach adapted for shader loop-exit lowering.
- **Khyzro VIctory** brings these together with the **Khyzro Launcher**, the `KHYZRO_*` compatibility settings, the O49 profile and local runtime changes.

## License

See [LICENSE](LICENSE) for the source code terms and the [asset policy](docs/asset-policy.md) for the upstream BCPack format table.
