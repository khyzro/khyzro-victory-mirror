<div align="center">

# Khyzro VIctory

**A high-performance Windows Direct3D 12 compatibility layer and graphical launcher for running Xbox Series titles natively on PC.**

![Platform](https://img.shields.io/badge/Platform-Windows%2011%20x64-0078D4?style=flat-square&logo=windows11)
![Graphics](https://img.shields.io/badge/Graphics-Direct3D%2012%20%7C%20SM%206.6%20%7C%20Mesh%20Shaders-107C10?style=flat-square)
![Language](https://img.shields.io/badge/Built%20with-Rust-DEA584?style=flat-square&logo=rust)
![License](https://img.shields.io/badge/License-GPL--3.0-blue?style=flat-square)

*Built on Cool Fox and ReVIctory, featuring the Khyzro Launcher, smoother frame pacing, Native 4K memory scaling, and full phone/intercom audio support.*

</div>

---

> [!IMPORTANT]
> **Bring your own game files.** This repository contains source code only — no copyrighted game assets or prebuilt game binaries are included. See the [Asset Policy](docs/asset-policy.md) and [License](LICENSE).

## Why Khyzro VIctory?

- **Two Clear Launcher Profiles:** Choose **Default / Balanced** for full native visual fidelity, or **Performance (Experimental)** for maximum frame rates — no manual config editing required.
- **Native 1440p & Native 4K Support:** Runs cleanly at 100% native resolution without mandatory upscaling, with automatic memory pool scaling when rendering above 1440p.
- **Smoother Frame Pacing:** Background memory and descriptor recycling, pre-warmed staging buffers, and shader compiler optimizations cut down hitching and worst-frame spikes.
- **Complete In-Game Audio:** Includes hardware DSP passthrough so phone calls, voicemails, and aircraft/radio intercom dialogue play clearly instead of dropping out.
- **Built-In Shader Cache Warming:** One-click **Cache Warm** and **Full Warm** tools in the launcher pre-compile pipelines before you play.

## Quick Start

1. **Launch:** Extract the release package and open `Khyzro Launcher.exe` (keep `victory.exe` in the same folder). If building from source, see [Build from Source](#build-from-source).
2. **Select Game Folder:** Point the launcher to the folder containing your game obtained `game_scarlett_master.exe`. The path is saved automatically.
3. **Play:** Keep **Default / Balanced** selected and click **Launch game**.
   - *Tip:* First-time startup compiles shaders and pipelines. Use **Cache Warm** or **Full Warm** in the launcher for a smoother first session.
4. **In-Game Controls:** Press **F1** to open the settings overlay or **F3** to toggle the performance HUD.

<details>
<summary>Where settings, logs, and caches are stored</summary>

- **Launcher settings & logs:** `%LOCALAPPDATA%\Khyzro\Launcher` (or `baslatici\ayarlar.json` in a local source checkout)
- **Runtime data & shader cache:** `%LOCALAPPDATA%\Khyzro\Victory`

</details>

## Hardware Requirements

- **OS:** Windows 10 / 11 (64-bit)
- **CPU:** x64 processor with **AVX2** support
- **RAM:** 32 GB recommended (16 GB minimum with a system-managed pagefile)
- **GPU:** Direct3D 12 GPU with **Shader Model 6.6** and **Mesh Shaders**

| GPU Family | Status |
|---|---|
| **AMD Radeon RX 6900 XT (16 GB)** | Verified & benchmarked on Windows 11 |
| **Other AMD Radeon (RX 6000 / 7000+)** | Supported via D3D12 Mesh Shaders (not individually benchmarked) |
| **NVIDIA GeForce RTX / Intel Arc** | Unverified on this fork |
| **GPUs without Mesh Shaders** | Not supported |

## Performance Benchmarks

Measured at **100% Native 2560×1440** (no FSR, no DLSS, no Frame Generation, Ray Tracing off) with a fully warmed shader cache.

**Test System:** AMD Ryzen 9 7950X3D · AMD Radeon RX 6900 XT (16 GB) · 48 GB RAM · Windows 11 x64

**Peaked at 120 FPS using the Balanced profile with FSR 3.1 set to Balanced, RT turned off, and Frame Gen enabled.**

| Profile & Scenario | Average FPS | GPU Frame Time | 95th Percentile | 99th Percentile | 1s Low FPS |
|---|---:|---:|---:|---:|---:|
| **Default / Balanced** — Standing Still | **38.8 FPS** | 25.7 ms | 29.2 ms | 32.9 ms | 36 FPS |
| **Default / Balanced** — Camera Pan | **33.5 FPS** | 25.7 ms | 49.8 ms | 62.9 ms | 24 FPS |
| **Performance (Experimental)** — Standing Still | **45.2 FPS** | 22.0 ms | 24.2 ms | 28.0 ms | 44 FPS |
| **Performance (Experimental)** — Camera Pan | **41.8 FPS** | 22.0 ms | 38.9 ms | 49.2 ms | 35 FPS |

*Average of two runs per row at the gas station, December 14, 2026. GPU Frame Time is the time the 3D engine was busy per frame. Expect about 1–2 FPS of variation between runs.*

## Launcher Profiles

Both profiles include all safe memory, threading, audio, and shader stability improvements by default.

| Feature | Default / Balanced *(Recommended)* | Performance (Experimental) |
|---|---|---|
| **Visual Fidelity** | Full native detail & game-default draw distances | Aggressive LOD & small-object culling for higher FPS |
| **Resolution & Upscaling** | Native 1440p by default — fully customizable (including Native 4K & upscalers) | Native 1440p locked |
| **Ray Tracing** | Off by default (configurable) | Off |
| **Night Sky Fill** | Off by default (optional slider in Display settings) | Enabled by default (adjustable slider) |
| **Best For** | Clean visuals, night scenes, and everyday gameplay | Maximum native frame rate on GPU-bound hardware |

> [!NOTE]
> **Performance (Experimental)** uses aggressive draw-distance and culling thresholds to push higher FPS. This can cause earlier tree/foliage pop-in at medium distance or slight lighting differences in night scenes. Switch back to **Default / Balanced** at any time for full visual accuracy.

For power users, the full list of `KHYZRO_*` environment variables and legacy aliases is documented in the [Compatibility Map](docs/compatibility-map.md).

## Troubleshooting

| Issue | Solution |
|---|---|
| **Game folder rejected** | Select the folder that directly contains `game_scarlett_master.exe`. |
| **Slow first launch or initial stutter** | Let shader/pipeline compilation finish, or run **Cache Warm** / **Full Warm** from the launcher first. |
| **Laptop picks integrated graphics** | Set `victory.exe` to **High performance** in Windows **Settings → System → Display → Graphics**. |
| **Distant textures look blurry** | Lower **Video memory for buffers** in the launcher's Display settings. |
| **Out-of-memory / allocation error** | Ensure you have enough free RAM/disk space and that Windows' system-managed pagefile is enabled. |
| **Early tree pop-in or night lighting shifts** | Switch from **Performance (Experimental)** back to **Default / Balanced**. |

## Build from Source

Requires Windows 10/11 x64, the Rust toolchain pinned in `rust-toolchain.toml`, and Visual Studio C++ Build Tools with the Windows SDK.

```powershell
# Build the runtime
cargo build --release --locked -p victory

# Build the Khyzro Launcher
cargo build --release --locked --manifest-path baslatici/Cargo.toml

# Run the launcher
.\baslatici\target\release\khyzro-launcher.exe
```

## Contributing

Contributions, bug reports, and GPU benchmarks on other hardware are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request or issue.

## Credits

Khyzro VIctory stands on the work of the broader open-source compatibility layer community:

- **VIctory** (`Marvisak/VIctory`) by **Marvisak and contributors** — original compatibility layer foundation.
- **Cool Fox** (`DoubleGhosty/cool_fox`) by **codec_d and contributors** — direct source base, incorporating work from **avatarmanz/VIctory-7900XTX**, **Belobug/VIctory-Belobug-AMD**, **romainhedouin**, **fxceless/victory-fork**, and **FQY55kai/ZJOU-VICTORY**.
- **ReVIctory** by **ReTerryDavis and contributors** — adapted command preparation and rendering improvements ([ReVIctory credits](https://github.com/ReTerryDavis/ReVIctory#credits)).
- **ReVictory-RDNA3** by **VGLALALA and contributors** — shader loop-exit lowering approach.
- **Khyzro VIctory** — integrates these foundations with the **Khyzro Launcher**, simplified profiles, Native 4K pool scaling, frame-pacing improvements, and audio fixes.

## License

Source code is licensed under [LICENSE](LICENSE). See the [Asset Policy](docs/asset-policy.md) for upstream format table terms.
