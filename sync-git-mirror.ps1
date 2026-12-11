[CmdletBinding()]
param(
    [string]$SourceRoot = $PSScriptRoot,
    [string]$Destination,
    [switch]$Audit
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Full-Path([string]$Path) {
    return [IO.Path]::GetFullPath($Path).TrimEnd([char[]]@('\', '/'))
}

function Test-Within([string]$Path, [string]$Parent) {
    return $Path.Equals($Parent, [StringComparison]::OrdinalIgnoreCase) -or
        $Path.StartsWith("$Parent\", [StringComparison]::OrdinalIgnoreCase)
}

function Assert-NoReparsePoint([string]$Path) {
    for ($itemPath = $Path; $itemPath; $itemPath = Split-Path -Parent $itemPath) {
        if (Test-Path -LiteralPath $itemPath) {
            $item = Get-Item -LiteralPath $itemPath -Force
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Refusing to follow a reparse point: $itemPath"
            }
        }
    }
}

function Safe-Path([string]$Root, [string]$Relative) {
    if ($Relative -notmatch '^[A-Za-z0-9_./-]+$' -or $Relative -match '(^|/)\.\.?(/|$)' -or
        $Relative.StartsWith('/') -or $Relative -match '(^|/)\.git(/|$)') {
        throw "Unsafe relative path: $Relative"
    }
    $path = Full-Path (Join-Path $Root $Relative)
    if (!$path.StartsWith("$Root\", [StringComparison]::OrdinalIgnoreCase)) {
        throw "Path escapes its root: $Relative"
    }
    return $path
}

function Invoke-Git([string]$Root, [string[]]$Arguments) {
    $result = & git -C $Root @Arguments
    if ($LASTEXITCODE -ne 0) { throw "git failed in $Root ($($Arguments -join ' '))" }
    return $result
}

function Source-Name([string]$Name) {
    return $Name -match '\.(rs|toml|lock|hlsl|hlsli)$' -or
        $Name -eq 'crates/victory-core/src/khyzro_env.tsv'
}

$source = Full-Path (Resolve-Path -LiteralPath $SourceRoot).Path
$workspace = Safe-Path $source 'preparation/cool-fox-reference'
if (!$Destination) { $Destination = Join-Path (Split-Path -Parent $source) 'khyzro-victory-mirror' }
$mirror = Full-Path $Destination
if (!(Split-Path -Parent $mirror) -or (Test-Within $mirror $source) -or (Test-Within $source $mirror)) {
    throw 'The mirror must be a separate directory outside the source workspace.'
}
Assert-NoReparsePoint $source
Assert-NoReparsePoint $mirror
Assert-NoReparsePoint $workspace

$files = @{}
$table = 'crates/victory-formats/src/bcpack-tables.bin'
$utf8 = [Text.UTF8Encoding]::new($false, $true)
$credential = '(?i)(gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}|-----BEGIN (RSA |OPENSSH |EC )?PRIVATE KEY-----)'

function Add-Source([string]$Root, [string]$From, [string]$To = $From) {
    $path = Safe-Path $Root $From
    Assert-NoReparsePoint $path
    if (!(Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing required source: $path" }
    if ($files.ContainsKey($To)) { throw "Multiple sources map to $To" }
    $bytes = [IO.File]::ReadAllBytes($path)
    if ($bytes.Length -gt 640KB) { throw "Source exceeds the mirror size limit: $path" }
    if ($To -eq $table) {
        $base = Invoke-Git $workspace @('rev-parse', "HEAD:${table}")
        $hash = Invoke-Git $workspace @('hash-object', '--', $table)
        if ($base -ne $hash) { throw 'The checked-in BCPack format tables have changed.' }
    } else {
        try { $content = $utf8.GetString($bytes) } catch { throw "Source is not UTF-8 text: $path" }
        if ($content.IndexOf([char]0) -ge 0 -or $content -cmatch '^(MZ|DXBC|DDS |RIFF)' -or $content -match $credential) {
            throw "Binary content or possible credentials in source: $path"
        }
    }
    $files[$To] = $bytes
}

# Read only tracked and new non-ignored paths in the selected workspace trees.
$rustPaths = @(Invoke-Git $workspace @('-c', 'core.quotePath=false', 'ls-files',
        '--cached', '--others', '--exclude-standard', '--', 'crates', 'apps', 'xtask', 'tests/fixtures'))
foreach ($path in ($rustPaths | Sort-Object -Unique)) {
    if ((Source-Name $path) -or $path -eq $table) {
        if (Test-Path -LiteralPath (Safe-Path $workspace $path) -PathType Leaf) { Add-Source $workspace $path }
    }
}
foreach ($path in @('Cargo.toml','Cargo.lock','rust-toolchain.toml','rustfmt.toml',
        '.cargo/config.toml','.gitattributes','.victory-root','LICENSE',
        'victory.example.toml','docs/asset-policy.md','scripts/play.ps1','scripts/khyzro-env.ps1')) {
    Add-Source $workspace $path
}
if (!$files.ContainsKey('crates/victory-core/src/khyzro_env.tsv')) {
    throw 'The KHYZRO environment registry is missing from the source inventory.'
}

$launcherSource = Safe-Path $source 'baslatici/src'
Assert-NoReparsePoint $launcherSource
foreach ($file in Get-ChildItem -LiteralPath $launcherSource -File -Recurse -Filter '*.rs') {
    $relative = $file.FullName.Substring($source.Length + 1).Replace('\','/')
    Add-Source $source $relative
}
foreach ($path in @('baslatici/Cargo.toml','baslatici/Cargo.lock','baslatici/build.rs',
        'Americas-Runtime.ps1','Americas-SeriesX.cmd','sync-git-mirror.ps1')) {
    Add-Source $source $path
}
Add-Source $source 'preparation/khyzro-migration/mirror-README.md' 'README.md'
$registry = $utf8.GetString($files['crates/victory-core/src/khyzro_env.tsv'])
$settings = @{}
$publicNames = @{}
foreach ($line in ($registry -split '\r?\n')) {
    if (!$line) { continue }
    if ($line -cnotmatch '^((?:VICTORY|AMERICAS)_[A-Z0-9_]+)\t(KHYZRO_[A-Z0-9_]+)$') {
        throw 'The KHYZRO registry must contain two tab-separated environment names per row.'
    }
    $oldName = $Matches[1]
    $newName = $Matches[2]
    if ($settings.ContainsKey($oldName) -or $publicNames.ContainsKey($newName)) {
        throw "Duplicate environment name in the KHYZRO registry: $line"
    }
    $settings[$oldName] = $newName
    $publicNames[$newName] = $oldName
}

$references = @{}
$settingPattern = '\b(?:VICTORY|AMERICAS|KHYZRO)_[A-Z0-9_]+\b'
$linkPaths = @($files.Keys | Where-Object { $_ -like 'crates/*.rs' } | Sort-Object) +
    @('Americas-Runtime.ps1', 'Americas-SeriesX.cmd', 'scripts/play.ps1') +
    @($files.Keys | Where-Object { $_ -like 'baslatici/src/*.rs' } | Sort-Object)
foreach ($path in $linkPaths) {
    $content = $utf8.GetString($files[$path])
    foreach ($match in [regex]::Matches($content, $settingPattern)) {
        $name = $match.Value
        if ($publicNames.ContainsKey($name)) { $name = $publicNames[$name] }
        if ($settings.ContainsKey($name) -and !$references.ContainsKey($name)) {
            $references[$name] = '[' + (Split-Path -Leaf $path) + '](' + $path + ')'
        }
    }
}
$rows = foreach ($name in ($publicNames.Keys | Sort-Object)) {
    $oldName = $publicNames[$name]
    $link = if ($references.ContainsKey($oldName)) { $references[$oldName] } else { 'Compatibility alias' }
    '| `' + $name + '` | `' + $oldName + '` | ' + $link + ' |'
}
$reference = @(
    '',
    '## Complete compatibility map',
    '',
    'Names below are accepted by the runtime or launchers. Test and diagnostic keys stay opt-in unless the O49 profile explicitly supplies a default.',
    '',
    '| KHYZRO name | Legacy fallback | Source |',
    '|---|---|---|'
) + @($rows) + ''
$readme = $utf8.GetString($files['README.md']).TrimEnd()
$files['README.md'] = $utf8.GetBytes($readme + "`n" + ($reference -join "`n"))

$gitignore = @'
# Runtime, game data and generated or local-only material
target/
target-*/
benchmarks/
backups/
preparation/
game/
games/
logs/
cache/
data/
captures/
assets/
fidelityfx/
node_modules/
.env
.env.*
victory.toml
ayarlar.json
tuslar.txt
known-shaders.bin
*.bin
!crates/victory-formats/src/bcpack-tables.bin
*.exe
*.dll
*.pdb
*.lib
*.obj
*.rpf
*.xex
*.xvd
*.dxil
*.dxbc
*.etl
*.jsonl
*.csv
*.out
*.log
*.png
*.jpg
*.jpeg
*.ico
*.bmp
*.tga
*.dds
*.zip
*.7z
*.rar
*.trace
*.pem
*.key
'@
$files['.gitignore'] = $utf8.GetBytes($gitignore + [Environment]::NewLine)

if (!(Test-Path -LiteralPath $mirror -PathType Container)) {
    if ($Audit) { throw "No mirror at $mirror" }
    New-Item -ItemType Directory -Path $mirror | Out-Null
}
$gitDir = Join-Path $mirror '.git'
Assert-NoReparsePoint $gitDir
if (!(Test-Path -LiteralPath $gitDir -PathType Container)) {
    if ($Audit -or @(Get-ChildItem -LiteralPath $mirror -Force).Count) {
        throw 'Initialize the mirror in an empty directory.'
    }
    Invoke-Git $mirror @('init', '--initial-branch=main') | Out-Null
}
$repoRoot = Full-Path (Invoke-Git $mirror @('rev-parse','--show-toplevel'))
if ($repoRoot -ne $mirror) { throw "Unexpected Git root: $repoRoot" }
$tracked = @(Invoke-Git $mirror @('-c','core.quotePath=false','ls-files','--cached'))
$tracked = @($tracked | Where-Object { $_ } | Sort-Object -Unique)

function Hash-Bytes([byte[]]$Bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return [Convert]::ToBase64String($sha.ComputeHash($Bytes)) } finally { $sha.Dispose() }
}

# Verify the complete write set before modifying anything.
$writes = foreach ($path in ($files.Keys | Sort-Object)) {
    $dest = Safe-Path $mirror $path
    Assert-NoReparsePoint $dest
    if (Test-Path -LiteralPath $dest) {
        if (!(Test-Path -LiteralPath $dest -PathType Leaf)) { throw "A directory blocks $dest" }
        $old = [IO.File]::ReadAllBytes($dest)
        if ((Hash-Bytes $old) -eq (Hash-Bytes $files[$path])) { continue }
        if ($Audit -and $path -ne $table) {
            # Git may check shell files out with CRLF and other files with LF.
            if ($utf8.GetString($old).Replace("`r`n","`n") -ceq $utf8.GetString($files[$path]).Replace("`r`n","`n")) {
                continue
            }
        }
        if ($path -notin $tracked) { throw "Refusing to overwrite an untracked file in the mirror: $dest" }
    }
    if ($Audit) { throw "Missing or changed mirror source: $path" }
    [pscustomobject]@{ Relative = $path; Path = $dest }
}

$obsolete = foreach ($path in $tracked) {
    if ($files.ContainsKey($path)) { continue }
    # Prune stale source paths only. Other tracked files need explicit review,
    # since their contents may already be part of the mirror's history.
    if ($Audit -or $path -notmatch '^(crates|apps|xtask|tests/fixtures|baslatici/src)/' -or !(Source-Name $path)) {
        throw "Tracked file is outside the source inventory: $path"
    }
    $dest = Safe-Path $mirror $path
    Assert-NoReparsePoint $dest
    if (Test-Path -LiteralPath $dest -PathType Leaf) { $dest }
}

if (!$Audit) {
    $dirty = @(Invoke-Git $mirror @('status','--porcelain=v1','--untracked-files=no'))
    if ($dirty.Count -gt 0) { throw 'Commit or set aside the mirror''s tracked edits before synchronizing.' }
    foreach ($write in $writes) {
        New-Item -ItemType Directory -Path (Split-Path -Parent $write.Path) -Force | Out-Null
        Assert-NoReparsePoint $write.Path
        $stage = "$($write.Path).sync-$([Guid]::NewGuid().ToString('N')).tmp"
        try {
            [IO.File]::WriteAllBytes($stage, $files[$write.Relative])
            if (Test-Path -LiteralPath $write.Path -PathType Leaf) {
                [IO.File]::Replace($stage, $write.Path, [NullString]::Value)
            } else {
                [IO.File]::Move($stage, $write.Path)
            }
        } finally {
            if (Test-Path -LiteralPath $stage -PathType Leaf) { Remove-Item -LiteralPath $stage }
        }
    }
    foreach ($path in $obsolete) {
        Assert-NoReparsePoint $path
        Remove-Item -LiteralPath $path
    }
}

$unignored = @(Invoke-Git $mirror @('-c','core.quotePath=false','ls-files','--others','--exclude-standard'))
foreach ($path in $unignored) {
    if (!$files.ContainsKey($path)) { throw "Untracked file is outside the source inventory: $path" }
}
$total = [long]($files.Values | ForEach-Object Length | Measure-Object -Sum).Sum
[pscustomobject]@{ Mirror = $mirror; Files = $files.Count; Bytes = $total; BcPackFormatTables = $table }
