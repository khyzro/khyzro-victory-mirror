param(
    [Parameter(Mandatory)][string]$Victory,
    [ValidateSet('Default', 'PerformanceTest', 'Performance67Test', 'Performance62Test', 'Native1440pPerf', 'Native1440p60')][string]$GpuProfile = 'Default',
    [switch]$ReuseMappedProtection
)

$ErrorActionPreference = 'Stop'
$flat = Test-Path -LiteralPath (Join-Path $PSScriptRoot 'scripts\play.ps1') -PathType Leaf
$workspace = if ($flat) { $PSScriptRoot } else { Join-Path $PSScriptRoot 'preparation\cool-fox-reference' }
. (Join-Path $workspace 'scripts\khyzro-env.ps1')
$selectedRunner = Get-KhyzroEnvironment 'AMERICAS_LAUNCH_RUNNER'
if ($selectedRunner -and $selectedRunner -notin @('player', 'water-candidate')) {
    throw "Unknown Americas launcher runtime: $selectedRunner"
}
$waterCandidate = $selectedRunner -eq 'water-candidate'
$selectedProfile = Get-KhyzroEnvironment 'AMERICAS_LAUNCH_GPU_PROFILE'
if (-not $PSBoundParameters.ContainsKey('GpuProfile') -and $selectedProfile) {
    $GpuProfile = $selectedProfile
    if (-not $waterCandidate -and $GpuProfile -eq 'Native1440pPerf') {
        throw "$GpuProfile requires the water candidate runtime."
    }
}
$plainNativePlayer = $selectedRunner -eq 'player' -and $GpuProfile -eq 'Native1440p60' -and
    -not $PSBoundParameters.ContainsKey('GpuProfile')
if ($waterCandidate) {
    $Victory = Join-Path $PSScriptRoot 'preparation\backups\20261210-barrier-dependencies\o37-clamp-ambient-bvh\release-water-resolve\victory.exe'
    if (-not (Test-Path -LiteralPath $Victory -PathType Leaf)) {
        throw "Water candidate runtime is missing: $Victory"
    }
}
if (-not $env:VICTORY_GAME_DIR) {
    if ($selectedRunner -or $flat) { throw 'Select the game folder in Khyzro Launcher or set VICTORY_GAME_DIR.' }
    $env:VICTORY_GAME_DIR = 'C:\Games\GTA6PC'
}
if (-not $env:VICTORY_DATA_DIR) {
    $env:VICTORY_DATA_DIR = if ($flat) { Join-Path $env:LOCALAPPDATA 'Khyzro\Victory\data' } else { Join-Path $env:LOCALAPPDATA 'victory\comparison-cool-fox\data' }
}
if (-not $env:VICTORY_CACHE_DIR) {
    $env:VICTORY_CACHE_DIR = if ($flat) { Join-Path $env:LOCALAPPDATA 'Khyzro\Victory\cache' } else { Join-Path $PSScriptRoot 'preparation\revictory-bedroom\cache' }
}
if (-not $flat -and -not $selectedRunner -and -not $env:VICTORY_D3D12_ADAPTER) { $env:VICTORY_D3D12_ADAPTER = '6900 XT' }

$settings = @{
    VICTORY_BVH_BUILDER = '0'
    # 6.12: the GI table for no BVH (fewer screen-probe rays, no RT shadow
    # subpasses). Moving street 3+3: 26.45 -> 27.35 FPS, p95 54.8 -> 52.9 ms;
    # same stills. 'off': the title's stock table.
    VICTORY_RT_PRESET = 'nort'
    VICTORY_AMBIENT_AIR = '1.5'
    VICTORY_FSR_4K = '0'
    VICTORY_FSR_FRAMEGEN = '0'
    VICTORY_DLSS = '0'
    VICTORY_DLSS_FRAMEGEN = '0'
    VICTORY_NVIDIA = '0'
    VICTORY_OVERLAY = '0'
    VICTORY_PIPELINE_BOOK = '0'
    VICTORY_SKIP_BINK = 'intro'
    VICTORY_WINDOW_MAX = '2400x1350'
    VICTORY_THIN_SPLIT = '1'
    VICTORY_THIN_ORDER = '1'
    VICTORY_THIN_ORDER_MESHLETS = '1'
    VICTORY_COPY_FILTER = '1'
    # 6.12: small title buffers' copies in the card's memory too (64 KB and
    # up; 4 MiB before). Moving street 27.17 -> 28.20 FPS, heavy frames
    # 46.2 -> 42.0 ms; bedroom window 25.83 -> 26.39 FPS.
    VICTORY_CARD_BUFFERS_MIN_KB = '64'
    # 6.12: output 2560x1440 instead of the title's 3840x2160, the scene still
    # drawn at 2560x1440 (render scale 1.0 of the output). Moving street 3+3:
    # 27.47 -> 28.13 FPS, same stills. Back: remove both lines.
    VICTORY_OUTPUT = '2560x1440'
    VICTORY_RENDER_SCALE = '1.0'
    # 6.12: a block the title writes again soon rests unguarded up to 1 s
    # (500 ms before; fewer protection changes and faults on the submitting
    # thread). CPU ceiling (render scale 0.5) 3+3: 30.60 -> 31.53 FPS.
    VICTORY_GUARD_HOT = '1000'
    # 6.12 (SMT acik): ceviri is parcaciklari 12 -> 16, CPU tavani 3+3: 37.05 -> 38.14 FPS, kuyruk beklemesi ~113 -> ~70 ms.
    VICTORY_THIN_THREADS = '16'
    # 7.12: liste gecici bellegi VRAM'de (ReBAR); indirect clamp 1,2 -> 0,9 ms, GPU ~1 ms az; 3+3 30,34 -> 30,85 FPS.
    VICTORY_SCRATCH_CARD = '1'
    # 7.12: dongu sayaci sinirda programdan donmuyor (RDNA3 ca64b8f) + bos kenar bloklari atlaniyor;
    # GPU gecisleri ~2 ms/kare az (ActivateRays 955 -> 260 us), goruntu ayni, 40 shader dogrulandi.
    VICTORY_LOOP_EXIT = '1'
    VICTORY_SKIP_FORWARD = '1'
    # 7.12: THIN_ORDER culling ureticilerini birbirinin arkasinda bekletmiyor (tuketiciler yine bekliyor);
    # sokak kamera donuslu release 3+3: 29,25 -> 30,00 FPS, yaprak kaybi yok.
    VICTORY_THIN_PRODUCERS_FREE = '1'
    # 8.12 TEST: legacy multiply as a plain product (0 x inf = NaN instead of 0); +0.7 FPS
    # on the street, image clean there. Back to the default: delete this line (play.ps1 sets 'data').
    VICTORY_LEGACY_MUL = 'plain'
    # 8.12: exact leaner forms of v_cvt_u32_f32 (no own NaN test) and v_cube*_f32 (major axis once);
    # street 3+3 32.06 -> 32.45 FPS, image same. isa_tests pass.
    VICTORY_CVT_LEAN = '1'
    VICTORY_CUBE_LEAN = '1'
    # 8.12: cube sample takes the console's direction (v_cube* inputs) instead of rebuilding it from face s/t;
    # street 3+3 31.11 -> 31.99 FPS, image same.
    VICTORY_CUBE_DIRECT = '1'
    # 8.12: cube direction also when the v_cube* sources are negated (19.173 of 19.539 samples direct); FPS within noise, image same; user chose on.
    VICTORY_CUBE_NEG = '1'
    # 8.12: ReVIctory's 5 hand-written compute shaders (preparation\shader-replace); street 3+3 +0.17, static 3+3 33.24 -> 33.98 FPS, image same.
    # Relative to the workspace for both play.ps1 and warm.
    VICTORY_SHADER_REPLACE = '..\shader-replace'
    # 8.12: VICTORY_FRONT_FAST_WIDE (fast filter beside) left off: release 6+6 31.75 vs 31.66, but player path 3+3 31.71 -> 31.16 FPS.
    VICTORY_LOG = 'warn,victory_gpu::host=info,victory_loader=info,victory_recomp=info'
}
if ($flat) {
    $settings.Remove('VICTORY_SHADER_REPLACE')
    $settings.Remove('VICTORY_F9_VEHICLE_SHADERS')
} else {
    $settings.VICTORY_SHADER_REPLACE = [IO.Path]::GetFullPath((Join-Path $workspace $settings.VICTORY_SHADER_REPLACE))
}
foreach ($key in @('VICTORY_SAVE_PROFILE','VICTORY_BORDERLESS','VICTORY_WINDOW_MAX',
        'VICTORY_KEYMAP','VICTORY_MOUSE_SENS','VICTORY_MOUSE_DEADZONE','VICTORY_MOUSE_CURVE',
        'VICTORY_BVH_BUILDER','VICTORY_RT_PRESET','VICTORY_FRAME_INTERVAL_MS',
        'VICTORY_TITLE_QUALITY','VICTORY_SMALL_CULL','VICTORY_LOD_SCALE',
        'VICTORY_GLASS_SSR','VICTORY_FSR_4K','VICTORY_FSR_VERSION','VICTORY_FSR_FRAMEGEN',
        'VICTORY_OUTPUT','VICTORY_RENDER_SCALE','VICTORY_FFX_SCALE','VICTORY_UPSCALER',
        'VICTORY_DLSS','VICTORY_DLSS_FRAMEGEN','VICTORY_DLSS_FG_MULT',
        'VICTORY_AMBIENT','VICTORY_AMBIENT_AIR','VICTORY_AMBIENT_WINDOW_AIR','VICTORY_PLAYER_SCREENSHOT_DIR',
        'VICTORY_ROOT_REACH_KB','VICTORY_PARTLY_CLAMP','VICTORY_TITLE_TEX_POOL_MB','VICTORY_TEXTURE_SWEEP',
        'VICTORY_MAPPING_RANGES','VICTORY_UPLOAD_SCAN_ONE','VICTORY_WATCH_RESERVATIONS','VICTORY_SOFT_STAMP_PARTS',
        'VICTORY_SEND_BEFORE_LARGE_REFRESH',
        'VICTORY_THIN','VICTORY_THIN_ORDER','VICTORY_THIN_SPLIT','VICTORY_THIN_SPLIT_CHECK',
        'VICTORY_THIN_ORDER_MESHLETS','VICTORY_THIN_CULL_URGENT_FRONT','VICTORY_COPY_FILTER','VICTORY_TEX_PARK','VICTORY_TEXTURE_BUDGET_MB',
        'VICTORY_SHADER_OPT',
        'VICTORY_THIN_SPLIT_PARTS','VICTORY_THIN_SPLIT_MIN','VICTORY_SCRATCH_CARD','VICTORY_LIST_PRIORITY','VICTORY_TITLE_FREE','VICTORY_LIST_OTHER','VICTORY_LANE_PRIORITY','VICTORY_FAST_CORES','VICTORY_CACHE_CORES','VICTORY_WAVE_MATCH','VICTORY_LOOP_EXITS','VICTORY_SCALAR_PIN','VICTORY_CLAMP_SCAN','VICTORY_INDIRECT_BATCH_WIDE','VICTORY_JOIN_SEND','VICTORY_SEND_STAGE','VICTORY_TITLE_SUBMIT_MERGE','VICTORY_LOOP_EXIT','VICTORY_SKIP_FORWARD','VICTORY_SPAN_CSV','VICTORY_PREP_CSV','VICTORY_WIDE_THREADS','VICTORY_INPLACE','VICTORY_THIN_CSV','VICTORY_THIN_PRODUCER_FIRST','VICTORY_THIN_PRODUCERS_FREE','VICTORY_SUBMIT_PREP','VICTORY_SUBMIT_PREP_THREADS','VICTORY_PREP_LIGHT_HOLDS','VICTORY_REFRESH_CHECK','VICTORY_SKIP_EMPTY_LISTS','VICTORY_LEGACY_MUL','VICTORY_LEGACY_FINITE','VICTORY_RDNA_FLOAT','VICTORY_CVT_LEAN','VICTORY_CUBE_LEAN','VICTORY_CUBE_DIRECT','VICTORY_FRONT_FAST_WIDE','VICTORY_DYN_SLAB','VICTORY_LANE_CORE','VICTORY_CUBE_NEG','VICTORY_SHADER_REPLACE','VICTORY_SKIP_BINK','VICTORY_INDIRECT_CLAMP','VICTORY_THIN_FOLLOW_THREADS',
        'VICTORY_PIPELINE_BOOK','VICTORY_LIBRARY_MAP','VICTORY_OVERLAY','VICTORY_PANEL',
        'VICTORY_HUD_CPU_RAM','VICTORY_HUD_DEV','VICTORY_DEV_MODE',
        'VICTORY_SAMPLE_MASK','VICTORY_OFF16_COPIES','VICTORY_FLASH_WATCH','VICTORY_GPU_PASS_TRACE','VICTORY_SCOPED_SHADOW_RANGES',
        'VICTORY_LOG','VICTORY_PRESENT_TIMES','VICTORY_SHADER_SAVE','VICTORY_SHADER_FRESH','VICTORY_FILTER_ADAPT','VICTORY_MESH_RUNTIME_COUNTS','VICTORY_CARD_BUFFERS_MIN_KB','VICTORY_CARD_BUFFERS_MB','VICTORY_REGION_QUERY','VICTORY_CARD_SPANS','VICTORY_GPU_TIMING','VICTORY_PRELUDE_STAMPS','VICTORY_JOIN_LISTS','VICTORY_THIN_THREADS','VICTORY_RECORD','VICTORY_RECORD_AT','VICTORY_RECORD_FRAMES','VICTORY_APU_ASYNC','VICTORY_GUARD_HOT','VICTORY_WIDE_SPIN','VICTORY_WIDE_SPINNERS','VICTORY_TABLES_TIMING','VICTORY_JOIN_PARTS',
        'VICTORY_COALESCE_UAV','VICTORY_FAULT_SOFT_BATCH','VICTORY_TIMELINE','VICTORY_HOT_PIXEL_REMAT')) {
    $value = Get-KhyzroEnvironment $key
    if ($value) { $settings[$key] = $value }
}
if ($GpuProfile -eq 'PerformanceTest') {
    # Keep the output size fixed while testing scene resolution and sun cascades.
    $settings.VICTORY_RENDER_SCALE = '0.75'
    $settings.VICTORY_TITLE_QUALITY = @($settings.VICTORY_TITLE_QUALITY, 'directionalShadowQuality=1') -join ','
    Write-Host 'GPU performance test: render scale 0.75, directional shadow quality 1'
} elseif ($GpuProfile -eq 'Performance67Test') {
    $settings.VICTORY_RENDER_SCALE = '0.67'
    $settings.VICTORY_TITLE_QUALITY = @($settings.VICTORY_TITLE_QUALITY, 'directionalShadowQuality=1,localShadowQuality=0,terrainShadowQuality=0,ambientLightingQuality=0') -join ','
    Write-Host 'GPU performance test: render scale 0.67, reduced shadow and ambient quality'
} elseif ($GpuProfile -eq 'Performance62Test') {
    $settings.VICTORY_RENDER_SCALE = '0.62'
    $settings.VICTORY_UPSCALER = '6'
    $settings.VICTORY_FSR_4K = '0'
    $settings.VICTORY_FSR_FRAMEGEN = '0'
    $settings.VICTORY_DLSS = '0'
    $settings.VICTORY_DLSS_FRAMEGEN = '0'
    $settings.VICTORY_LOD_SCALE = '0.67'
    $settings.VICTORY_SMALL_CULL = '2.0'
    $settings.VICTORY_TITLE_QUALITY = @(
        $settings.VICTORY_TITLE_QUALITY
        'directionalShadowQuality=1,localShadowQuality=0,terrainShadowQuality=0,ambientLightingQuality=0'
        'reflectionQuality=0,volumetricsQuality=0,volumetricsLightingQuality=0,volumetricsRaymarchQuality=0'
        'lightingQuality=0,scatteringVolumeQuality=0,particleLightingQuality=0'
    ) -join ','
    Write-Host 'GPU performance test: render scale 0.62, title upscaler, reduced detail, shadows, reflection and volumetrics'
} elseif ($GpuProfile -in @('Native1440pPerf', 'Native1440p60')) {
    $settings.VICTORY_OUTPUT = '2560x1440'
    $settings.VICTORY_RENDER_SCALE = '1.0'
    $settings.VICTORY_UPSCALER = '6'
    $settings.VICTORY_BVH_BUILDER = '0'
    $settings.VICTORY_RT_PRESET = 'nort-performance'
    $settings.VICTORY_FSR_4K = '0'
    $settings.VICTORY_FSR_FRAMEGEN = '0'
    $settings.VICTORY_DLSS = '0'
    $settings.VICTORY_DLSS_FRAMEGEN = '0'
    $settings.VICTORY_TITLE_QUALITY = @(
        $settings.VICTORY_TITLE_QUALITY
        'directionalShadowQuality=1,localShadowQuality=0,terrainShadowQuality=0,ambientLightingQuality=0'
        'globalIlluminationQuality=1,reflectionQuality=0,volumetricsQuality=0'
        'volumetricsLightingQuality=0,volumetricsRaymarchQuality=0'
    ) -join ','
    if ($GpuProfile -eq 'Native1440p60') {
        $settings.VICTORY_RT_PRESET = 'nort-native60'
        # The current runtime owns its profile defaults. The archived water
        # candidate predates those built-in settings.
        if ($waterCandidate) {
            if (-not $settings.ContainsKey('VICTORY_LOD_SCALE')) { $settings.VICTORY_LOD_SCALE = '0.25' }
            if (-not $settings.ContainsKey('VICTORY_SMALL_CULL')) { $settings.VICTORY_SMALL_CULL = '6.0' }
        }
        $taa = Get-KhyzroEnvironment 'VICTORY_NATIVE60_TAA_SINGLE_TAP'
        $settings.VICTORY_NATIVE60_TAA_SINGLE_TAP = if ($taa) { $taa } else { '1' }
        $settings.VICTORY_TITLE_QUALITY = @(
            $settings.VICTORY_TITLE_QUALITY
            'lightingQuality=0,particleLightingQuality=0,scatteringVolumeQuality=0'
        ) -join ','
        if ((Get-KhyzroEnvironment 'VICTORY_NATIVE60_CASCADE_1024') -eq '1') {
            $settings.VICTORY_NATIVE60_CASCADE_1024 = '1'
            Write-Host 'GPU performance test: 1024-pixel directional shadow cascades'
        }
        Write-Host 'GPU performance test: Native1440p60, native 2560x1440 with reduced GI and lighting effects'
    } else {
        $settings.VICTORY_LOD_SCALE = '0.67'
        Write-Host 'GPU performance test: native 2560x1440, reduced shadows, GI, reflection, volumetrics and LOD distance'
    }
}
if ($ReuseMappedProtection) {
    $settings.VICTORY_COPY_BESIDE = '1'
    $settings.VICTORY_STORE_BESIDE = '1'
}
if ($waterCandidate) {
    # Keep the verified indirect route and owned pipeline-library loading together.
    $settings.VICTORY_INDIRECT_CLAMP = 'producer-water'
    $settings.VICTORY_TERRAIN_INDIRECT_PRODUCER = '1'
    $settings.VICTORY_LIBRARY_MAP = '0'
}
$benchKeys = Get-KhyzroEnvironment 'AMERICAS_BENCH_KEYS'
if ($benchKeys) {
    $settings.VICTORY_KEYS = $benchKeys
}
if ($plainNativePlayer) {
    # Keep the player's preset and built-in optimizations authoritative.
    foreach ($key in @(
            'VICTORY_LOD_SCALE','VICTORY_SMALL_CULL','VICTORY_SEND_STAGE',
            'VICTORY_NATIVE60_CASCADE_1024','VICTORY_HUD_DEV','VICTORY_DEV_MODE',
            'VICTORY_SPAN_CSV','VICTORY_PREP_CSV','VICTORY_THIN_CSV',
            'VICTORY_PRESENT_TIMES','VICTORY_TIMELINE','VICTORY_GPU_PASS_TRACE',
            'VICTORY_CARD_SPANS','VICTORY_GPU_TIMING','VICTORY_PRELUDE_STAMPS',
            'VICTORY_REGION_QUERY','VICTORY_TABLES_TIMING','VICTORY_RECORD',
            'VICTORY_RECORD_AT','VICTORY_RECORD_FRAMES','VICTORY_MESH_RUNTIME_COUNTS',
            'VICTORY_FLASH_WATCH','VICTORY_THIN_SPLIT_CHECK','VICTORY_KEYS')) {
        $settings.Remove($key)
    }
    $settings.VICTORY_LOG = 'warn,victory::run=info,victory_loader=info,victory_gpu::host=info,victory_gpu::native60_memory=info,victory_gpu::pool=info,victory::send_snapshot=info,victory::passes=info'
}
$play = @{
    Build = 'release'
    Victory = $Victory
    Exe = Join-Path $env:VICTORY_GAME_DIR 'game_scarlett_master.exe'
    Console = 'series-x'
    More = $settings
    KhyzroOnly = $plainNativePlayer
}
if ($settings.VICTORY_PRESENT_TIMES) {
    $settings.VICTORY_PRESENT_TIMES = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath(
        $settings.VICTORY_PRESENT_TIMES
    )
}
if (-not $plainNativePlayer -and ($settings.VICTORY_PRESENT_TIMES -or (Get-KhyzroEnvironment 'AMERICAS_LIVE_MEASUREMENT') -eq '0')) {
    & (Join-Path $workspace 'scripts\play.ps1') @play
} else {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
    $session = Join-Path $PSScriptRoot "preparation\benchmarks\player-live\sessions\$stamp"
    [void](New-Item -ItemType Directory -Path $session -Force)
    if (-not $plainNativePlayer) { $settings.VICTORY_PRESENT_TIMES = Join-Path $session 'presents.csv' }
    # Preserve native stderr in the session log on Windows PowerShell.
    $ErrorActionPreference = 'Continue'
    & {
        if ($plainNativePlayer) {
            Write-Output "Player launch build=release profile=$GpuProfile runner=$Victory capture=off"
            Write-Output "Graphics output=$($settings.VICTORY_OUTPUT) render_scale=$($settings.VICTORY_RENDER_SCALE) rt_preset=$($settings.VICTORY_RT_PRESET) bvh=$($settings.VICTORY_BVH_BUILDER) fsr=$($settings.VICTORY_FSR_4K) fsr_fg=$($settings.VICTORY_FSR_FRAMEGEN) dlss=$($settings.VICTORY_DLSS) dlss_fg=$($settings.VICTORY_DLSS_FRAMEGEN)"
        }
        & (Join-Path $workspace 'scripts\play.ps1') @play
    } *> (Join-Path $session 'player.log')
}
exit $LASTEXITCODE
