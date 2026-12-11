# Starts the title with the settings this fork is played with (README.md, "How to run it").
#   scripts\play.ps1 -Exe <path of your own copy's executable>
# -Safe         without the newer, faster ways (the first thing to try when something is wrong)
# -RayTracing   the title's own ray-traced indirect light: lit interiors, about a third slower
# -Build        target\diag (the default, the build all measurements are of) or target\release
# -More         other settings: -More @{VICTORY_PANEL='1'}
# Run it from a normal window, not as administrator: the driver then keeps its shader cache elsewhere.
param(
    [Parameter(Mandatory)][string]$Exe,
    [switch]$Safe,
    [switch]$RayTracing,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [ValidateSet('series-x', 'series-s')][string]$Console = 'series-x',
    [string]$Victory,
    [switch]$KhyzroOnly,
    [hashtable]$More = @{}
)
. (Join-Path $PSScriptRoot 'khyzro-env.ps1')
$settings = @{
    VICTORY_TEXTURE_NO_WAIT = '1'
    VICTORY_RELAY_COPY = '1'
    VICTORY_AMBIENT = '0.8'
    VICTORY_FRAME_INTERVAL_MS = '0'
}
if ($Build -eq 'diag') { $settings.VICTORY_D3D12_DRED = 'light' }
if ($Safe) {
    $settings.VICTORY_UNDER_WIDE = '0'; $settings.VICTORY_LAND_ECHO = '0'
} else {
    # Keep the joined submissions, write-watch coverage, descriptor journal
    # and shader compiler on the same runtime path.
    $graphics = @{
        VICTORY_THIN = '1'; VICTORY_THIN_THREADS = '12'; VICTORY_SUBMIT_PREP = 'full'
        VICTORY_JOIN_PARTS = '8'; VICTORY_JOIN_SEND = '1'; VICTORY_UPLOAD_AHEAD = '1'
        VICTORY_SEND_STAGE = '1'; VICTORY_TITLE_SUBMIT_MERGE = '1'
        VICTORY_PORT_GUARD = '1'; VICTORY_PORT_JOURNAL = '1'; VICTORY_PORT_DESCRIPTORS = '1'
        VICTORY_PORT_CONSTANTS = '1'; VICTORY_PORT_CBV = '1'; VICTORY_RECOMP = '2'
        VICTORY_UP_QUEUE = '1'; VICTORY_PICKED_WRITES = '2'; VICTORY_GPU_ONLY = '1'
        VICTORY_JOIN_BARRIERS = '1'; VICTORY_JOIN_BARRIERS_MORE = '1'
        VICTORY_JOIN_CLAMP_BARRIERS = '1'; VICTORY_TARGET_BARRIERS = '1'; VICTORY_PRECISE_BARRIERS = '1'
        VICTORY_ASYNC_ALIAS = '1'; VICTORY_PLACED_ORDER = '1'; VICTORY_JOIN_BORROW = '1'
        VICTORY_CARD_BUFFERS_MIN_KB = '256'; VICTORY_WINDOWS_BAR_MB = '1024'
        VICTORY_POOL_BLOCK_MB = '16'; VICTORY_RIPE_BLOCKS = '4'; VICTORY_WIDE_SPIN = '200'
        VICTORY_SOFT_PAGES = '1'; VICTORY_SOFT_TITLE_MAPS = '2'; VICTORY_SOFT_WRITE_PAGES = '1'
        VICTORY_DSTORAGE_PRIORITY = 'below'; VICTORY_INDIRECT_BATCH_WIDE = '1'; VICTORY_CLAMP_SCAN = '1'
        VICTORY_TITLE_CBV_ALIGN = '256'; VICTORY_TITLE_RING_PAGES = '64'
        VICTORY_TITLE_STREAM_RING = '32'; VICTORY_TITLE_TEX_JOB_CAPS = '2'
        VICTORY_TITLE_PUMP_RETIRE = '1'; VICTORY_TITLE_PUMP_POLL = '1'
        VICTORY_TITLE_PUMP_WAIT_US = '1500'; VICTORY_TITLE_POLL_MID = '1'
        VICTORY_SHADER_OPT = '255'; VICTORY_FAST_MATH = '1'; VICTORY_NATIVE_FP16 = '1'
        VICTORY_LEGACY_MUL = 'data'; VICTORY_MESH_SPLIT = '0'
        VICTORY_PIPELINE_WAIT_MS = '5'; VICTORY_PIPELINE_BOOK = '1'
    }
    foreach ($key in $graphics.Keys) { $settings[$key] = $graphics[$key] }
    if (-not $RayTracing) { $settings.VICTORY_RT_PRESET = 'nort' }
}
if ($RayTracing) { $settings.VICTORY_BVH_BUILDER = '1' }
foreach ($k in $More.Keys) {
    if (!$khyzroLegacy.ContainsKey($k)) { $settings[$k] = $More[$k] }
}
foreach ($k in $More.Keys) {
    if ($khyzroLegacy.ContainsKey($k)) { $settings[$khyzroLegacy[$k]] = $More[$k] }
}

if (-not $Victory) { $Victory = Join-Path $PSScriptRoot "..\target\$Build\victory.exe" }
if (-not (Test-Path -LiteralPath $Victory -PathType Leaf)) { Write-Host "No $Victory. Build it first (README.md)."; exit 1 }
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { Write-Host "No $Exe."; exit 1 }
# (Other settings left over in this window go; where your files are stays.)
$paths = 'VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR',
    'VICTORY_D3D12_ADAPTER', 'VICTORY_FIDELITYFX_DIR', 'VICTORY_STREAMLINE_DIR'
Get-ChildItem Env: | Where-Object {
    ($_.Name -like 'VICTORY_*' -and $_.Name -notin $paths) -or
    ($khyzroLegacy.ContainsKey($_.Name) -and $khyzroLegacy[$_.Name] -notin $paths)
} | ForEach-Object { Remove-Item -LiteralPath "Env:$($_.Name)" }
foreach ($k in $settings.Keys) {
    if ($khyzroCanonical.ContainsKey($k)) {
        Set-Item -LiteralPath "Env:$($khyzroCanonical[$k])" $settings[$k]
        # Archived runners and existing scripts can still consume legacy values.
        if ($KhyzroOnly) { continue }
    }
    Set-Item -LiteralPath "Env:$k" $settings[$k]
}
$Exe = (Resolve-Path -LiteralPath $Exe).Path
Push-Location (Join-Path $PSScriptRoot '..')   # victory.toml is looked for here
try { & $Victory run $Exe --execute --console $Console } finally { Pop-Location }
