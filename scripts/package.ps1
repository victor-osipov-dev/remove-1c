param(
    [switch]$SkipBuild,
    [string]$OutputDir = "dist"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if (-not $SkipBuild) {
    cargo build --release --bins
    if ($LASTEXITCODE -ne 0) {
        Write-Host "error: cargo build --release --bins failed with exit code $LASTEXITCODE"
        exit $LASTEXITCODE
    }
}

$version = "0.1.0"
$cargoToml = Get-Content "Cargo.toml" -Raw
if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
    $version = $Matches[1]
}

$platform = if ($env:OS -eq "Windows_NT") {
    "windows-x86_64"
} elseif ($IsMacOS) {
    "macos-x86_64"
} else {
    "linux-x86_64"
}
$suffix = if ($env:OS -eq "Windows_NT") { ".exe" } else { "" }
$binaries = @(
    "remove1c-server", "gui", "dt_info", "cd1info", "cd1write", "cd1config",
    "meta_info", "load_demo", "loop_check"
)

$stageName = "remove-1c-$version-$platform"
$stageDir = Join-Path $OutputDir $stageName
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null

$copied = 0
foreach ($name in $binaries) {
    $src = Join-Path "target/release" "$name$suffix"
    if (Test-Path $src) {
        Copy-Item $src (Join-Path $stageDir "$name$suffix") -Force
        $copied++
    } else {
        Write-Host "skip (not built): $name$suffix"
    }
}
if ($copied -eq 0) {
    throw "no release binaries found in target/release; run without -SkipBuild"
}
foreach ($doc in @("README-RUST.md", "ARCHITECTURE-RUST.md", "CHECKLIST.md")) {
    if (Test-Path $doc) {
        Copy-Item $doc (Join-Path $stageDir $doc) -Force
    }
}

$archive = Join-Path $OutputDir "$stageName.tar.gz"
if (Test-Path $archive) { Remove-Item $archive -Force }
tar -czf $archive -C $OutputDir $stageName
Write-Host "packaged $copied binaries -> $archive"
