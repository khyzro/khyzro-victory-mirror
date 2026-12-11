# Khyzro names for the same settings the Rust runtime accepts.
$khyzroCanonical = @{}
$khyzroLegacy = @{}
foreach ($line in Get-Content -LiteralPath (Join-Path $PSScriptRoot '..\crates\victory-core\src\khyzro_env.tsv')) {
    $legacy, $canonical = $line -split [char]9, 2
    $khyzroCanonical[$legacy] = $canonical
    $khyzroLegacy[$canonical] = $legacy
}

function Get-KhyzroEnvironment([string]$Name) {
    if ($khyzroCanonical.ContainsKey($Name)) {
        $value = [Environment]::GetEnvironmentVariable($khyzroCanonical[$Name])
        if ($null -ne $value) { return $value }
    }
    return [Environment]::GetEnvironmentVariable($Name)
}
