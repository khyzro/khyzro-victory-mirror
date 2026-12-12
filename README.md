# Khyzro VIctory

**Khyzro VIctory** is a Windows Direct3D 12 compatibility layer based on **Cool Fox**, with runtime and rendering adaptations from **ReVIctory**, the **Khyzro Launcher**, and the **O50** player runtime.

You need your own lawfully obtained game files. This source repository contains no game files or prebuilt executables. See the [asset policy](docs/asset-policy.md) and [license](LICENSE).

## Quick start

1. For a packaged build, extract the ZIP and open `Khyzro Launcher.exe`. Keep `victory.exe` beside it. For a source checkout, follow [Build on Windows](#build-on-windows).
2. In the launcher, select the folder containing your own `game_scarlett_master.exe`. The launcher remembers this path.
3. Keep **Default / Balanced** selected and click **Launch game**. The first run may take longer while shaders and pipeline states compile. **Cache Warm** and **Full Warm** are available in the launcher.
4. In the game, press **F1** for the settings overlay or **F3** for the performance HUD.

The launcher stores its settings and logs under `%LOCALAPPDATA%\Khyzro\Launcher` (or `baslatici\ayarlar.json` in a local checkout). Runtime data and cache go under `%LOCALAPPDATA%\Khyzro\Victory` by default.

## Hardware compatibility

The runtime requires a Windows x64 system with an AVX2-capable CPU and a Direct3D 12 GPU supporting **Shader Model 6.6** and **Mesh Shaders**.

| GPU | Validation |
|---|---|
| AMD Radeon RX 6900 XT (16 GB) | Measured with the O49/O50 player runtime on Windows 11 |
| Other AMD Radeon cards with the required features | O50 results are unavailable |
| NVIDIA GeForce RTX and Intel Arc | Runtime compatibility and performance are unverified on this fork |
| GPUs without Mesh Shader support | Unsupported |

## Reference benchmarks (O49 & O50)

Measured at 100% native 2560×1440 (`1.0` scale), RT off, FSR/DLSS and frame generation off. Test system: **AMD Ryzen 9 7950X3D**, **AMD Radeon RX 6900 XT (16 GB)**, **48 GB RAM**, **Windows 11 x64**.

| Gas station scene & profile | Avg FPS | Active GPU | p95 frame | p99 frame | Max frame | Worst 1 s FPS | Pending PSO |
|---|---:|---:|---:|---:|---:|---:|---:|
| Stationary — **Default / Balanced** (O50 `9ABCA88B3B5C`, default LOD, `SMALL_CULL=2.0`) | 34.7 | 28.3 ms | 31.3 ms | 33.5 ms | 36.0 ms | 34 | 0 |
| Camera turn — **Default / Balanced** (O50 `9ABCA88B3B5C`, default LOD, `SMALL_CULL=2.0`) | 33.0 | 27.9 ms | 49.4 ms | 61.0 ms | — | 23 | 0 |
| Stationary — **Performance (Experimental)** (O49 `76ECDC08`, `LOD=0.18`, `SMALL_CULL=10.0`) | 43.48 | 22.205 ms | 25.413 ms | 28.641 ms | — | 41 | 0 |
| Camera turn — **Performance (Experimental)** (O49 `76ECDC08`, `LOD=0.18`, `SMALL_CULL=10.0`) | 42.14 | 22.035 ms | 34.831 ms | 44.033 ms | — | 37 | 0 |

## O50 runtime highlights

- **Safe O49 gates active across all RT-off profiles:** `WATCH_VIEW_PROTECTION`, `DEFER_CARD_TRIM`, `SEND_LARGE_RESERVE` (`64/128/256 MiB`), `HELPER_UAV_TAIL=2`, and `prime_staging` now activate in **Default / Balanced** and **Native 4K** as well as **Performance (Experimental)**.
- **Exact DXIL optimization & CPU/staging smoothing:** `VICTORY_SHADER_OPT=1023` (`LICM` + `BARRIERS`, keeping `KHYZRO_FAST_MATH=1`), `16 MiB` (`4×4 MiB`) staging pre-warm on 32+ GiB RAM systems with proactive background refill, and background `victory-later` recycling for `queue/behind.rs` source drops and `descriptor/host/templates.rs` list-view switches.
- **Native 4K pool scaling (`>1440p` internal):** Automatic Series X `Heap 2` and `RT Alias` pool expansion when internal resolution exceeds `1440p`, leaving `1440p` allocations untouched.

## Launcher profiles: Default / Balanced vs. Performance (Experimental)

Khyzro Launcher provides two clear profiles. Both keep the safe O49/O50 memory, locking, shader (`SHADER_OPT=1023`), and reserve improvements active (`KHYZRO_WATCH_VIEW_PROTECTION=1`, `KHYZRO_MIRROR_CACHE_SHARDS=1`, `KHYZRO_DEFER_CARD_TRIM=1`, `KHYZRO_SEND_STAGE=1`, `KHYZRO_NATIVE60_HELPER_UAV_TAIL=2`, `64/128/256 MiB` send reserves, and `16 MiB` staging reserve on 32+ GiB RAM).

| Setting | Default / Balanced *(Varsayılan / Dengeli)* | Performance (Experimental) *(Performans — Experimental)* |
|---|---|---|
| Output & upscaling | Native 2560×1440 (`1.0` scale), FSR/DLSS & Frame Gen off (customizable, incl. Native 4K) | Native 2560×1440 (`1.0` scale), FSR/DLSS & Frame Gen off (locked) |
| Ray tracing | Off (`nort`) | Off (`nort-native60`) |
| World LOD (`KHYZRO_LOD_SCALE`) | Game default (unset) | `0.18` |
| Small-object culling (`KHYZRO_SMALL_CULL`) | `2.0` | `10.0` |
| Ambient & terrain glints | Window ambient limit on, indoor ambient `0`, glass SSR off, pipeline book on | `KHYZRO_NATIVE60_AMBIENT_BYPASS=interior`, `KHYZRO_NATIVE60_TERRAIN_GLINTS_LITE=1` |
| Night sky fill (`KHYZRO_NATIVE60_EXTERIOR_SKY_FILL`) | `0` (opt-in slider, `0–0.180`) | `0.055` (adjustable slider, `0–0.180`) |
| Safe O49/O50 memory, shader & lock suite | On (`WATCH_VIEW_PROTECTION`, `MIRROR_CACHE_SHARDS`, `DEFER_CARD_TRIM`, `SEND_STAGE`, helper UAV mode `2`, `SHADER_OPT=1023`, `16 MiB` staging + reserves) | On (same safe O49/O50 suite) |
| Customizability | All Display settings customizable in the launcher | Aggressive visual thresholds locked by profile |

> **Performance (Experimental) notice:** This high-FPS profile uses aggressive LOD (`0.18`), culling (`10.0`) and interior-only ambient settings. It may cause early LOD transitions on mid-range trees/foliage or lighting shifts in night scenes.

For the full list of `KHYZRO_*` environment variables and legacy `VICTORY_*` / `AMERICAS_*` aliases, see the [complete compatibility map](docs/compatibility-map.md).

## Troubleshooting

| Symptom | Check |
|---|---|
| The game folder is rejected | Select the folder that directly contains `game_scarlett_master.exe`. |
| The game is slow to start the first time | Allow pipeline compilation to finish. Use **Cache Warm** or **Full Warm** to prepare caches from the launcher. |
| A laptop uses its integrated GPU | Set `victory.exe` to **High performance** under Windows **Settings → System → Display → Graphics**. |
| Windows reports an allocation failure | Check available RAM, free disk space and whether the system-managed pagefile can grow. |
| Early tree pop-in or night lighting shifts | Switch from **Performance (Experimental)** back to **Default / Balanced**. |

## Build on Windows

Install the pinned Rust toolchain from `rust-toolchain.toml` and Visual Studio C++ Build Tools with the Windows SDK. From the checkout root:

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
- **Khyzro VIctory** brings these together with the **Khyzro Launcher**, the `KHYZRO_*` compatibility settings, the O49/O50 runtime and local changes.

## License

See [LICENSE](LICENSE) for the source code terms and the [asset policy](docs/asset-policy.md) for the upstream BCPack format table.
