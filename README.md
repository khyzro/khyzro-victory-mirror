# Khyzro VIctory

Khyzro VIctory is a Windows build of [cool_fox](https://github.com/DoubleGhosty/cool_fox) with local rendering and runtime work, adaptations from [ReVIctory](https://github.com/ReTerryDavis/ReVIctory), and the Khyzro Launcher.

The source tree does not distribute the title, game archives, shader caches, executables, benchmark logs, or screenshots. Supply your own game files outside this checkout. See the [asset policy](docs/asset-policy.md) for the upstream BCPack format table used by the decoder and the [license](LICENSE) for the source code.

## Build on Windows

Use the pinned Rust toolchain in `rust-toolchain.toml` and install the Visual Studio C++ Build Tools with the Windows SDK. Run these commands from the checkout root on the machine that will run the applications. The runtime build targets that machine's CPU.

```powershell
cargo build --release --locked -p victory
cargo build --release --locked --manifest-path baslatici/Cargo.toml
.\baslatici\target\release\khyzro-launcher.exe
```

In Khyzro Launcher, select the folder containing your own `game_scarlett_master.exe`, then choose Play. The player profile uses `target\release\victory.exe`. The launcher saves its settings in `baslatici\ayarlar.json`, which Git ignores. The runtime keeps cache and data under `%LOCALAPPDATA%\Khyzro\Victory` by default.

## O49 player profile

| Setting | Native1440p60 default |
|---|---|
| Ray tracing | Off |
| Internal and output resolution | 2560 × 1440 at 1.0 scale |
| FSR, DLSS, frame generation and downscale | Off |
| World LOD and small-object culling | 0.18 and 10.0 |
| Ambient and terrain glints | Interior ambient and terrain glints lite |
| Helper UAV | Mode 2 |
| Send snapshot and staging reserves | 64, 128 and 256 MiB plus 8 MiB staging |
| Send stage | On |
| Watch view protection and mirror cache sharding | On |
| Deferred card trim | On |
| Native q2, guest VRS, cascade 1024 and render DXIL | Off |

The profile applies these defaults without requiring individual environment overrides. Runtime startup logs identify profile-driven settings as `source="profile"`.

## Environment variables

For fork settings, an explicitly set `KHYZRO_*` value takes precedence over the corresponding legacy `VICTORY_*` or `AMERICAS_*` name in the compatibility map. With neither set, the runtime uses its built-in default. Upstream core variable names remain as documented by cool_fox.

| Setting | Purpose | O49 player value |
|---|---|---|
| `KHYZRO_LOD_SCALE` | World detail distance multiplier | `0.18` |
| `KHYZRO_SMALL_CULL` | Small-object cutoff | `10.0` |
| `KHYZRO_WATCH_VIEW_PROTECTION` | Restrict write protection to watched pages | `1` |
| `KHYZRO_MIRROR_CACHE_SHARDS` | Divide descriptor mirror caches to reduce contention | `1` |
| `KHYZRO_DEFER_CARD_TRIM` | Move ordinary card-buffer trimming away from the submission lane | `1` |
| `KHYZRO_NATIVE_Q2` | Experimental queue 2 execution path | `0` |
| `KHYZRO_GUEST_VRS` | Inspect title VRS requests while retaining the 1×1 path | `0` |
| `KHYZRO_CASCADE_1024` | Experimental 1024-pixel sun shadow cascades | `0` |
| `KHYZRO_RENDER_DXIL` | Experimental alternate render-shader DXIL path | `0` |
| `KHYZRO_SEND_STAGE` | Submit from the background send worker | `1` |
| `KHYZRO_NATIVE60_AMBIENT_BYPASS` | Raise ambient contribution in interior scenes | `interior` |
| `KHYZRO_NATIVE60_HELPER_UAV_TAIL` | Resource-scoped synchronization for named host compute helpers | `2` |
| `KHYZRO_NATIVE60_TERRAIN_GLINTS_LITE` | Use reduced-cost terrain glints | `1` |

## Refresh the source mirror

From the local development workspace, run `pwsh -File .\sync-git-mirror.ps1`. The script copies the reviewed source inventory to a separate Git repository. Add `-Audit` to compare the repository against the source inventory. Commit and push the reviewed changes with Git.

## Complete compatibility map

Names below are accepted by the runtime or launchers. Test and diagnostic keys stay opt-in unless the O49 profile explicitly supplies a default.

| KHYZRO name | Legacy fallback | Source |
|---|---|---|
| `KHYZRO_ADDRLIB` | `VICTORY_ADDRLIB` | [generate.rs](crates/victory-formats/src/texture/generate.rs) |
| `KHYZRO_ALIAS_AUDIT` | `VICTORY_ALIAS_AUDIT` | [alias_audit.rs](crates/victory-gpu/src/draw/alias_audit.rs) |
| `KHYZRO_ALIAS_FOLD` | `VICTORY_ALIAS_FOLD` | [xmem.rs](crates/victory-hle/src/modules/xmem.rs) |
| `KHYZRO_ALIAS_GPU_SOURCE` | `VICTORY_ALIAS_GPU_SOURCE` | [refresh_probe.rs](crates/victory-gpu/src/refresh_probe.rs) |
| `KHYZRO_ALIAS_GROUP` | `VICTORY_ALIAS_GROUP` | [xmem.rs](crates/victory-hle/src/modules/xmem.rs) |
| `KHYZRO_ALIAS_MAP_BATCH` | `VICTORY_ALIAS_MAP_BATCH` | Compatibility alias |
| `KHYZRO_ALIAS_OUTSIDE` | `VICTORY_ALIAS_OUTSIDE` | [xmem.rs](crates/victory-hle/src/modules/xmem.rs) |
| `KHYZRO_ALIAS_PRECISE` | `VICTORY_ALIAS_PRECISE` | [dstorage.rs](crates/victory-hle/src/modules/dstorage.rs) |
| `KHYZRO_ALIAS_WAIT_OVER` | `VICTORY_ALIAS_WAIT_OVER` | [xmem.rs](crates/victory-hle/src/modules/xmem.rs) |
| `KHYZRO_ALIAS_YIELD` | `VICTORY_ALIAS_YIELD` | [xmem.rs](crates/victory-hle/src/modules/xmem.rs) |
| `KHYZRO_ALLOC_WATCHED_KB` | `VICTORY_ALLOC_WATCHED_KB` | [xmem.rs](crates/victory-hle/src/modules/xmem.rs) |
| `KHYZRO_ALLOW_TEARING` | `VICTORY_ALLOW_TEARING` | Compatibility alias |
| `KHYZRO_ALPHA_TO_COVERAGE` | `VICTORY_ALPHA_TO_COVERAGE` | [host.rs](crates/victory-gpu/src/pipeline/host.rs) |
| `KHYZRO_AMBIENT_ALPHA` | `VICTORY_AMBIENT_ALPHA` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_AMBIENT_BURST` | `VICTORY_AMBIENT_BURST` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_AMBIENT_CAMERA` | `VICTORY_AMBIENT_CAMERA` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_AMBIENT_FILTER` | `VICTORY_AMBIENT_FILTER` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_AMBIENT_KEYS` | `VICTORY_AMBIENT_KEYS` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_AMBIENT_LIGHTS` | `VICTORY_AMBIENT_LIGHTS` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_AMBIENT_LOCAL_GATE` | `VICTORY_AMBIENT_LOCAL_GATE` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_AMBIENT_REFLECT` | `VICTORY_AMBIENT_REFLECT` | [ambient.rs](crates/victory-gpu/src/ambient.rs) |
| `KHYZRO_AMBIENT_SECONDARY` | `VICTORY_AMBIENT_SECONDARY` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_AMBIENT_SETTLE` | `VICTORY_AMBIENT_SETTLE` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_AMBIENT_UAV_SCOPE` | `VICTORY_AMBIENT_UAV_SCOPE` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_AMBIENT_WINDOW_AIR` | `VICTORY_AMBIENT_WINDOW_AIR` | [hlsl_core.rs](crates/victory-gpu/src/ambient/hlsl_core.rs) |
| `KHYZRO_APU_ASYNC` | `VICTORY_APU_ASYNC` | [apu.rs](crates/victory-hle/src/modules/apu.rs) |
| `KHYZRO_APU_THREADS` | `VICTORY_APU_THREADS` | [apu.rs](crates/victory-hle/src/modules/apu.rs) |
| `KHYZRO_ASK_NORESET` | `VICTORY_ASK_NORESET` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_ASK_SPREAD` | `VICTORY_ASK_SPREAD` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_ASYNC_ALIAS` | `VICTORY_ASYNC_ALIAS` | [d3d12x.rs](crates/victory-hle/src/modules/d3d12x.rs) |
| `KHYZRO_BAKE_PICKS` | `VICTORY_BAKE_PICKS` | [bake.rs](crates/victory-gpu/src/bake.rs) |
| `KHYZRO_BARRIER_CENSUS` | `VICTORY_BARRIER_CENSUS` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_BARRIER_SHADOW_CENSUS` | `VICTORY_BARRIER_SHADOW_CENSUS` | [barrier_census.rs](crates/victory-gpu/src/list/barrier_census.rs) |
| `KHYZRO_BARRIER_WRITER_PROVENANCE` | `VICTORY_BARRIER_WRITER_PROVENANCE` | [writers.rs](crates/victory-gpu/src/list/barrier_census/writers.rs) |
| `KHYZRO_BATCH_COMPARE_FRAME` | `VICTORY_BATCH_COMPARE_FRAME` | [batch_probe.rs](crates/victory-gpu/src/indirect/batch_probe.rs) |
| `KHYZRO_BATCH_PFP` | `VICTORY_BATCH_PFP` | [syncs.rs](crates/victory-gpu/src/list/syncs.rs) |
| `KHYZRO_BATCH_TRUST` | `VICTORY_BATCH_TRUST` | Compatibility alias |
| `KHYZRO_BC7_BATCH` | `VICTORY_BC7_BATCH` | [bc7_batch.rs](crates/victory-gpu/src/texture/bc7_batch.rs) |
| `KHYZRO_BC7_DETILE_PROBE` | `VICTORY_BC7_DETILE_PROBE` | [detile_probe.rs](crates/victory-gpu/src/texture/detile_probe.rs) |
| `KHYZRO_BC7_DICTIONARY` | `VICTORY_BC7_DICTIONARY` | [bcpack.rs](crates/victory-formats/src/bcpack.rs) |
| `KHYZRO_BCPACK_FAST_BC7` | `VICTORY_BCPACK_FAST_BC7` | [bcpack.rs](crates/victory-formats/src/bcpack.rs) |
| `KHYZRO_BCPACK_FAST_CODEC` | `VICTORY_BCPACK_FAST_CODEC` | [dstorage.rs](crates/victory-hle/src/modules/dstorage.rs) |
| `KHYZRO_BCPACK_PARALLEL` | `VICTORY_BCPACK_PARALLEL` | [dstorage.rs](crates/victory-hle/src/modules/dstorage.rs) |
| `KHYZRO_BCPACK_SAMPLES` | `VICTORY_BCPACK_SAMPLES` | [bcpack.rs](crates/victory-formats/src/bcpack.rs) |
| `KHYZRO_BCPACK_SCALAR` | `VICTORY_BCPACK_SCALAR` | [bcpack.rs](crates/victory-formats/src/bcpack.rs) |
| `KHYZRO_BCPACK_VERIFY` | `VICTORY_BCPACK_VERIFY` | [dstorage.rs](crates/victory-hle/src/modules/dstorage.rs) |
| `KHYZRO_BENCH_KEYS` | `AMERICAS_BENCH_KEYS` | [Americas-Runtime.ps1](Americas-Runtime.ps1) |
| `KHYZRO_BIG_DIRECT` | `VICTORY_BIG_DIRECT` | [bigalloc.rs](crates/victory-gpu/src/bigalloc.rs) |
| `KHYZRO_BIG_KEEP` | `VICTORY_BIG_KEEP` | [bigalloc.rs](crates/victory-gpu/src/bigalloc.rs) |
| `KHYZRO_BIN_GPU_PROBE` | `VICTORY_BIN_GPU_PROBE` | [upload_use.rs](crates/victory-gpu/src/host/upload_use.rs) |
| `KHYZRO_BIN_LIVE_ROOTS` | `VICTORY_BIN_LIVE_ROOTS` | [bin_select.rs](crates/victory-gpu/src/host/bin_select.rs) |
| `KHYZRO_BIN_STAGE_DIR` | `VICTORY_BIN_STAGE_DIR` | [bin_select.rs](crates/victory-gpu/src/host/bin_select.rs) |
| `KHYZRO_BIN_TARGET_BYTES` | `VICTORY_BIN_TARGET_BYTES` | [upload_use.rs](crates/victory-gpu/src/host/upload_use.rs) |
| `KHYZRO_BIN_TARGET_START` | `VICTORY_BIN_TARGET_START` | [upload_use.rs](crates/victory-gpu/src/host/upload_use.rs) |
| `KHYZRO_BORDERLESS` | `VICTORY_BORDERLESS` | [lib.rs](crates/victory-gpu/src/lib.rs) |
| `KHYZRO_BOUND_BARRIERS` | `VICTORY_BOUND_BARRIERS` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_BOUND_UAV_EPOCH` | `VICTORY_BOUND_UAV_EPOCH` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_BOUND_UAV_WRITERS` | `VICTORY_BOUND_UAV_WRITERS` | [barrier_census.rs](crates/victory-gpu/src/list/barrier_census.rs) |
| `KHYZRO_BUFFER_RAW_EPOCH` | `VICTORY_BUFFER_RAW_EPOCH` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_BUFFER_SCOPE_COPY` | `VICTORY_BUFFER_SCOPE_COPY` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_BVH_ARENA_CPU_RESERVE` | `VICTORY_BVH_ARENA_CPU_RESERVE` | [memory.rs](crates/victory-gpu/src/memory.rs) |
| `KHYZRO_BVH_COMPACT_READBACK` | `VICTORY_BVH_COMPACT_READBACK` | [memory.rs](crates/victory-gpu/src/memory.rs) |
| `KHYZRO_BVH_DIRECTORY_TRACE` | `VICTORY_BVH_DIRECTORY_TRACE` | [memory.rs](crates/victory-gpu/src/memory.rs) |
| `KHYZRO_BVH_FAULT_FENCED` | `VICTORY_BVH_FAULT_FENCED` | [faults.rs](crates/victory-gpu/src/memory/faults.rs) |
| `KHYZRO_BVH_GEOMETRY_BATCH` | `VICTORY_BVH_GEOMETRY_BATCH` | [memory.rs](crates/victory-gpu/src/memory.rs) |
| `KHYZRO_BVH_GEOMETRY_READY` | `VICTORY_BVH_GEOMETRY_READY` | [bvh_geometry.rs](crates/victory-gpu/src/bvh_geometry.rs) |
| `KHYZRO_BVH_LATE_DIRECTORY` | `VICTORY_BVH_LATE_DIRECTORY` | [memory.rs](crates/victory-gpu/src/memory.rs) |
| `KHYZRO_BVH_ONE_ARENA` | `VICTORY_BVH_ONE_ARENA` | [memory.rs](crates/victory-gpu/src/memory.rs) |
| `KHYZRO_BVH_PAGE_REUSE` | `VICTORY_BVH_PAGE_REUSE` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_BVH_SIZE_LANDING` | `VICTORY_BVH_SIZE_LANDING` | [memory.rs](crates/victory-gpu/src/memory.rs) |
| `KHYZRO_CACHE_CORES` | `VICTORY_CACHE_CORES` | [cores.rs](crates/victory-gpu/src/cores.rs) |
| `KHYZRO_CAPTURE_AMBIENT` | `VICTORY_CAPTURE_AMBIENT` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_CAPTURE_RADIANCE` | `VICTORY_CAPTURE_RADIANCE` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_CAPTURE_REFLECTION` | `VICTORY_CAPTURE_REFLECTION` | [ambient.rs](crates/victory-gpu/src/ambient.rs) |
| `KHYZRO_CARD_LARGE_RESERVE` | `VICTORY_CARD_LARGE_RESERVE` | [Americas-SeriesX.cmd](Americas-SeriesX.cmd) |
| `KHYZRO_CARD_POOL` | `VICTORY_CARD_POOL` | [card_pool.rs](crates/victory-gpu/src/card_pool.rs) |
| `KHYZRO_CARD_READONLY` | `VICTORY_CARD_READONLY` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_CARD_WINDOW_IDLE_MS` | `VICTORY_CARD_WINDOW_IDLE_MS` | Compatibility alias |
| `KHYZRO_CASCADE_1024` | `VICTORY_NATIVE60_CASCADE_1024` | [rt_preset.rs](crates/victory-loader/src/rt_preset.rs) |
| `KHYZRO_CBV_DIRECT` | `VICTORY_CBV_DIRECT` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_CHEATS` | `VICTORY_CHEATS` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_CLAMP_BOUND_SOURCE_EPOCH` | `VICTORY_CLAMP_BOUND_SOURCE_EPOCH` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_CLAMP_COHORT` | `VICTORY_CLAMP_COHORT` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_CLAMP_COMPACT_SCAN` | `VICTORY_CLAMP_COMPACT_SCAN` | [batch.rs](crates/victory-gpu/src/indirect/batch.rs) |
| `KHYZRO_CLAMP_COUNTED` | `VICTORY_CLAMP_COUNTED` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_CLAMP_EPOCH` | `VICTORY_CLAMP_EPOCH` | [batch.rs](crates/victory-gpu/src/indirect/batch.rs) |
| `KHYZRO_CLAMP_FENCED` | `VICTORY_CLAMP_FENCED` | Compatibility alias |
| `KHYZRO_CLAMP_LOOKAHEAD_SOURCES` | `VICTORY_CLAMP_LOOKAHEAD_SOURCES` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_CLAMP_PLACED_SOURCE_EPOCH` | `VICTORY_CLAMP_PLACED_SOURCE_EPOCH` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_CLAMP_PRIVATE_READ_EPOCH` | `VICTORY_CLAMP_PRIVATE_READ_EPOCH` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_CLAMP_SCAN` | `VICTORY_CLAMP_SCAN` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_CLAMP_SCOPED_UAV` | `VICTORY_CLAMP_SCOPED_UAV` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_CLAMP_SEALED_SOURCE` | `VICTORY_CLAMP_SEALED_SOURCE` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_CLAMP_SMALL_COHORT` | `VICTORY_CLAMP_SMALL_COHORT` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_CLAMP_SOURCE_LOOKAHEAD_CENSUS` | `VICTORY_CLAMP_SOURCE_LOOKAHEAD_CENSUS` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_CLAMP_VECTORS` | `VICTORY_CLAMP_VECTORS` | [batch.rs](crates/victory-gpu/src/indirect/batch.rs) |
| `KHYZRO_CLOSED_PLAN` | `VICTORY_CLOSED_PLAN` | Compatibility alias |
| `KHYZRO_COALESCE_GLOBAL_EPOCH` | `VICTORY_COALESCE_GLOBAL_EPOCH` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_COALESCE_UAV` | `VICTORY_COALESCE_UAV` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_COLD_TITLE_SLOTS` | `VICTORY_COLD_TITLE_SLOTS` | Compatibility alias |
| `KHYZRO_COLOR_GPU_MEMORY` | `VICTORY_COLOR_GPU_MEMORY` | [color_memory.rs](crates/victory-gpu/src/color_memory.rs) |
| `KHYZRO_COLOR_READ_SAMPLE` | `VICTORY_COLOR_READ_SAMPLE` | [color_reads.rs](crates/victory-gpu/src/color_reads.rs) |
| `KHYZRO_COMBINE_FETCH` | `VICTORY_COMBINE_FETCH` | Compatibility alias |
| `KHYZRO_COMING_AT_SUBMIT` | `VICTORY_COMING_AT_SUBMIT` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_COMING_WAITS` | `VICTORY_COMING_WAITS` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_COMMIT_FLOOR_MB` | `VICTORY_COMMIT_FLOOR_MB` | [commit.rs](crates/victory-gpu/src/commit.rs) |
| `KHYZRO_COMMIT_LOW_MB` | `VICTORY_COMMIT_LOW_MB` | [commit.rs](crates/victory-gpu/src/commit.rs) |
| `KHYZRO_COMMIT_VALVE` | `VICTORY_COMMIT_VALVE` | [commit.rs](crates/victory-gpu/src/commit.rs) |
| `KHYZRO_COMPILER_GUARD` | `VICTORY_COMPILER_GUARD` | [make.rs](crates/victory-gpu/src/pipeline/make.rs) |
| `KHYZRO_COMPUTE_LATE_WAIT_MS` | `VICTORY_COMPUTE_LATE_WAIT_MS` | Compatibility alias |
| `KHYZRO_COMPUTE_WAIT_MS` | `VICTORY_COMPUTE_WAIT_MS` | Compatibility alias |
| `KHYZRO_CONSOLE` | `VICTORY_CONSOLE` | [Americas-SeriesX.cmd](Americas-SeriesX.cmd) |
| `KHYZRO_COPY_FILTER` | `VICTORY_COPY_FILTER` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_COPY_IN_ORDER` | `VICTORY_COPY_IN_ORDER` | [queue.rs](crates/victory-gpu/src/queue.rs) |
| `KHYZRO_COPY_JOB_MIB` | `VICTORY_COPY_JOB_MIB` | Compatibility alias |
| `KHYZRO_CS_DERIVATIVES` | `VICTORY_CS_DERIVATIVES` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_CUBE_ARRAYS` | `VICTORY_CUBE_ARRAYS` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_CUBE_DIRECT` | `VICTORY_CUBE_DIRECT` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_CUBE_LEAN` | `VICTORY_CUBE_LEAN` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_CUBE_NEG` | `VICTORY_CUBE_NEG` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_CUBE_REPORT` | `VICTORY_CUBE_REPORT` | [cube.rs](crates/victory-shader/src/emit/lower/cube.rs) |
| `KHYZRO_CULL_FLOOR_MB` | `VICTORY_CULL_FLOOR_MB` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_CULL_JOB_SHADER` | `VICTORY_CULL_JOB_SHADER` | [tree_jobs.rs](crates/victory-gpu/src/host/tree_jobs.rs) |
| `KHYZRO_CUT_READS` | `VICTORY_CUT_READS` | [early.rs](crates/victory-gpu/src/host/early.rs) |
| `KHYZRO_CUT_TABLES` | `VICTORY_CUT_TABLES` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_CVT_LEAN` | `VICTORY_CVT_LEAN` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_D3D12_ADAPTER` | `VICTORY_D3D12_ADAPTER` | [known.rs](crates/victory-gpu/src/pipeline/known.rs) |
| `KHYZRO_DEFAULT_STANDIN` | `VICTORY_DEFAULT_STANDIN` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_DEFER_CARD_TRIM` | `VICTORY_NATIVE60_DEFER_CARD_TRIM` | [env.rs](crates/victory-core/src/env.rs) |
| `KHYZRO_DEPTH_FULL_CLEAR_SKIP` | `VICTORY_DEPTH_FULL_CLEAR_SKIP` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_DESCRIPTOR_RESERVE` | `VICTORY_DESCRIPTOR_RESERVE` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_DEV_MODE` | `VICTORY_DEV_MODE` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_DIAGNOSTIC_SCREENSHOT_DIR` | `VICTORY_DIAGNOSTIC_SCREENSHOT_DIR` | [screenshot.rs](crates/victory-gpu/src/screenshot.rs) |
| `KHYZRO_DIRECT_ALIAS` | `VICTORY_DIRECT_ALIAS` | [resource.rs](crates/victory-gpu/src/resource.rs) |
| `KHYZRO_DIRTY_UAV_RESOURCES` | `VICTORY_DIRTY_UAV_RESOURCES` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_DISPLAY_PROFILE_TEST_IMAGE` | `VICTORY_DISPLAY_PROFILE_TEST_IMAGE` | Compatibility alias |
| `KHYZRO_DLSS` | `VICTORY_DLSS` | [dlss.rs](crates/victory-gpu/src/dlss.rs) |
| `KHYZRO_DLSS_FG_MULT` | `VICTORY_DLSS_FG_MULT` | [dlss.rs](crates/victory-gpu/src/dlss.rs) |
| `KHYZRO_DLSS_FRAMEGEN` | `VICTORY_DLSS_FRAMEGEN` | [dlss.rs](crates/victory-gpu/src/dlss.rs) |
| `KHYZRO_DLSS_PRESET` | `VICTORY_DLSS_PRESET` | [dlss.rs](crates/victory-gpu/src/dlss.rs) |
| `KHYZRO_DOF` | `VICTORY_DOF` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_DRAW_BINDING_UPDATES` | `VICTORY_DRAW_BINDING_UPDATES` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_DRAW_NATIVE_HEAP_MEMO` | `VICTORY_DRAW_NATIVE_HEAP_MEMO` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_DSTORAGE_HEADROOM` | `VICTORY_DSTORAGE_HEADROOM` | [dstorage.rs](crates/victory-hle/src/modules/dstorage.rs) |
| `KHYZRO_DSTORAGE_ORDER` | `VICTORY_DSTORAGE_ORDER` | [dstorage.rs](crates/victory-hle/src/modules/dstorage.rs) |
| `KHYZRO_DSTORAGE_PRIORITY` | `VICTORY_DSTORAGE_PRIORITY` | [dstorage.rs](crates/victory-hle/src/modules/dstorage.rs) |
| `KHYZRO_DSTORAGE_STAGE_DECODE` | `VICTORY_DSTORAGE_STAGE_DECODE` | [dstorage.rs](crates/victory-hle/src/modules/dstorage.rs) |
| `KHYZRO_DSTORAGE_WAKE` | `VICTORY_DSTORAGE_WAKE` | [dstorage.rs](crates/victory-hle/src/modules/dstorage.rs) |
| `KHYZRO_DSTORAGE_WORKERS` | `VICTORY_DSTORAGE_WORKERS` | [dstorage.rs](crates/victory-hle/src/modules/dstorage.rs) |
| `KHYZRO_DUMP_CDXIL` | `VICTORY_DUMP_CDXIL` | [read_windows.rs](crates/victory-shader/src/read_windows.rs) |
| `KHYZRO_DXIL_UAV_INVENTORY` | `VICTORY_DXIL_UAV_INVENTORY` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_DYN_SLAB` | `VICTORY_DYN_SLAB` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_DYNAMIC_CHUNKS` | `VICTORY_DYNAMIC_CHUNKS` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_EARLY_DEPTH` | `VICTORY_EARLY_DEPTH` | [settings.rs](crates/victory-shader/src/emit/lower/settings.rs) |
| `KHYZRO_EARLY_READS` | `VICTORY_EARLY_READS` | [early.rs](crates/victory-gpu/src/host/early.rs) |
| `KHYZRO_EFFECT_CLOCK` | `VICTORY_EFFECT_CLOCK` | [effect_clock.rs](crates/victory-gpu/src/host/effect_clock.rs) |
| `KHYZRO_EFFECT_FRAMES` | `VICTORY_EFFECT_FRAMES` | [effect_clock.rs](crates/victory-gpu/src/host/effect_clock.rs) |
| `KHYZRO_EFFECT_MESH_COUNTS` | `VICTORY_EFFECT_MESH_COUNTS` | [effect_clock.rs](crates/victory-gpu/src/host/effect_clock.rs) |
| `KHYZRO_EVICT_FOR_ROOM` | `VICTORY_EVICT_FOR_ROOM` | [resource.rs](crates/victory-gpu/src/resource.rs) |
| `KHYZRO_EXACT_BARRIER_OWNER` | `VICTORY_EXACT_BARRIER_OWNER` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_F16_MODE` | `VICTORY_F16_MODE` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_F32_DENORM` | `VICTORY_F32_DENORM` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_F9_MATERIAL_DIR` | `VICTORY_F9_MATERIAL_DIR` | [screenshot.rs](crates/victory-gpu/src/screenshot.rs) |
| `KHYZRO_F9_VEHICLE_SHADERS` | `VICTORY_F9_VEHICLE_SHADERS` | [vehicle_writer.rs](crates/victory-gpu/src/capture/vehicle_writer.rs) |
| `KHYZRO_FACADE_DEPTH_DIR` | `VICTORY_FACADE_DEPTH_DIR` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_FACADE_LOD` | `VICTORY_FACADE_LOD` | [facade_lod.rs](crates/victory-gpu/src/facade_lod.rs) |
| `KHYZRO_FACADE_LOD_FORCE0` | `VICTORY_FACADE_LOD_FORCE0` | [facade_lod.rs](crates/victory-shader/src/emit/facade_lod.rs) |
| `KHYZRO_FACADE_LOD_FORCE0_SLOTS` | `VICTORY_FACADE_LOD_FORCE0_SLOTS` | [facade_lod.rs](crates/victory-shader/src/emit/facade_lod.rs) |
| `KHYZRO_FACADE_LOD_FRAMES` | `VICTORY_FACADE_LOD_FRAMES` | [facade_lod.rs](crates/victory-gpu/src/facade_lod.rs) |
| `KHYZRO_FACADE_LOD_MIP0` | `VICTORY_FACADE_LOD_MIP0` | [facade_lod.rs](crates/victory-shader/src/emit/facade_lod.rs) |
| `KHYZRO_FACADE_LOD_MS` | `VICTORY_FACADE_LOD_MS` | [facade_lod.rs](crates/victory-gpu/src/facade_lod.rs) |
| `KHYZRO_FACADE_LOD_RECT` | `VICTORY_FACADE_LOD_RECT` | [facade_lod.rs](crates/victory-shader/src/emit/facade_lod.rs) |
| `KHYZRO_FACADE_LOD_STRIDE` | `VICTORY_FACADE_LOD_STRIDE` | [facade_lod.rs](crates/victory-shader/src/emit/facade_lod.rs) |
| `KHYZRO_FALLBACK_HEAPS` | `VICTORY_FALLBACK_HEAPS` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_FAST_MATH` | `VICTORY_FAST_MATH` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_FAULT_SOFT_BATCH` | `VICTORY_FAULT_SOFT_BATCH` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_FAULT_SOFT_SHORT` | `VICTORY_FAULT_SOFT_SHORT` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_FFX_SCALE` | `VICTORY_FFX_SCALE` | [resolution.rs](crates/victory-loader/src/resolution.rs) |
| `KHYZRO_FIDELITYFX_DIR` | `VICTORY_FIDELITYFX_DIR` | [config.rs](crates/victory-core/src/config.rs) |
| `KHYZRO_FIDELITYFX_FRAMEGEN` | `VICTORY_FIDELITYFX_FRAMEGEN` | Compatibility alias |
| `KHYZRO_FILE_CACHE` | `VICTORY_FILE_CACHE` | Compatibility alias |
| `KHYZRO_FILE_PHYSICAL` | `VICTORY_FILE_PHYSICAL` | Compatibility alias |
| `KHYZRO_FILTER_ADAPT` | `VICTORY_FILTER_ADAPT` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_FILTER_SOFT_READ_BATCH` | `VICTORY_FILTER_SOFT_READ_BATCH` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_FIRSTLANE_UNIFORM` | `VICTORY_FIRSTLANE_UNIFORM` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_FLASH_DROP` | `VICTORY_FLASH_DROP` | [flash.rs](crates/victory-gpu/src/flash.rs) |
| `KHYZRO_FLASH_NAMES` | `VICTORY_FLASH_NAMES` | [flash.rs](crates/victory-gpu/src/flash.rs) |
| `KHYZRO_FLASH_WATCH` | `VICTORY_FLASH_WATCH` | [flash.rs](crates/victory-gpu/src/flash.rs) |
| `KHYZRO_FOLIAGE_SAMPLES` | `VICTORY_FOLIAGE_SAMPLES` | [facade_lod.rs](crates/victory-shader/src/emit/facade_lod.rs) |
| `KHYZRO_FOUND_SCOPED` | `VICTORY_FOUND_SCOPED` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_FRAME_INTERVAL_MS` | `VICTORY_FRAME_INTERVAL_MS` | [frame.rs](crates/victory-gpu/src/frame.rs) |
| `KHYZRO_FRAMEGEN_AHEAD` | `VICTORY_FRAMEGEN_AHEAD` | Compatibility alias |
| `KHYZRO_FRAMEGEN_DEBUG` | `VICTORY_FRAMEGEN_DEBUG` | [framegen.rs](crates/victory-gpu/src/framegen.rs) |
| `KHYZRO_FRAMEGEN_HUDLESS` | `VICTORY_FRAMEGEN_HUDLESS` | [framegen.rs](crates/victory-gpu/src/framegen.rs) |
| `KHYZRO_FRAMEGEN_VERSION` | `VICTORY_FRAMEGEN_VERSION` | [framegen.rs](crates/victory-gpu/src/framegen.rs) |
| `KHYZRO_FRONT_FANOUT` | `VICTORY_FRONT_FANOUT` | [refresh.rs](crates/victory-gpu/src/host/refresh.rs) |
| `KHYZRO_FRONT_FANOUT_MIN_MIB` | `VICTORY_FRONT_FANOUT_MIN_MIB` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_FRONT_FAST_WIDE` | `VICTORY_FRONT_FAST_WIDE` | [refresh.rs](crates/victory-gpu/src/host/refresh.rs) |
| `KHYZRO_FROZEN_BUFFER_READS` | `VICTORY_FROZEN_BUFFER_READS` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_FROZEN_UAV_CENSUS` | `VICTORY_FROZEN_UAV_CENSUS` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_FSR_4K` | `VICTORY_FSR_4K` | [framegen.rs](crates/victory-gpu/src/framegen.rs) |
| `KHYZRO_FSR_FRAMEGEN` | `VICTORY_FSR_FRAMEGEN` | [framegen.rs](crates/victory-gpu/src/framegen.rs) |
| `KHYZRO_FSR_PC` | `VICTORY_FSR_PC` | Compatibility alias |
| `KHYZRO_FSR_VERSION` | `VICTORY_FSR_VERSION` | [fidelityfx.rs](crates/victory-hle/src/modules/fidelityfx.rs) |
| `KHYZRO_FULL_SMALL_KB` | `VICTORY_FULL_SMALL_KB` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_FULL_STANDIN` | `VICTORY_FULL_STANDIN` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_GATHER_OPTIMIZE` | `VICTORY_GATHER_OPTIMIZE` | [Americas-SeriesX.cmd](Americas-SeriesX.cmd) |
| `KHYZRO_GEOMETRY_ALL_INPUTS` | `VICTORY_GEOMETRY_ALL_INPUTS` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_BIND_HISTORY` | `VICTORY_GEOMETRY_BIND_HISTORY` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_CANDIDATES` | `VICTORY_GEOMETRY_CANDIDATES` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_CPU_ONLY` | `VICTORY_GEOMETRY_CPU_ONLY` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_DISPATCH` | `VICTORY_GEOMETRY_DISPATCH` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_DISPATCH_SHADER` | `VICTORY_GEOMETRY_DISPATCH_SHADER` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_LIST_BINDINGS` | `VICTORY_GEOMETRY_LIST_BINDINGS` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_MESH_WINDOW` | `VICTORY_GEOMETRY_MESH_WINDOW` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_POINT` | `VICTORY_GEOMETRY_POINT` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_PROBE` | `VICTORY_GEOMETRY_PROBE` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_PRODUCERS` | `VICTORY_GEOMETRY_PRODUCERS` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_RASTER_COUNTS` | `VICTORY_GEOMETRY_RASTER_COUNTS` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_RTV_SLOT` | `VICTORY_GEOMETRY_RTV_SLOT` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_SAMPLES` | `VICTORY_GEOMETRY_SAMPLES` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_SCALE_SCENE_POINT` | `VICTORY_GEOMETRY_SCALE_SCENE_POINT` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_SHADER` | `VICTORY_GEOMETRY_SHADER` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_SPANS` | `VICTORY_GEOMETRY_SPANS` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_THREAD_LOG` | `VICTORY_GEOMETRY_THREAD_LOG` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_TRACKED_ONLY` | `VICTORY_GEOMETRY_TRACKED_ONLY` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_TRIGGER` | `VICTORY_GEOMETRY_TRIGGER` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_VIEW_BYTES` | `VICTORY_GEOMETRY_VIEW_BYTES` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_VIEW_HEADER` | `VICTORY_GEOMETRY_VIEW_HEADER` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GEOMETRY_WINDOW` | `VICTORY_GEOMETRY_WINDOW` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_GLASS_SSR` | `VICTORY_GLASS_SSR` | [glass_ssr.rs](crates/victory-loader/src/glass_ssr.rs) |
| `KHYZRO_GPU_ONLY` | `VICTORY_GPU_ONLY` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_GPU_PASS_TRACE` | `VICTORY_GPU_PASS_TRACE` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_GPU_PASS_WINDOW_MS` | `VICTORY_GPU_PASS_WINDOW_MS` | [rtstamps.rs](crates/victory-gpu/src/host/rtstamps.rs) |
| `KHYZRO_GPU_RO_SKIP` | `VICTORY_GPU_RO_SKIP` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_GUARD_ALIAS_REGIONS` | `VICTORY_GUARD_ALIAS_REGIONS` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_GUARD_HOT` | `VICTORY_GUARD_HOT` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_GUARD_PROOF` | `VICTORY_GUARD_PROOF` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_GUARD_RUNS` | `VICTORY_GUARD_RUNS` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_GUEST_BARRIER_EPOCH` | `VICTORY_GUEST_BARRIER_EPOCH` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_GUEST_VRS` | `VICTORY_NATIVE60_GUEST_VRS` | [env.rs](crates/victory-core/src/env.rs) |
| `KHYZRO_HEAP_BUFFER_CACHE` | `VICTORY_HEAP_BUFFER_CACHE` | Compatibility alias |
| `KHYZRO_HEAP_LATE_COPY` | `VICTORY_HEAP_LATE_COPY` | [late_copy.rs](crates/victory-gpu/src/host/late_copy.rs) |
| `KHYZRO_HEAP_LATE_COPY_BYTES` | `VICTORY_HEAP_LATE_COPY_BYTES` | [late_copy.rs](crates/victory-gpu/src/host/late_copy.rs) |
| `KHYZRO_HEAP_LATE_GAPS` | `VICTORY_HEAP_LATE_GAPS` | [heap_gaps.rs](crates/victory-gpu/src/draw/heap_gaps.rs) |
| `KHYZRO_HEAP_RECORDS_IN_PLACE` | `VICTORY_HEAP_RECORDS_IN_PLACE` | Compatibility alias |
| `KHYZRO_HEAP_SKIP_IDENTICAL` | `VICTORY_HEAP_SKIP_IDENTICAL` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_HEAP_SYNC_COALESCE` | `VICTORY_HEAP_SYNC_COALESCE` | [Americas-SeriesX.cmd](Americas-SeriesX.cmd) |
| `KHYZRO_HEAP_TEXTURES_HANDED_MS` | `VICTORY_HEAP_TEXTURES_HANDED_MS` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_HEAP_TEXTURES_PIECE_MS` | `VICTORY_HEAP_TEXTURES_PIECE_MS` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_HELPER_PRIORITY` | `VICTORY_HELPER_PRIORITY` | Compatibility alias |
| `KHYZRO_HOLES_ONCE` | `VICTORY_HOLES_ONCE` | Compatibility alias |
| `KHYZRO_HOT_PIXEL_REMAT` | `VICTORY_HOT_PIXEL_REMAT` | [mod.rs](crates/victory-shader/src/emit/mod.rs) |
| `KHYZRO_HUD_CORNER` | `VICTORY_HUD_CORNER` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_HUD_CPU_RAM` | `VICTORY_HUD_CPU_RAM` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_HUD_DEV` | `VICTORY_HUD_DEV` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_HUD_GRAPH` | `VICTORY_HUD_GRAPH` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_HUD_OPACITY` | `VICTORY_HUD_OPACITY` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_HUD_STYLE` | `VICTORY_HUD_STYLE` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_IDLE_PROFILE` | `VICTORY_IDLE_PROFILE` | [idle_profile.rs](crates/victory-gpu/src/idle_profile.rs) |
| `KHYZRO_INDIRECT_BATCH_COUNT` | `VICTORY_INDIRECT_BATCH_COUNT` | [batch.rs](crates/victory-gpu/src/indirect/batch.rs) |
| `KHYZRO_INDIRECT_BATCH_NOTES` | `VICTORY_INDIRECT_BATCH_NOTES` | [batch.rs](crates/victory-gpu/src/indirect/batch.rs) |
| `KHYZRO_INDIRECT_BATCH_WIDE` | `VICTORY_INDIRECT_BATCH_WIDE` | [batch.rs](crates/victory-gpu/src/indirect/batch.rs) |
| `KHYZRO_INDIRECT_CLAMP` | `VICTORY_INDIRECT_CLAMP` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_INPLACE_TELL` | `VICTORY_INPLACE_TELL` | [inplace.rs](crates/victory-gpu/src/inplace.rs) |
| `KHYZRO_ISA_ALL` | `VICTORY_ISA_ALL` | [isa_tests.rs](crates/victory-shader/src/emit/isa_tests.rs) |
| `KHYZRO_ISA_ONLY` | `VICTORY_ISA_ONLY` | [isa_tests.rs](crates/victory-shader/src/emit/isa_tests.rs) |
| `KHYZRO_JOIN_BARRIERS` | `VICTORY_JOIN_BARRIERS` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_JOIN_BARRIERS_MORE` | `VICTORY_JOIN_BARRIERS_MORE` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_JOIN_BORROW` | `VICTORY_JOIN_BORROW` | [behind.rs](crates/victory-gpu/src/queue/behind.rs) |
| `KHYZRO_JOIN_CLAMP_BARRIERS` | `VICTORY_JOIN_CLAMP_BARRIERS` | [batch.rs](crates/victory-gpu/src/indirect/batch.rs) |
| `KHYZRO_JOIN_SEND` | `VICTORY_JOIN_SEND` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_KBM_PC` | `VICTORY_KBM_PC` | Compatibility alias |
| `KHYZRO_KEEP_GPU_WRITTEN` | `VICTORY_KEEP_GPU_WRITTEN` | [texture.rs](crates/victory-gpu/src/texture.rs) |
| `KHYZRO_KEEP_OTHER` | `VICTORY_KEEP_OTHER` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_KEEP_OTHER_MS` | `VICTORY_KEEP_OTHER_MS` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_KEEP_SHOWN_FULL` | `VICTORY_KEEP_SHOWN_FULL` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_KEYMAP` | `VICTORY_KEYMAP` | [gameinput.rs](crates/victory-hle/src/modules/gameinput.rs) |
| `KHYZRO_L0_BUFFER_CENSUS` | `VICTORY_L0_BUFFER_CENSUS` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_LAND_HELPER` | `VICTORY_LAND_HELPER` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_LANE_CORE` | `VICTORY_LANE_CORE` | [cores.rs](crates/victory-gpu/src/cores.rs) |
| `KHYZRO_LANE_PRIORITY` | `VICTORY_LANE_PRIORITY` | [cores.rs](crates/victory-gpu/src/cores.rs) |
| `KHYZRO_LARGE_CARD_POOL` | `VICTORY_LARGE_CARD_POOL` | [card_pool.rs](crates/victory-gpu/src/card_pool.rs) |
| `KHYZRO_LARGE_REFRESH_ORDER` | `VICTORY_LARGE_REFRESH_ORDER` | [refresh_probe.rs](crates/victory-gpu/src/refresh_probe.rs) |
| `KHYZRO_LASER_DEPTH` | `VICTORY_LASER_DEPTH` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_LATE_COUNTS` | `VICTORY_LATE_COUNTS` | [late.rs](crates/victory-gpu/src/late.rs) |
| `KHYZRO_LATER` | `VICTORY_LATER` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_LAUNCH_GPU_PROFILE` | `AMERICAS_LAUNCH_GPU_PROFILE` | [Americas-Runtime.ps1](Americas-Runtime.ps1) |
| `KHYZRO_LAUNCH_RUNNER` | `AMERICAS_LAUNCH_RUNNER` | [Americas-Runtime.ps1](Americas-Runtime.ps1) |
| `KHYZRO_LDS_FLAGS` | `VICTORY_LDS_FLAGS` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_LEAVE_OUT` | `VICTORY_LEAVE_OUT` | [make.rs](crates/victory-gpu/src/pipeline/make.rs) |
| `KHYZRO_LEGACY_FINITE` | `VICTORY_LEGACY_FINITE` | [opt_tests.rs](crates/victory-dxil/src/bitcode/opt_tests.rs) |
| `KHYZRO_LEGACY_MUL` | `VICTORY_LEGACY_MUL` | [bitcode.rs](crates/victory-dxil/src/bitcode.rs) |
| `KHYZRO_LEVELS_MIDWAY` | `VICTORY_LEVELS_MIDWAY` | [resource.rs](crates/victory-gpu/src/resource.rs) |
| `KHYZRO_LIBRARY` | `VICTORY_LIBRARY` | Compatibility alias |
| `KHYZRO_LIBRARY_SAVE_S` | `VICTORY_LIBRARY_SAVE_S` | Compatibility alias |
| `KHYZRO_LIBRARY_STATIC_SAMPLERS` | `VICTORY_LIBRARY_STATIC_SAMPLERS` | [library.rs](crates/victory-gpu/src/pipeline/library.rs) |
| `KHYZRO_LIBRARY_STORE_LATER` | `VICTORY_LIBRARY_STORE_LATER` | Compatibility alias |
| `KHYZRO_LICM_CBUF` | `VICTORY_LICM_CBUF` | [opt_tests.rs](crates/victory-dxil/src/bitcode/opt_tests.rs) |
| `KHYZRO_LIGHT_PROBE` | `VICTORY_LIGHT_PROBE` | [lightprobe.rs](crates/victory-gpu/src/lightprobe.rs) |
| `KHYZRO_LIGHT_PROBE_LUX` | `VICTORY_LIGHT_PROBE_LUX` | [lightprobe.rs](crates/victory-gpu/src/lightprobe.rs) |
| `KHYZRO_LIST_IDLE_MOST` | `VICTORY_LIST_IDLE_MOST` | Compatibility alias |
| `KHYZRO_LIST_IDLE_TRIM_S` | `VICTORY_LIST_IDLE_TRIM_S` | Compatibility alias |
| `KHYZRO_LIST_OTHER` | `VICTORY_LIST_OTHER` | [cores.rs](crates/victory-gpu/src/cores.rs) |
| `KHYZRO_LIST_PRIORITY` | `VICTORY_LIST_PRIORITY` | [cores.rs](crates/victory-gpu/src/cores.rs) |
| `KHYZRO_LIVE_DUMP` | `VICTORY_LIVE_DUMP` | [live.rs](crates/victory-dxil/src/bitcode/live.rs) |
| `KHYZRO_LIVE_MEASUREMENT` | `AMERICAS_LIVE_MEASUREMENT` | [Americas-Runtime.ps1](Americas-Runtime.ps1) |
| `KHYZRO_LOD_SCALE` | `VICTORY_LOD_SCALE` | [detail.rs](crates/victory-loader/src/detail.rs) |
| `KHYZRO_LOD_WATCH` | `VICTORY_LOD_WATCH` | [lod_watch.rs](crates/victory-gpu/src/host/lod_watch.rs) |
| `KHYZRO_LOD_WATCH_NOTIFY` | `VICTORY_LOD_WATCH_NOTIFY` | [lod_watch.rs](crates/victory-gpu/src/host/lod_watch.rs) |
| `KHYZRO_LOG_FILE` | `VICTORY_LOG_FILE` | [last_words.rs](crates/victory-core/src/last_words.rs) |
| `KHYZRO_LOOP_EXIT` | `VICTORY_LOOP_EXIT` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_LOOP_EXITS` | `VICTORY_LOOP_EXITS` | [loops.rs](crates/victory-dxil/src/bitcode/loops.rs) |
| `KHYZRO_MADE_PADDED` | `VICTORY_MADE_PADDED` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_MAP_RUNS` | `VICTORY_MAP_RUNS` | [xmem.rs](crates/victory-hle/src/modules/xmem.rs) |
| `KHYZRO_MAP_SAME` | `VICTORY_MAP_SAME` | [xmem.rs](crates/victory-hle/src/modules/xmem.rs) |
| `KHYZRO_MAPPED_NO_READBACK` | `VICTORY_MAPPED_NO_READBACK` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_MAPPING_RANGES` | `VICTORY_MAPPING_RANGES` | [watch_tests.rs](crates/victory-gpu/src/watch_tests.rs) |
| `KHYZRO_MASK_RECIPES` | `VICTORY_MASK_RECIPES` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_MATERIAL_LAYERS` | `VICTORY_MATERIAL_LAYERS` | [facade_lod.rs](crates/victory-shader/src/emit/facade_lod.rs) |
| `KHYZRO_MATERIAL_SAMPLES` | `VICTORY_MATERIAL_SAMPLES` | [facade_lod.rs](crates/victory-shader/src/emit/facade_lod.rs) |
| `KHYZRO_MATERIAL_TERMS` | `VICTORY_MATERIAL_TERMS` | [facade_lod.rs](crates/victory-shader/src/emit/facade_lod.rs) |
| `KHYZRO_MEMO_ROOM` | `VICTORY_MEMO_ROOM` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_MEMORY_CARD_SHARE` | `VICTORY_MEMORY_CARD_SHARE` | [memory.rs](crates/victory-gpu/src/memory.rs) |
| `KHYZRO_MEMORY_CATEGORIES` | `VICTORY_MEMORY_CATEGORIES` | [copystat.rs](crates/victory-gpu/src/copystat.rs) |
| `KHYZRO_MEMORY_EVICT_ABOVE_MB` | `VICTORY_MEMORY_EVICT_ABOVE_MB` | [memory.rs](crates/victory-gpu/src/memory.rs) |
| `KHYZRO_MEMORY_EVICT_FRAMES` | `VICTORY_MEMORY_EVICT_FRAMES` | [memory.rs](crates/victory-gpu/src/memory.rs) |
| `KHYZRO_MESH_ASSET` | `VICTORY_MESH_ASSET` | [mesh_asset.rs](crates/victory-gpu/src/host/mesh_asset.rs) |
| `KHYZRO_MESH_CLAMP_FAST` | `VICTORY_MESH_CLAMP_FAST` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_MESH_DECISION` | `VICTORY_MESH_DECISION` | [mesh_asset.rs](crates/victory-gpu/src/host/mesh_asset.rs) |
| `KHYZRO_MESH_DECISION_CALLERS` | `VICTORY_MESH_DECISION_CALLERS` | [mesh_asset.rs](crates/victory-gpu/src/host/mesh_asset.rs) |
| `KHYZRO_MESH_PALETTE_BYTES` | `VICTORY_MESH_PALETTE_BYTES` | [geometry_probe.rs](crates/victory-gpu/src/host/geometry_probe.rs) |
| `KHYZRO_MESH_PALETTE_LOOKUPS` | `VICTORY_MESH_PALETTE_LOOKUPS` | [facade_lod.rs](crates/victory-shader/src/emit/facade_lod.rs) |
| `KHYZRO_MESH_RUNTIME_COUNTS` | `VICTORY_MESH_RUNTIME_COUNTS` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_MESH_SPLIT` | `VICTORY_MESH_SPLIT` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_METER_THREAD` | `VICTORY_METER_THREAD` | [present.rs](crates/victory-gpu/src/host/present.rs) |
| `KHYZRO_MIMALLOC` | `VICTORY_MIMALLOC` | [bigalloc.rs](crates/victory-gpu/src/bigalloc.rs) |
| `KHYZRO_MIRROR_CACHE_SHARDS` | `VICTORY_MIRROR_CACHE_SHARDS` | [templates.rs](crates/victory-gpu/src/descriptor/host/templates.rs) |
| `KHYZRO_MIRROR_RESOLVE_TRACE` | `VICTORY_MIRROR_RESOLVE_TRACE` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_MOTION_EDGES` | `VICTORY_MOTION_EDGES` | [temporal_guard.rs](crates/victory-gpu/src/temporal_guard.rs) |
| `KHYZRO_MOUSE_CURVE` | `VICTORY_MOUSE_CURVE` | [gameinput_mouse.rs](crates/victory-hle/src/modules/gameinput_mouse.rs) |
| `KHYZRO_MOUSE_DEADZONE` | `VICTORY_MOUSE_DEADZONE` | [gameinput_mouse.rs](crates/victory-hle/src/modules/gameinput_mouse.rs) |
| `KHYZRO_MOUSE_HIDE` | `VICTORY_MOUSE_HIDE` | [gameinput_mouse.rs](crates/victory-hle/src/modules/gameinput_mouse.rs) |
| `KHYZRO_MOUSE_PAD` | `VICTORY_MOUSE_PAD` | [gameinput_mouse.rs](crates/victory-hle/src/modules/gameinput_mouse.rs) |
| `KHYZRO_MOUSE_SENS` | `VICTORY_MOUSE_SENS` | [gameinput_mouse.rs](crates/victory-hle/src/modules/gameinput_mouse.rs) |
| `KHYZRO_MOUSE_TEST` | `VICTORY_MOUSE_TEST` | [gameinput_mouse.rs](crates/victory-hle/src/modules/gameinput_mouse.rs) |
| `KHYZRO_MOUSE_WINDOW_MS` | `VICTORY_MOUSE_WINDOW_MS` | [gameinput_mouse.rs](crates/victory-hle/src/modules/gameinput_mouse.rs) |
| `KHYZRO_MOVE_CACHED_TWINS` | `VICTORY_MOVE_CACHED_TWINS` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_NAMED_TEXTURE_UAV` | `VICTORY_NAMED_TEXTURE_UAV` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_NARROW_GLOBALS` | `VICTORY_NARROW_GLOBALS` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_NATIVE_FP16` | `VICTORY_NATIVE_FP16` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_NATIVE_Q2` | `VICTORY_NATIVE_Q2` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_NATIVE_STATS` | `VICTORY_NATIVE_STATS` | Compatibility alias |
| `KHYZRO_NATIVE_WAVE64` | `VICTORY_NATIVE_WAVE64` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_NATIVE60_AMBIENT_BYPASS` | `VICTORY_NATIVE60_AMBIENT_BYPASS` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_NATIVE60_AMBIENT_HALF` | `VICTORY_NATIVE60_AMBIENT_HALF` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_NATIVE60_AMBIENT_HALF_LDS` | `VICTORY_NATIVE60_AMBIENT_HALF_LDS` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_NATIVE60_AMBIENT_R9_FAST` | `VICTORY_NATIVE60_AMBIENT_R9_FAST` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_NATIVE60_AO_ROTATE` | `VICTORY_NATIVE60_AO_ROTATE` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_NATIVE60_AO_TAPS` | `VICTORY_NATIVE60_AO_TAPS` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_NATIVE60_CAUSTICS_DXIL` | `VICTORY_NATIVE60_CAUSTICS_DXIL` | [pipeline.rs](crates/victory-gpu/src/pipeline.rs) |
| `KHYZRO_NATIVE60_CAUSTICS_LITE` | `VICTORY_NATIVE60_CAUSTICS_LITE` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_NATIVE60_COMPUTE_DXIL` | `VICTORY_NATIVE60_COMPUTE_DXIL` | [pipeline.rs](crates/victory-gpu/src/pipeline.rs) |
| `KHYZRO_NATIVE60_COMPUTE_UAV_CENSUS` | `VICTORY_NATIVE60_COMPUTE_UAV_CENSUS` | [legacy_uav_census.rs](crates/victory-gpu/src/host/rec/legacy_uav_census.rs) |
| `KHYZRO_NATIVE60_DECALS_SHORT` | `VICTORY_NATIVE60_DECALS_SHORT` | [rt_preset.rs](crates/victory-loader/src/rt_preset.rs) |
| `KHYZRO_NATIVE60_GI_FAST` | `VICTORY_NATIVE60_GI_FAST` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_NATIVE60_GI_SINGLE_LAYER` | `VICTORY_NATIVE60_GI_SINGLE_LAYER` | [rt_preset.rs](crates/victory-loader/src/rt_preset.rs) |
| `KHYZRO_NATIVE60_GI_TILE_CACHE` | `VICTORY_NATIVE60_GI_TILE_CACHE` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_NATIVE60_HELPER_UAV_TAIL` | `VICTORY_NATIVE60_HELPER_UAV_TAIL` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_NATIVE60_RADIANCE_FILTER_DXIL` | `VICTORY_NATIVE60_RADIANCE_FILTER_DXIL` | [pipeline.rs](crates/victory-gpu/src/pipeline.rs) |
| `KHYZRO_NATIVE60_REFLECTION_QUARTER` | `VICTORY_NATIVE60_REFLECTION_QUARTER` | [rt_preset.rs](crates/victory-loader/src/rt_preset.rs) |
| `KHYZRO_NATIVE60_SCREENPROBES_4RAYS` | `VICTORY_NATIVE60_SCREENPROBES_4RAYS` | [rt_preset.rs](crates/victory-loader/src/rt_preset.rs) |
| `KHYZRO_NATIVE60_TAA_SINGLE_TAP` | `VICTORY_NATIVE60_TAA_SINGLE_TAP` | [pipeline.rs](crates/victory-gpu/src/pipeline.rs) |
| `KHYZRO_NATIVE60_TEMPORAL2_DXIL` | `VICTORY_NATIVE60_TEMPORAL2_DXIL` | [pipeline.rs](crates/victory-gpu/src/pipeline.rs) |
| `KHYZRO_NATIVE60_TERRAIN_GLINTS_LITE` | `VICTORY_NATIVE60_TERRAIN_GLINTS_LITE` | [pipeline.rs](crates/victory-gpu/src/pipeline.rs) |
| `KHYZRO_NATIVE60_ZERO_OPERATION` | `VICTORY_NATIVE60_ZERO_OPERATION` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_NONCOHERENT_NO_BACK` | `VICTORY_NONCOHERENT_NO_BACK` | [xmem.rs](crates/victory-hle/src/modules/xmem.rs) |
| `KHYZRO_NULL_COPY` | `VICTORY_NULL_COPY` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_NULL_UAV_TRACE` | `VICTORY_NULL_UAV_TRACE` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_NVIDIA` | `VICTORY_NVIDIA` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_NVIDIA_LIBRARY_LOADS` | `VICTORY_NVIDIA_LIBRARY_LOADS` | [library.rs](crates/victory-gpu/src/pipeline/library.rs) |
| `KHYZRO_OCCLUSION_FAR` | `VICTORY_OCCLUSION_FAR` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_OFF16_COPIES` | `VICTORY_OFF16_COPIES` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_OUTPUT` | `VICTORY_OUTPUT` | [guest_vrs.rs](crates/victory-gpu/src/list/guest_vrs.rs) |
| `KHYZRO_OVERLAY` | `VICTORY_OVERLAY` | [overlay.rs](crates/victory-gpu/src/overlay.rs) |
| `KHYZRO_OVERLAY_SCALE` | `VICTORY_OVERLAY_SCALE` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_OVERLAY_SHOTS` | `VICTORY_OVERLAY_SHOTS` | [shots.rs](crates/victory-gpu/src/overlay/shots.rs) |
| `KHYZRO_OWN_CPUS` | `VICTORY_OWN_CPUS` | Compatibility alias |
| `KHYZRO_P99_DEFERRED` | `VICTORY_P99_DEFERRED` | [p99_trace.rs](crates/victory-gpu/src/host/p99_trace.rs) |
| `KHYZRO_P99_TRACE` | `VICTORY_P99_TRACE` | [p99_trace.rs](crates/victory-gpu/src/host/p99_trace.rs) |
| `KHYZRO_PAGE90_METERS` | `VICTORY_PAGE90_METERS` | [page90.rs](crates/victory-gpu/src/page90.rs) |
| `KHYZRO_PAGE90_SPARSE` | `VICTORY_PAGE90_SPARSE` | [page90.rs](crates/victory-gpu/src/page90.rs) |
| `KHYZRO_PAGE90_TRACE` | `VICTORY_PAGE90_TRACE` | [page90.rs](crates/victory-gpu/src/page90.rs) |
| `KHYZRO_PANEL_LOG` | `VICTORY_PANEL_LOG` | [panel.rs](crates/victory-gpu/src/host/panel.rs) |
| `KHYZRO_PARTICLE_DEPTH` | `VICTORY_PARTICLE_DEPTH` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_PARTLY_CLAMP` | `VICTORY_PARTLY_CLAMP` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_PASS_AFTER_MESH_VIEW` | `VICTORY_PASS_AFTER_MESH_VIEW` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_PASS_COLOR_SEQUENCE` | `VICTORY_PASS_COLOR_SEQUENCE` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_PASS_COMPACT` | `VICTORY_PASS_COMPACT` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_PASS_FRAMES` | `VICTORY_PASS_FRAMES` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_PASS_IMAGES` | `VICTORY_PASS_IMAGES` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_PASS_TIMES_MS` | `VICTORY_PASS_TIMES_MS` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_PERSISTENT_TEXTURE_RECHECK` | `VICTORY_PERSISTENT_TEXTURE_RECHECK` | Compatibility alias |
| `KHYZRO_PIN_JOINS` | `VICTORY_PIN_JOINS` | [live.rs](crates/victory-dxil/src/bitcode/live.rs) |
| `KHYZRO_PIPELINE_CACHED_MS` | `VICTORY_PIPELINE_CACHED_MS` | [library.rs](crates/victory-gpu/src/pipeline/library.rs) |
| `KHYZRO_PIPELINE_DESCRIPTION_PROBE` | `VICTORY_PIPELINE_DESCRIPTION_PROBE` | [serialized_pipeline.rs](crates/victory-gpu/src/device/serialized_pipeline.rs) |
| `KHYZRO_PLACED_BY_VIEW` | `VICTORY_PLACED_BY_VIEW` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_PLACED_COPIED` | `VICTORY_PLACED_COPIED` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_PLACED_IN_PLACE` | `VICTORY_PLACED_IN_PLACE` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_PLACED_OTHERS` | `VICTORY_PLACED_OTHERS` | [card_steps.rs](crates/victory-gpu/src/host/card_steps.rs) |
| `KHYZRO_PLACED_QUICK` | `VICTORY_PLACED_QUICK` | [resource.rs](crates/victory-gpu/src/resource.rs) |
| `KHYZRO_PLACED_READERS` | `VICTORY_PLACED_READERS` | [place.rs](crates/victory-gpu/src/host/place.rs) |
| `KHYZRO_PLACED_SHARDS` | `VICTORY_PLACED_SHARDS` | [resource.rs](crates/victory-gpu/src/resource.rs) |
| `KHYZRO_PLACED_STEPS` | `VICTORY_PLACED_STEPS` | [place.rs](crates/victory-gpu/src/host/place.rs) |
| `KHYZRO_PLACED_THROUGH` | `VICTORY_PLACED_THROUGH` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_PLAIN_TARGET_READ` | `VICTORY_PLAIN_TARGET_READ` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_PLANE_NOW` | `VICTORY_PLANE_NOW` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_PLANES` | `VICTORY_PLANES` | [compose.rs](crates/victory-gpu/src/compose.rs) |
| `KHYZRO_PLAYER_SCREENSHOT_DIR` | `VICTORY_PLAYER_SCREENSHOT_DIR` | [screenshot.rs](crates/victory-gpu/src/screenshot.rs) |
| `KHYZRO_POOL_BLOCK_MB` | `VICTORY_POOL_BLOCK_MB` | [pool.rs](crates/victory-gpu/src/pool.rs) |
| `KHYZRO_POOL_EVACUATE` | `VICTORY_POOL_EVACUATE` | [resource.rs](crates/victory-gpu/src/resource.rs) |
| `KHYZRO_POOL_RIPENER` | `VICTORY_POOL_RIPENER` | [pool.rs](crates/victory-gpu/src/pool.rs) |
| `KHYZRO_PORT_ALL` | `VICTORY_PORT_ALL` | Compatibility alias |
| `KHYZRO_PORT_CBV` | `VICTORY_PORT_CBV` | [bitcode.rs](crates/victory-dxil/src/bitcode.rs) |
| `KHYZRO_PORT_CBV_PLACE` | `VICTORY_PORT_CBV_PLACE` | [port_cbv.rs](crates/victory-gpu/src/port_cbv.rs) |
| `KHYZRO_PORT_CBV_TABLES` | `VICTORY_PORT_CBV_TABLES` | [port_cbv.rs](crates/victory-gpu/src/port_cbv.rs) |
| `KHYZRO_PORT_CONSTANTS` | `VICTORY_PORT_CONSTANTS` | [upcheck.rs](crates/victory-gpu/src/host/upcheck.rs) |
| `KHYZRO_PORT_DESCRIPTORS` | `VICTORY_PORT_DESCRIPTORS` | [port_descriptors.rs](crates/victory-gpu/src/port_descriptors.rs) |
| `KHYZRO_PORT_DESCRIPTORS_CHECK` | `VICTORY_PORT_DESCRIPTORS_CHECK` | [port_descriptors.rs](crates/victory-gpu/src/port_descriptors.rs) |
| `KHYZRO_PORT_DESCRIPTORS_EVERY` | `VICTORY_PORT_DESCRIPTORS_EVERY` | [port_descriptors.rs](crates/victory-gpu/src/port_descriptors.rs) |
| `KHYZRO_PORT_EXACT_PLACED` | `VICTORY_PORT_EXACT_PLACED` | [port.rs](crates/victory-gpu/src/port.rs) |
| `KHYZRO_PORT_GUARD` | `VICTORY_PORT_GUARD` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_PORT_GUARD_PLAN` | `VICTORY_PORT_GUARD_PLAN` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_PORT_JOURNAL` | `VICTORY_PORT_JOURNAL` | [port_journal.rs](crates/victory-gpu/src/port_journal.rs) |
| `KHYZRO_PRECISE_BARRIERS` | `VICTORY_PRECISE_BARRIERS` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_PRELUDE_STAMPS` | `VICTORY_PRELUDE_STAMPS` | [spans.rs](crates/victory-gpu/src/host/spans.rs) |
| `KHYZRO_PREP_CSV` | `VICTORY_PREP_CSV` | [refresh.rs](crates/victory-gpu/src/host/refresh.rs) |
| `KHYZRO_PREP_LIGHT_HOLDS` | `VICTORY_PREP_LIGHT_HOLDS` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_PRESENT_TIMES` | `VICTORY_PRESENT_TIMES` | [present.rs](crates/victory-gpu/src/host/present.rs) |
| `KHYZRO_PREUPLOAD` | `VICTORY_PREUPLOAD` | [preupload.rs](crates/victory-gpu/src/host/preupload.rs) |
| `KHYZRO_PRIORITIZE_SLOW_REFRESHES` | `VICTORY_PRIORITIZE_SLOW_REFRESHES` | [Americas-SeriesX.cmd](Americas-SeriesX.cmd) |
| `KHYZRO_PROBE_DITHER` | `VICTORY_PROBE_DITHER` | [ambient.rs](crates/victory-gpu/src/ambient.rs) |
| `KHYZRO_Q2_BOUNDARY` | `VICTORY_Q2_BOUNDARY` | [behind.rs](crates/victory-gpu/src/queue/behind.rs) |
| `KHYZRO_Q2_OVERLAP_CENSUS` | `VICTORY_Q2_OVERLAP_CENSUS` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_QUAD_FLOW` | `VICTORY_QUAD_FLOW` | [lower.rs](crates/victory-shader/src/emit/lower.rs) |
| `KHYZRO_QUAD_GUARD` | `VICTORY_QUAD_GUARD` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_QUALITY_NATIVE` | `VICTORY_QUALITY_NATIVE` | [pass_images.rs](crates/victory-gpu/src/capture/pass_images.rs) |
| `KHYZRO_QUERY_EARLY` | `VICTORY_QUERY_EARLY` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_QUEUE_SUSPEND` | `VICTORY_QUEUE_SUSPEND` | [queue.rs](crates/victory-gpu/src/queue.rs) |
| `KHYZRO_QUEUE_TRACE_VALUES` | `VICTORY_QUEUE_TRACE_VALUES` | [behind.rs](crates/victory-gpu/src/queue/behind.rs) |
| `KHYZRO_QUICK_CLEAN` | `VICTORY_QUICK_CLEAN` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_RAW_MOVE_PROBE` | `VICTORY_RAW_MOVE_PROBE` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_READ_KEEP_MB` | `VICTORY_READ_KEEP_MB` | Compatibility alias |
| `KHYZRO_READBACK_POOL` | `VICTORY_READBACK_POOL` | Compatibility alias |
| `KHYZRO_READBACK_POOL_MB` | `VICTORY_READBACK_POOL_MB` | Compatibility alias |
| `KHYZRO_READY_UPLOAD_WORKER` | `VICTORY_READY_UPLOAD_WORKER` | [upload_ready.rs](crates/victory-gpu/src/host/upload_ready.rs) |
| `KHYZRO_REC` | `VICTORY_REC` | [flashrec.rs](crates/victory-gpu/src/flashrec.rs) |
| `KHYZRO_REC_AUTO` | `VICTORY_REC_AUTO` | [flashrec.rs](crates/victory-gpu/src/flashrec.rs) |
| `KHYZRO_REC_AUTO_COOLDOWN` | `VICTORY_REC_AUTO_COOLDOWN` | [flashrec.rs](crates/victory-gpu/src/flashrec.rs) |
| `KHYZRO_REC_AUTO_MAX` | `VICTORY_REC_AUTO_MAX` | [flashrec.rs](crates/victory-gpu/src/flashrec.rs) |
| `KHYZRO_REC_FOLDER` | `VICTORY_REC_FOLDER` | [flashrec.rs](crates/victory-gpu/src/flashrec.rs) |
| `KHYZRO_REC_GB` | `VICTORY_REC_GB` | [flashrec.rs](crates/victory-gpu/src/flashrec.rs) |
| `KHYZRO_REC_HZB` | `VICTORY_REC_HZB` | [flashrec.rs](crates/victory-gpu/src/flashrec.rs) |
| `KHYZRO_REC_WIDE` | `VICTORY_REC_WIDE` | [flashrec.rs](crates/victory-gpu/src/flashrec.rs) |
| `KHYZRO_RECHECK_ALWAYS` | `VICTORY_RECHECK_ALWAYS` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_RECOMP` | `VICTORY_RECOMP` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_RECOMP_ALLOC` | `VICTORY_RECOMP_ALLOC` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_RECOMP_LOD` | `VICTORY_RECOMP_LOD` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_RECOMP_LOOKUP` | `VICTORY_RECOMP_LOOKUP` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_RECOMP_READBACK` | `VICTORY_RECOMP_READBACK` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_RECOMP_RENDER` | `VICTORY_RECOMP_RENDER` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_RECOMP_RING` | `VICTORY_RECOMP_RING` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_RECOMP_SKIP_SAME` | `VICTORY_RECOMP_SKIP_SAME` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_RECOMP_SPATIAL` | `VICTORY_RECOMP_SPATIAL` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_RECOMP_SYNC` | `VICTORY_RECOMP_SYNC` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_RECOMP_TABLES` | `VICTORY_RECOMP_TABLES` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_RECORD_TAILS` | `VICTORY_RECORD_TAILS` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_REFLECT_GLASS` | `VICTORY_REFLECT_GLASS` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_REFLECT_RAYMISS` | `VICTORY_REFLECT_RAYMISS` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_REFLECT_SKYLIT` | `VICTORY_REFLECT_SKYLIT` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_REFLECT_STANDIN` | `VICTORY_REFLECT_STANDIN` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_REFLECT_STANDIN_LEAST` | `VICTORY_REFLECT_STANDIN_LEAST` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_REFLECT_STANDIN_MOST` | `VICTORY_REFLECT_STANDIN_MOST` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_REFLECT_WATER` | `VICTORY_REFLECT_WATER` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_REFRESH_LATE_PRIORITY` | `VICTORY_REFRESH_LATE_PRIORITY` | [refresh_priority.rs](crates/victory-gpu/src/host/refresh_priority.rs) |
| `KHYZRO_REFRESH_MIX` | `VICTORY_REFRESH_MIX` | [refresh_probe.rs](crates/victory-gpu/src/refresh_probe.rs) |
| `KHYZRO_REFRESH_OVERLAP` | `VICTORY_REFRESH_OVERLAP` | [refresh_probe.rs](crates/victory-gpu/src/refresh_probe.rs) |
| `KHYZRO_REFRESH_OVERLAP_TIMES` | `VICTORY_REFRESH_OVERLAP_TIMES` | [refresh_probe.rs](crates/victory-gpu/src/refresh_probe.rs) |
| `KHYZRO_REFRESH_OVERLAP_VERIFY` | `VICTORY_REFRESH_OVERLAP_VERIFY` | [refresh_probe.rs](crates/victory-gpu/src/refresh_probe.rs) |
| `KHYZRO_REFRESH_RESERVE_LONGEST` | `VICTORY_REFRESH_RESERVE_LONGEST` | [refresh_priority.rs](crates/victory-gpu/src/host/refresh_priority.rs) |
| `KHYZRO_REFRESH_RETAIN_LATE` | `VICTORY_REFRESH_RETAIN_LATE` | [refresh_priority.rs](crates/victory-gpu/src/host/refresh_priority.rs) |
| `KHYZRO_REFRESH_REUSE` | `VICTORY_REFRESH_REUSE` | [refresh_probe.rs](crates/victory-gpu/src/refresh_probe.rs) |
| `KHYZRO_REFRESH_TAIL` | `VICTORY_REFRESH_TAIL` | [refresh_tail.rs](crates/victory-gpu/src/host/refresh_tail.rs) |
| `KHYZRO_REFRESH_TIMES` | `VICTORY_REFRESH_TIMES` | [refresh_probe.rs](crates/victory-gpu/src/refresh_probe.rs) |
| `KHYZRO_REFRESH_TRANSFER_FEEDBACK` | `VICTORY_REFRESH_TRANSFER_FEEDBACK` | [refresh_priority.rs](crates/victory-gpu/src/host/refresh_priority.rs) |
| `KHYZRO_REFRESH_VERIFY` | `VICTORY_REFRESH_VERIFY` | [refresh_probe.rs](crates/victory-gpu/src/refresh_probe.rs) |
| `KHYZRO_REGION_QUERY` | `VICTORY_REGION_QUERY` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_RELEASE_DYNAMIC_REFS` | `VICTORY_RELEASE_DYNAMIC_REFS` | Compatibility alias |
| `KHYZRO_REMAT` | `VICTORY_REMAT` | [loops.rs](crates/victory-dxil/src/bitcode/loops.rs) |
| `KHYZRO_RENDER_DXIL` | `VICTORY_NATIVE60_RENDER_DXIL` | [pipeline.rs](crates/victory-gpu/src/pipeline.rs) |
| `KHYZRO_RENDER_SCALE` | `VICTORY_RENDER_SCALE` | [guest_vrs.rs](crates/victory-gpu/src/list/guest_vrs.rs) |
| `KHYZRO_REPLAY_MERGE_QUIET` | `VICTORY_REPLAY_MERGE_QUIET` | [edit.rs](crates/victory-replay/src/edit.rs) |
| `KHYZRO_REPLAY_MOVED_TWINS` | `VICTORY_REPLAY_MOVED_TWINS` | [play.rs](crates/victory-replay/src/play.rs) |
| `KHYZRO_REPLAY_RAW_VIEWS` | `VICTORY_REPLAY_RAW_VIEWS` | [play.rs](crates/victory-replay/src/play.rs) |
| `KHYZRO_REPLAY_TWIN_SLOT` | `VICTORY_REPLAY_TWIN_SLOT` | [play.rs](crates/victory-replay/src/play.rs) |
| `KHYZRO_REQUIRE_GPU_TEST` | `VICTORY_REQUIRE_GPU_TEST` | [tests.rs](crates/victory-shader/src/emit/tests.rs) |
| `KHYZRO_RESERVE_MB` | `VICTORY_RESERVE_MB` | [last_words.rs](crates/victory-core/src/last_words.rs) |
| `KHYZRO_RESIDENCY` | `VICTORY_RESIDENCY` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_RESIDENCY_LIMITED` | `VICTORY_RESIDENCY_LIMITED` | [residency.rs](crates/victory-gpu/src/residency.rs) |
| `KHYZRO_RESIDENT_BUFFER_POOL` | `VICTORY_RESIDENT_BUFFER_POOL` | [card_pool.rs](crates/victory-gpu/src/card_pool.rs) |
| `KHYZRO_RESIDENT_TEXTURE_VIEW` | `VICTORY_RESIDENT_TEXTURE_VIEW` | Compatibility alias |
| `KHYZRO_RESOURCE_BARRIERS` | `VICTORY_RESOURCE_BARRIERS` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_RESTORE_TEXTURE_ALIASES` | `VICTORY_RESTORE_TEXTURE_ALIASES` | Compatibility alias |
| `KHYZRO_RGA_HASHES` | `VICTORY_RGA_HASHES` | [host.rs](crates/victory-gpu/src/pipeline/host.rs) |
| `KHYZRO_RGA_INPUTS` | `VICTORY_RGA_INPUTS` | [host.rs](crates/victory-gpu/src/pipeline/host.rs) |
| `KHYZRO_ROOM_HOLES` | `VICTORY_ROOM_HOLES` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_ROOT_REACH_KB` | `VICTORY_ROOT_REACH_KB` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_RPF_FOCUS` | `VICTORY_RPF_FOCUS` | [rpf_trace.rs](crates/victory-gpu/src/rpf_trace.rs) |
| `KHYZRO_RPF_TRACE` | `VICTORY_RPF_TRACE` | [rpf_trace.rs](crates/victory-gpu/src/rpf_trace.rs) |
| `KHYZRO_RT_ORDER_PASSES` | `VICTORY_RT_ORDER_PASSES` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_RT_PRESET` | `VICTORY_RT_PRESET` | [mod.rs](crates/victory-gpu/src/ambient/mod.rs) |
| `KHYZRO_RT_RAY_COMPACT_BASE` | `VICTORY_RT_RAY_COMPACT_BASE` | [rt_ray_probe.rs](crates/victory-gpu/src/draw/rt_ray_probe.rs) |
| `KHYZRO_RT_RAY_PROBE` | `VICTORY_RT_RAY_PROBE` | [rt_ray_probe.rs](crates/victory-gpu/src/draw/rt_ray_probe.rs) |
| `KHYZRO_RT_RAY_PROBE_INDEX` | `VICTORY_RT_RAY_PROBE_INDEX` | [rt_ray_probe.rs](crates/victory-gpu/src/draw/rt_ray_probe.rs) |
| `KHYZRO_RT_RAY_WINDOW_MS` | `VICTORY_RT_RAY_WINDOW_MS` | [rt_ray_probe.rs](crates/victory-gpu/src/draw/rt_ray_probe.rs) |
| `KHYZRO_RT_STAMPS` | `VICTORY_RT_STAMPS` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_RUNNER` | `VICTORY_RUNNER` | [Americas-SeriesX.cmd](Americas-SeriesX.cmd) |
| `KHYZRO_SAFE_SINGLE_WAVE` | `VICTORY_SAFE_SINGLE_WAVE` | [mod.rs](crates/victory-shader/src/emit/mod.rs) |
| `KHYZRO_SAME_CHECKED` | `VICTORY_SAME_CHECKED` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_SAMPLE_MASK` | `VICTORY_SAMPLE_MASK` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_SAMPLER_ORDER` | `VICTORY_SAMPLER_ORDER` | [known.rs](crates/victory-gpu/src/pipeline/known.rs) |
| `KHYZRO_SAVE_PROFILE` | `VICTORY_SAVE_PROFILE` | [Americas-Runtime.ps1](Americas-Runtime.ps1) |
| `KHYZRO_SCALAR_PIN` | `VICTORY_SCALAR_PIN` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_SCALAR_SPLITS` | `VICTORY_SCALAR_SPLITS` | Compatibility alias |
| `KHYZRO_SCOPED_SHADOW_RANGES` | `VICTORY_SCOPED_SHADOW_RANGES` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_SCRATCH_CARD` | `VICTORY_SCRATCH_CARD` | [scratch.rs](crates/victory-gpu/src/host/scratch.rs) |
| `KHYZRO_SCRATCH_SPARE_MB` | `VICTORY_SCRATCH_SPARE_MB` | Compatibility alias |
| `KHYZRO_SCREENSHOT_DIR` | `VICTORY_SCREENSHOT_DIR` | [player_window_tests.rs](crates/victory-gpu/src/host/player_window_tests.rs) |
| `KHYZRO_SECTION_MB` | `VICTORY_SECTION_MB` | [xmem.rs](crates/victory-hle/src/modules/xmem.rs) |
| `KHYZRO_SEGMENT_TIGHT` | `VICTORY_SEGMENT_TIGHT` | Compatibility alias |
| `KHYZRO_SEND_BEFORE_COMPARE` | `VICTORY_SEND_BEFORE_COMPARE` | [early_compare.rs](crates/victory-gpu/src/host/early_compare.rs) |
| `KHYZRO_SEND_BEFORE_COMPARE_AB_FROM_FRAME` | `VICTORY_SEND_BEFORE_COMPARE_AB_FROM_FRAME` | [early_compare.rs](crates/victory-gpu/src/host/early_compare.rs) |
| `KHYZRO_SEND_BEFORE_LARGE_REFRESH` | `VICTORY_SEND_BEFORE_LARGE_REFRESH` | [behind.rs](crates/victory-gpu/src/queue/behind.rs) |
| `KHYZRO_SEND_LAND_HELPER` | `VICTORY_SEND_LAND_HELPER` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_SEND_LARGE_RESERVE` | `VICTORY_SEND_LARGE_RESERVE` | [send.rs](crates/victory-gpu/src/host/send.rs) |
| `KHYZRO_SEND_READY_PREFIX` | `VICTORY_SEND_READY_PREFIX` | [ready_prefix.rs](crates/victory-gpu/src/host/ready_prefix.rs) |
| `KHYZRO_SEND_SPARE_MB` | `VICTORY_SEND_SPARE_MB` | Compatibility alias |
| `KHYZRO_SEND_STAGE` | `VICTORY_SEND_STAGE` | [descriptor.rs](crates/victory-gpu/src/descriptor.rs) |
| `KHYZRO_SERIALIZED_COMPUTE` | `VICTORY_SERIALIZED_COMPUTE` | [serialized_pipeline.rs](crates/victory-gpu/src/device/serialized_pipeline.rs) |
| `KHYZRO_SERIALIZED_GRAPHICS` | `VICTORY_SERIALIZED_GRAPHICS` | [serialized_pipeline.rs](crates/victory-gpu/src/device/serialized_pipeline.rs) |
| `KHYZRO_SERIALIZED_GRAPHICS_TEMPLATES` | `VICTORY_SERIALIZED_GRAPHICS_TEMPLATES` | [serialized_pipeline.rs](crates/victory-gpu/src/device/serialized_pipeline.rs) |
| `KHYZRO_SERIES_X_BUFFER_SAMPLE` | `VICTORY_SERIES_X_BUFFER_SAMPLE` | [color_reads.rs](crates/victory-gpu/src/color_reads.rs) |
| `KHYZRO_SGPR_PIN` | `VICTORY_SGPR_PIN` | [live.rs](crates/victory-dxil/src/bitcode/live.rs) |
| `KHYZRO_SHADER_FRESH` | `VICTORY_SHADER_FRESH` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_SHADER_KEY` | `VICTORY_SHADER_KEY` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_SHADER_PACK` | `VICTORY_SHADER_PACK` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_SHADER_REPLACE` | `VICTORY_SHADER_REPLACE` | [pipeline.rs](crates/victory-gpu/src/pipeline.rs) |
| `KHYZRO_SHADOW_REFRESH_BUDGET_US` | `VICTORY_SHADOW_REFRESH_BUDGET_US` | [budget.rs](crates/victory-gpu/src/host/refresh/budget.rs) |
| `KHYZRO_SHADOW_STAGE` | `VICTORY_SHADOW_STAGE` | [early_stage.rs](crates/victory-gpu/src/shadow/early_stage.rs) |
| `KHYZRO_SHARED_16M_RESERVE` | `VICTORY_SHARED_16M_RESERVE` | [scratch.rs](crates/victory-gpu/src/host/scratch.rs) |
| `KHYZRO_SHARED_2M_RESERVE` | `VICTORY_SHARED_2M_RESERVE` | [scratch.rs](crates/victory-gpu/src/host/scratch.rs) |
| `KHYZRO_SHARED_4M_RESERVE` | `VICTORY_SHARED_4M_RESERVE` | [scratch.rs](crates/victory-gpu/src/host/scratch.rs) |
| `KHYZRO_SHARED_8M_RESERVE` | `VICTORY_SHARED_8M_RESERVE` | [scratch.rs](crates/victory-gpu/src/host/scratch.rs) |
| `KHYZRO_SHARED_REFILL` | `VICTORY_SHARED_REFILL` | [scratch.rs](crates/victory-gpu/src/host/scratch.rs) |
| `KHYZRO_SHARED_SECTION_SHADOW` | `VICTORY_SHARED_SECTION_SHADOW` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_SHARED_SMALL_RESERVE` | `VICTORY_SHARED_SMALL_RESERVE` | [scratch.rs](crates/victory-gpu/src/host/scratch.rs) |
| `KHYZRO_SINGLE_COPY` | `VICTORY_SINGLE_COPY` | Compatibility alias |
| `KHYZRO_SIZE_FROM_TABLE` | `VICTORY_SIZE_FROM_TABLE` | [shader.rs](crates/victory-shader/src/emit/shader.rs) |
| `KHYZRO_SKIN_PACK` | `VICTORY_SKIN_PACK` | [skin_submit.rs](crates/victory-gpu/src/host/skin_submit.rs) |
| `KHYZRO_SKIN_SUBMIT` | `VICTORY_SKIN_SUBMIT` | [skin_submit.rs](crates/victory-gpu/src/host/skin_submit.rs) |
| `KHYZRO_SKIP_BINK` | `VICTORY_SKIP_BINK` | [Americas-Runtime.ps1](Americas-Runtime.ps1) |
| `KHYZRO_SKIP_EMPTY_LISTS` | `VICTORY_SKIP_EMPTY_LISTS` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_SKIP_FORWARD` | `VICTORY_SKIP_FORWARD` | [loops.rs](crates/victory-dxil/src/bitcode/loops.rs) |
| `KHYZRO_SKIP_WRITTEN_STAGING` | `VICTORY_SKIP_WRITTEN_STAGING` | [gpu_written.rs](crates/victory-gpu/src/texture/gpu_written.rs) |
| `KHYZRO_SMALL_BUFFER_BARRIER_LIMIT` | `VICTORY_SMALL_BUFFER_BARRIER_LIMIT` | [barrier_census.rs](crates/victory-gpu/src/list/barrier_census.rs) |
| `KHYZRO_SMALL_BUFFER_BARRIER_SET` | `VICTORY_SMALL_BUFFER_BARRIER_SET` | [barrier_census.rs](crates/victory-gpu/src/list/barrier_census.rs) |
| `KHYZRO_SMALL_CULL` | `VICTORY_SMALL_CULL` | [detail.rs](crates/victory-loader/src/detail.rs) |
| `KHYZRO_SNAPSHOT_UAV_TABLES` | `VICTORY_SNAPSHOT_UAV_TABLES` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_SOFT_AHEAD` | `VICTORY_SOFT_AHEAD` | [soft.rs](crates/victory-hle/src/modules/xmem/soft.rs) |
| `KHYZRO_SOFT_DIRTY_4K` | `VICTORY_SOFT_DIRTY_4K` | [soft.rs](crates/victory-gpu/src/soft.rs) |
| `KHYZRO_SOFT_EVERY_TIME` | `VICTORY_SOFT_EVERY_TIME` | [soft.rs](crates/victory-gpu/src/soft.rs) |
| `KHYZRO_SOFT_KNOWN` | `VICTORY_SOFT_KNOWN` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_SOFT_PAGES` | `VICTORY_SOFT_PAGES` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_SOFT_PUBLISH_BATCH` | `VICTORY_SOFT_PUBLISH_BATCH` | [soft.rs](crates/victory-hle/src/modules/xmem/soft.rs) |
| `KHYZRO_SOFT_QUIET_CHECK` | `VICTORY_SOFT_QUIET_CHECK` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_SOFT_STAMP_PARTS` | `VICTORY_SOFT_STAMP_PARTS` | [soft.rs](crates/victory-gpu/src/soft.rs) |
| `KHYZRO_SOFT_STORAGE_ALIAS` | `VICTORY_SOFT_STORAGE_ALIAS` | [soft.rs](crates/victory-hle/src/modules/xmem/soft.rs) |
| `KHYZRO_SOFT_TITLE_MAPS` | `VICTORY_SOFT_TITLE_MAPS` | [soft.rs](crates/victory-hle/src/modules/xmem/soft.rs) |
| `KHYZRO_SOFT_TOLD` | `VICTORY_SOFT_TOLD` | [soft.rs](crates/victory-gpu/src/soft.rs) |
| `KHYZRO_SOFT_WRITE_PAGES` | `VICTORY_SOFT_WRITE_PAGES` | [dstorage.rs](crates/victory-hle/src/modules/dstorage.rs) |
| `KHYZRO_SPAN_CSV` | `VICTORY_SPAN_CSV` | [spans.rs](crates/victory-gpu/src/host/spans.rs) |
| `KHYZRO_SPLIT_WHOLE` | `VICTORY_SPLIT_WHOLE` | Compatibility alias |
| `KHYZRO_STAGING_BAR` | `VICTORY_STAGING_BAR` | Compatibility alias |
| `KHYZRO_STAGING_IDLE_MS` | `VICTORY_STAGING_IDLE_MS` | Compatibility alias |
| `KHYZRO_STAGING_MAX_MB` | `VICTORY_STAGING_MAX_MB` | Compatibility alias |
| `KHYZRO_STAGING_QUEUE_AHEAD` | `VICTORY_STAGING_QUEUE_AHEAD` | [shadow_queue_probe.rs](crates/victory-gpu/src/shadow_queue_probe.rs) |
| `KHYZRO_STALE_DRAW` | `VICTORY_STALE_DRAW` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_STALE_DRAW_KB` | `VICTORY_STALE_DRAW_KB` | [watchdraw.rs](crates/victory-gpu/src/watchdraw.rs) |
| `KHYZRO_STANDIN_PICTURES` | `VICTORY_STANDIN_PICTURES` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_STARTUP_CARD` | `VICTORY_STARTUP_CARD` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_STARTUP_CARD_UNTIL_SHADERS` | `VICTORY_STARTUP_CARD_UNTIL_SHADERS` | [panel.rs](crates/victory-gpu/src/host/panel.rs) |
| `KHYZRO_STATS_LOG` | `VICTORY_STATS_LOG` | [logging.rs](crates/victory-core/src/logging.rs) |
| `KHYZRO_STREAMLINE_DIR` | `VICTORY_STREAMLINE_DIR` | [config.rs](crates/victory-core/src/config.rs) |
| `KHYZRO_SUBMIT_PREP` | `VICTORY_SUBMIT_PREP` | [prep.rs](crates/victory-gpu/src/host/prep.rs) |
| `KHYZRO_SUBMIT_PREP_CHECK` | `VICTORY_SUBMIT_PREP_CHECK` | [prep.rs](crates/victory-gpu/src/host/prep.rs) |
| `KHYZRO_SUBMIT_PREP_THREADS` | `VICTORY_SUBMIT_PREP_THREADS` | [prep.rs](crates/victory-gpu/src/host/prep.rs) |
| `KHYZRO_SUBMIT_SPLIT` | `VICTORY_SUBMIT_SPLIT` | Compatibility alias |
| `KHYZRO_SWEEP_ASYNC` | `VICTORY_SWEEP_ASYNC` | Compatibility alias |
| `KHYZRO_SWEEP_PER_HEAP` | `VICTORY_SWEEP_PER_HEAP` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_SYNC_CACHE_ONLY` | `VICTORY_SYNC_CACHE_ONLY` | [syncs.rs](crates/victory-gpu/src/list/syncs.rs) |
| `KHYZRO_SYNC_FINE` | `VICTORY_SYNC_FINE` | [descriptor.rs](crates/victory-gpu/src/descriptor.rs) |
| `KHYZRO_TAA2_DXIL` | `VICTORY_TAA2_DXIL` | [pipeline.rs](crates/victory-gpu/src/pipeline.rs) |
| `KHYZRO_TABLE_LOAD_REUSE` | `VICTORY_TABLE_LOAD_REUSE` | Compatibility alias |
| `KHYZRO_TABLES_TIMING` | `VICTORY_TABLES_TIMING` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_TARGET_BARRIERS` | `VICTORY_TARGET_BARRIERS` | [groups.rs](crates/victory-gpu/src/list/groups.rs) |
| `KHYZRO_TARGETED_BARRIERS` | `VICTORY_TARGETED_BARRIERS` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_TARGETS_ROOM_SETTLE` | `VICTORY_TARGETS_ROOM_SETTLE` | [resource.rs](crates/victory-gpu/src/resource.rs) |
| `KHYZRO_TEMPORAL_GUARD` | `VICTORY_TEMPORAL_GUARD` | [temporal_guard.rs](crates/victory-gpu/src/temporal_guard.rs) |
| `KHYZRO_TEMPORAL_REFLECT_CAP` | `VICTORY_TEMPORAL_REFLECT_CAP` | [ambient.rs](crates/victory-gpu/src/ambient.rs) |
| `KHYZRO_TERRAIN_INDIRECT_PRODUCER` | `VICTORY_TERRAIN_INDIRECT_PRODUCER` | [indirect.rs](crates/victory-gpu/src/indirect.rs) |
| `KHYZRO_TEST_FFX_MODULE` | `VICTORY_TEST_FFX_MODULE` | [scratch.rs](crates/victory-gpu/src/pipeline/scratch.rs) |
| `KHYZRO_TEST_GAME_EXE` | `VICTORY_TEST_GAME_EXE` | [lib.rs](crates/victory-recomp/src/lib.rs) |
| `KHYZRO_TEST_GRAPHICS_STATES` | `VICTORY_TEST_GRAPHICS_STATES` | [serialized_state.rs](crates/victory-gpu/src/pipeline/serialized_state.rs) |
| `KHYZRO_TEST_OPS` | `VICTORY_TEST_OPS` | [mod.rs](crates/victory-shader/src/emit/lower/mod.rs) |
| `KHYZRO_TEST_SERIALIZED_CACHE` | `VICTORY_TEST_SERIALIZED_CACHE` | [tests.rs](crates/victory-gpu/src/device/serialized_pipeline/tests.rs) |
| `KHYZRO_TEST_SERIALIZED_LIBRARY` | `VICTORY_TEST_SERIALIZED_LIBRARY` | [tests.rs](crates/victory-gpu/src/device/serialized_pipeline/tests.rs) |
| `KHYZRO_TEST_TERRAIN_PRODUCER` | `VICTORY_TEST_TERRAIN_PRODUCER` | [mod.rs](crates/victory-shader/src/emit/mod.rs) |
| `KHYZRO_TEX_PARK` | `VICTORY_TEX_PARK` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_TEX_PARK_AUTO_GB` | `VICTORY_TEX_PARK_AUTO_GB` | [pool.rs](crates/victory-gpu/src/pool.rs) |
| `KHYZRO_TEX_PARK_COMMIT_FLOOR_MB` | `VICTORY_TEX_PARK_COMMIT_FLOOR_MB` | [pool.rs](crates/victory-gpu/src/pool.rs) |
| `KHYZRO_TEX_PARK_FLOOR_MB` | `VICTORY_TEX_PARK_FLOOR_MB` | [pool.rs](crates/victory-gpu/src/pool.rs) |
| `KHYZRO_TEXBACK_ASIDE` | `VICTORY_TEXBACK_ASIDE` | [texback.rs](crates/victory-gpu/src/texback.rs) |
| `KHYZRO_TEXBACK_NOWAIT` | `VICTORY_TEXBACK_NOWAIT` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_TEXBACK_TILE_FIRST` | `VICTORY_TEXBACK_TILE_FIRST` | [texback.rs](crates/victory-gpu/src/texback.rs) |
| `KHYZRO_TEXTURE_LOOK_CAP` | `VICTORY_TEXTURE_LOOK_CAP` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_TEXTURE_LOOK_MS` | `VICTORY_TEXTURE_LOOK_MS` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_TEXTURE_MAX` | `VICTORY_TEXTURE_MAX` | [resource.rs](crates/victory-gpu/src/resource.rs) |
| `KHYZRO_TEXTURE_REPLACEMENT_PRIORITY` | `VICTORY_TEXTURE_REPLACEMENT_PRIORITY` | Compatibility alias |
| `KHYZRO_TEXTURE_SHARDS` | `VICTORY_TEXTURE_SHARDS` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_TEXTURE_STORE` | `VICTORY_TEXTURE_STORE` | [texstore.rs](crates/victory-gpu/src/texstore.rs) |
| `KHYZRO_TEXTURE_STREAM_FOCUS` | `VICTORY_TEXTURE_STREAM_FOCUS` | [stream_trace.rs](crates/victory-gpu/src/texture/stream_trace.rs) |
| `KHYZRO_TEXTURE_STREAM_TRACE` | `VICTORY_TEXTURE_STREAM_TRACE` | [stream_trace.rs](crates/victory-gpu/src/texture/stream_trace.rs) |
| `KHYZRO_TEXTURE_TRANSITION_CENSUS` | `VICTORY_TEXTURE_TRANSITION_CENSUS` | [texture.rs](crates/victory-gpu/src/list/barrier_census/texture.rs) |
| `KHYZRO_TEXTURES_LAND_US` | `VICTORY_TEXTURES_LAND_US` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_THIN_CSV` | `VICTORY_THIN_CSV` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_THIN_CULL_URGENT_FRONT` | `VICTORY_THIN_CULL_URGENT_FRONT` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_THIN_FOLLOW_THREADS` | `VICTORY_THIN_FOLLOW_THREADS` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_THIN_ORDER` | `VICTORY_THIN_ORDER` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_THIN_ORDER_MESHLETS` | `VICTORY_THIN_ORDER_MESHLETS` | [cull_order.rs](crates/victory-gpu/src/list/thin/cull_order.rs) |
| `KHYZRO_THIN_PRODUCER_FIRST` | `VICTORY_THIN_PRODUCER_FIRST` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_THIN_PRODUCERS_FREE` | `VICTORY_THIN_PRODUCERS_FREE` | [cull_order.rs](crates/victory-gpu/src/list/thin/cull_order.rs) |
| `KHYZRO_THIN_SPLIT` | `VICTORY_THIN_SPLIT` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_THIN_SPLIT_CHECK` | `VICTORY_THIN_SPLIT_CHECK` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_THIN_SPLIT_MIN` | `VICTORY_THIN_SPLIT_MIN` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_THIN_SPLIT_PARTS` | `VICTORY_THIN_SPLIT_PARTS` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_THIN_TAIL_SPLIT` | `VICTORY_THIN_TAIL_SPLIT` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_THIN_TRACE_WINDOW` | `VICTORY_THIN_TRACE_WINDOW` | [long_ops.rs](crates/victory-gpu/src/list/thin/long_ops.rs) |
| `KHYZRO_THIN_URGENT` | `VICTORY_THIN_URGENT` | [thin.rs](crates/victory-gpu/src/list/thin.rs) |
| `KHYZRO_TILED_LIGHT_DXC` | `VICTORY_TILED_LIGHT_DXC` | Compatibility alias |
| `KHYZRO_TIMELINE_GPU_TIMESTAMPS` | `VICTORY_TIMELINE_GPU_TIMESTAMPS` | [timeline.rs](crates/victory-gpu/src/timeline.rs) |
| `KHYZRO_TIMELINE_SLOW_FRAME_MS` | `VICTORY_TIMELINE_SLOW_FRAME_MS` | [record.rs](crates/victory-gpu/src/timeline/record.rs) |
| `KHYZRO_TIMELINE_WAIT_FOCUS` | `VICTORY_TIMELINE_WAIT_FOCUS` | [aside.rs](crates/victory-gpu/src/host/aside.rs) |
| `KHYZRO_TIMELINE_WAKERS` | `VICTORY_TIMELINE_WAKERS` | [record.rs](crates/victory-gpu/src/timeline/record.rs) |
| `KHYZRO_TIMER_LOG` | `VICTORY_TIMER_LOG` | [frame.rs](crates/victory-gpu/src/frame.rs) |
| `KHYZRO_TINT_REQUEST` | `VICTORY_TINT_REQUEST` | [screenshot.rs](crates/victory-gpu/src/screenshot.rs) |
| `KHYZRO_TITLE_CBV_ALIGN` | `VICTORY_TITLE_CBV_ALIGN` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_TITLE_FPS` | `VICTORY_TITLE_FPS` | [frame_rate.rs](crates/victory-loader/src/frame_rate.rs) |
| `KHYZRO_TITLE_FREE` | `VICTORY_TITLE_FREE` | [cores.rs](crates/victory-gpu/src/cores.rs) |
| `KHYZRO_TITLE_POLL_MID` | `VICTORY_TITLE_POLL_MID` | [title_pump.rs](crates/victory-hle/src/title_pump.rs) |
| `KHYZRO_TITLE_PUMP_POLL` | `VICTORY_TITLE_PUMP_POLL` | [title_pump.rs](crates/victory-hle/src/title_pump.rs) |
| `KHYZRO_TITLE_PUMP_RETIRE` | `VICTORY_TITLE_PUMP_RETIRE` | [title_pump.rs](crates/victory-hle/src/title_pump.rs) |
| `KHYZRO_TITLE_PUMP_WAIT_US` | `VICTORY_TITLE_PUMP_WAIT_US` | [title_pump.rs](crates/victory-hle/src/title_pump.rs) |
| `KHYZRO_TITLE_PUMP_WHY` | `VICTORY_TITLE_PUMP_WHY` | [title_pump.rs](crates/victory-hle/src/title_pump.rs) |
| `KHYZRO_TITLE_QUALITY` | `VICTORY_TITLE_QUALITY` | [title_quality.rs](crates/victory-loader/src/title_quality.rs) |
| `KHYZRO_TITLE_RING_PAGES` | `VICTORY_TITLE_RING_PAGES` | [constant_ring.rs](crates/victory-loader/src/constant_ring.rs) |
| `KHYZRO_TITLE_STREAM_PROBE` | `VICTORY_TITLE_STREAM_PROBE` | [title_stream.rs](crates/victory-hle/src/title_stream.rs) |
| `KHYZRO_TITLE_STREAM_RING` | `VICTORY_TITLE_STREAM_RING` | [stream_limits.rs](crates/victory-loader/src/stream_limits.rs) |
| `KHYZRO_TITLE_SUBMIT_MERGE` | `VICTORY_TITLE_SUBMIT_MERGE` | [early.rs](crates/victory-gpu/src/host/early.rs) |
| `KHYZRO_TITLE_TEX_JOB_CAPS` | `VICTORY_TITLE_TEX_JOB_CAPS` | [stream_limits.rs](crates/victory-loader/src/stream_limits.rs) |
| `KHYZRO_TITLE_TEX_POOL_MB` | `VICTORY_TITLE_TEX_POOL_MB` | [stream_limits.rs](crates/victory-loader/src/stream_limits.rs) |
| `KHYZRO_TRANSITION_LOOK` | `VICTORY_TRANSITION_LOOK` | [host.rs](crates/victory-gpu/src/host.rs) |
| `KHYZRO_TRANSLATE_CDXIL` | `VICTORY_TRANSLATE_CDXIL` | [dump_tests.rs](crates/victory-shader/src/resource/dump_tests.rs) |
| `KHYZRO_TRANSLATE_NO_RDNA` | `VICTORY_TRANSLATE_NO_RDNA` | [dump_tests.rs](crates/victory-shader/src/resource/dump_tests.rs) |
| `KHYZRO_TRANSLATE_NO_TWINS` | `VICTORY_TRANSLATE_NO_TWINS` | [dump_tests.rs](crates/victory-shader/src/resource/dump_tests.rs) |
| `KHYZRO_TRANSLATE_OUT` | `VICTORY_TRANSLATE_OUT` | [dump_tests.rs](crates/victory-shader/src/resource/dump_tests.rs) |
| `KHYZRO_TREE_BOUND` | `VICTORY_TREE_BOUND` | [bound.rs](crates/victory-gpu/src/host/tree_jobs/bound.rs) |
| `KHYZRO_TREE_JOBS` | `VICTORY_TREE_JOBS` | [tree_jobs.rs](crates/victory-gpu/src/host/tree_jobs.rs) |
| `KHYZRO_TREE_TRANSFORMS` | `VICTORY_TREE_TRANSFORMS` | [tree_jobs.rs](crates/victory-gpu/src/host/tree_jobs.rs) |
| `KHYZRO_TREE_VIEWS` | `VICTORY_TREE_VIEWS` | [tree_jobs.rs](crates/victory-gpu/src/host/tree_jobs.rs) |
| `KHYZRO_UAV_DIRTY` | `VICTORY_UAV_DIRTY` | [rec.rs](crates/victory-gpu/src/host/rec.rs) |
| `KHYZRO_ULTRAWIDE` | `VICTORY_ULTRAWIDE` | [resolution.rs](crates/victory-loader/src/resolution.rs) |
| `KHYZRO_UNDER_FUSED` | `VICTORY_UNDER_FUSED` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_UNIFIED_BACK` | `VICTORY_UNIFIED_BACK` | Compatibility alias |
| `KHYZRO_UNIFORM_JOINS` | `VICTORY_UNIFORM_JOINS` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_UP_QUEUE` | `VICTORY_UP_QUEUE` | [upq.rs](crates/victory-gpu/src/host/upq.rs) |
| `KHYZRO_UP_QUEUE_KEEP_MB` | `VICTORY_UP_QUEUE_KEEP_MB` | [upq.rs](crates/victory-gpu/src/host/upq.rs) |
| `KHYZRO_UPLOAD_FIRST_USE` | `VICTORY_UPLOAD_FIRST_USE` | [upload_use.rs](crates/victory-gpu/src/host/upload_use.rs) |
| `KHYZRO_UPLOAD_SCAN_ONE` | `VICTORY_UPLOAD_SCAN_ONE` | [upload.rs](crates/victory-gpu/src/upload.rs) |
| `KHYZRO_UPSCALE_TRACE` | `VICTORY_UPSCALE_TRACE` | [upscale_census.rs](crates/victory-gpu/src/pipeline/upscale_census.rs) |
| `KHYZRO_UPSCALER` | `VICTORY_UPSCALER` | [resolution.rs](crates/victory-loader/src/resolution.rs) |
| `KHYZRO_VEHICLE_COLOR_SAMPLES` | `VICTORY_VEHICLE_COLOR_SAMPLES` | [facade_lod.rs](crates/victory-shader/src/emit/facade_lod.rs) |
| `KHYZRO_VEHICLE_LOD_BIAS` | `VICTORY_VEHICLE_LOD_BIAS` | [detail.rs](crates/victory-loader/src/detail.rs) |
| `KHYZRO_VERIFY_TEXTURE_FLIPS` | `VICTORY_VERIFY_TEXTURE_FLIPS` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_VIEW_EVICT` | `VICTORY_VIEW_EVICT` | [descriptor.rs](crates/victory-gpu/src/descriptor.rs) |
| `KHYZRO_VIEW_FILLER` | `VICTORY_VIEW_FILLER` | [descriptor.rs](crates/victory-gpu/src/descriptor.rs) |
| `KHYZRO_VIEW_HEAP_BITS` | `VICTORY_VIEW_HEAP_BITS` | Compatibility alias |
| `KHYZRO_VIEW_WAKE_PRIORITY` | `VICTORY_VIEW_WAKE_PRIORITY` | [land.rs](crates/victory-gpu/src/land.rs) |
| `KHYZRO_VIEWED_QUICK` | `VICTORY_VIEWED_QUICK` | [texlate.rs](crates/victory-gpu/src/texlate.rs) |
| `KHYZRO_VIEWS_RESTART` | `VICTORY_VIEWS_RESTART` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_VIGNETTE` | `VICTORY_VIGNETTE` | [live.rs](crates/victory-gpu/src/live.rs) |
| `KHYZRO_VRAM_OTHERS` | `VICTORY_VRAM_OTHERS` | [others.rs](crates/victory-gpu/src/others.rs) |
| `KHYZRO_VRAM_PRIORITY` | `VICTORY_VRAM_PRIORITY` | [resource.rs](crates/victory-gpu/src/resource.rs) |
| `KHYZRO_VRAM_RESERVE` | `VICTORY_VRAM_RESERVE` | [vram.rs](crates/victory-gpu/src/vram.rs) |
| `KHYZRO_VRAM_TARGET_PERCENT` | `VICTORY_VRAM_TARGET_PERCENT` | [vram.rs](crates/victory-gpu/src/vram.rs) |
| `KHYZRO_VRAM_TITLE_CENSUS` | `VICTORY_VRAM_TITLE_CENSUS` | [resource.rs](crates/victory-gpu/src/resource.rs) |
| `KHYZRO_VSYNC` | `VICTORY_VSYNC` | Compatibility alias |
| `KHYZRO_WAIT_MASK` | `VICTORY_WAIT_MASK` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_WAITING_AGAIN_TARGETS` | `VICTORY_WAITING_AGAIN_TARGETS` | [descriptor.rs](crates/victory-gpu/src/descriptor.rs) |
| `KHYZRO_WAITING_AGAIN_WRITES` | `VICTORY_WAITING_AGAIN_WRITES` | [descriptor.rs](crates/victory-gpu/src/descriptor.rs) |
| `KHYZRO_WARM_BAD` | `VICTORY_WARM_BAD` | [known.rs](crates/victory-gpu/src/pipeline/known.rs) |
| `KHYZRO_WARM_FAULTS` | `VICTORY_WARM_FAULTS` | [known.rs](crates/victory-gpu/src/pipeline/known.rs) |
| `KHYZRO_WATCH_DRAW` | `VICTORY_WATCH_DRAW` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_WATCH_FLAP` | `VICTORY_WATCH_FLAP` | [descriptor.rs](crates/victory-gpu/src/descriptor.rs) |
| `KHYZRO_WATCH_MOTION` | `VICTORY_WATCH_MOTION` | [draw.rs](crates/victory-gpu/src/draw.rs) |
| `KHYZRO_WATCH_RESERVATIONS` | `VICTORY_WATCH_RESERVATIONS` | [watch.rs](crates/victory-gpu/src/watch.rs) |
| `KHYZRO_WATCH_RESOURCE_BUFFERS` | `VICTORY_WATCH_RESOURCE_BUFFERS` | Compatibility alias |
| `KHYZRO_WATCH_VIEW_PROTECTION` | `VICTORY_WATCH_VIEW_PROTECTION` | [env.rs](crates/victory-core/src/env.rs) |
| `KHYZRO_WATER_LIGHT` | `VICTORY_WATER_LIGHT` | [make.rs](crates/victory-gpu/src/pipeline/make.rs) |
| `KHYZRO_WAVE_DUMP` | `VICTORY_WAVE_DUMP` | [wave_plan.rs](crates/victory-shader/src/emit/lower/wave_plan.rs) |
| `KHYZRO_WAVE_MATCH` | `VICTORY_WAVE_MATCH` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_WAVE32_RELAX` | `VICTORY_WAVE32_RELAX` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_WC_KEEP_STORES` | `VICTORY_WC_KEEP_STORES` | Compatibility alias |
| `KHYZRO_WC_NO_BACK` | `VICTORY_WC_NO_BACK` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_WC_NO_BACK_MIN_BYTES` | `VICTORY_WC_NO_BACK_MIN_BYTES` | Compatibility alias |
| `KHYZRO_WC_NO_BACK_MIN_KB` | `VICTORY_WC_NO_BACK_MIN_KB` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_WC_NO_BACK_PC` | `VICTORY_WC_NO_BACK_PC` | Compatibility alias |
| `KHYZRO_WC_PIECES` | `VICTORY_WC_PIECES` | Compatibility alias |
| `KHYZRO_WHOLE_LEVELS_MS` | `VICTORY_WHOLE_LEVELS_MS` | [host.rs](crates/victory-gpu/src/descriptor/host.rs) |
| `KHYZRO_WIDE_EXEC` | `VICTORY_WIDE_EXEC` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_WIDE_EXEC_ALL` | `VICTORY_WIDE_EXEC_ALL` | [mod.rs](crates/victory-shader/src/emit/mod.rs) |
| `KHYZRO_WIDE_EXEC_CHUNK` | `VICTORY_WIDE_EXEC_CHUNK` | [mod.rs](crates/victory-shader/src/emit/mod.rs) |
| `KHYZRO_WIDE_SPINNERS` | `VICTORY_WIDE_SPINNERS` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_WIDE_THREADS` | `VICTORY_WIDE_THREADS` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_WINDOW_BUDGET_MB` | `VICTORY_WINDOW_BUDGET_MB` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_WINDOW_IDLE_MS` | `VICTORY_WINDOW_IDLE_MS` | Compatibility alias |
| `KHYZRO_WINDOW_IDLE_S` | `VICTORY_WINDOW_IDLE_S` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_WINDOW_MODE` | `VICTORY_WINDOW_MODE` | Compatibility alias |
| `KHYZRO_WINDOWS_BAR_16GB_MB` | `VICTORY_WINDOWS_BAR_16GB_MB` | [shadow.rs](crates/victory-gpu/src/shadow.rs) |
| `KHYZRO_WORKER_FOOTPRINT` | `VICTORY_WORKER_FOOTPRINT` | [refresh_tail.rs](crates/victory-gpu/src/host/refresh_tail.rs) |
| `KHYZRO_WORKER_GPU` | `VICTORY_WORKER_GPU` | [worker_gpu.rs](crates/victory-gpu/src/host/worker_gpu.rs) |
| `KHYZRO_WRITE_PATTERNS` | `VICTORY_WRITE_PATTERNS` | [generate.rs](crates/victory-formats/src/texture/generate.rs) |
| `KHYZRO_WRITE32_TIMESTAMPS` | `VICTORY_WRITE32_TIMESTAMPS` | [list.rs](crates/victory-gpu/src/list.rs) |
| `KHYZRO_ZERO_MIP_LOADS` | `VICTORY_ZERO_MIP_LOADS` | [shader_cache.rs](crates/victory-gpu/src/shader_cache.rs) |
| `KHYZRO_ZLIB_SAMPLES` | `VICTORY_ZLIB_SAMPLES` | [dstorage_tests.rs](crates/victory-hle/src/modules/dstorage_tests.rs) |
