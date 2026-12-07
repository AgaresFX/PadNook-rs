# Builds PadNook (Rust edition) for Windows.
# Requires: rustup (stable-x86_64-pc-windows-gnullvm) and llvm-mingw in %LOCALAPPDATA%.
# Usage: .\build.ps1            -> release build in dist\
#        .\build.ps1 -Debug     -> debug build in target\debug\ (with WebView2Loader.dll)
#        .\build.ps1 -SyncWeb   -> first copy the webapp from ..\StreamDeck\server\wwwroot
param([switch]$Debug, [switch]$SyncWeb, [string]$CopyTo)

$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
$llvm = Get-ChildItem "$env:LOCALAPPDATA" -Directory -Filter "llvm-mingw-*" | Sort-Object Name -Descending | Select-Object -First 1
if (-not $llvm) { throw "llvm-mingw non trovato in %LOCALAPPDATA%" }
$env:PATH = "$env:USERPROFILE\.cargo\bin;$($llvm.FullName)\bin;$env:PATH"

if ($SyncWeb) {
    $src = Join-Path $root "..\StreamDeck\server\wwwroot"
    if (-not (Test-Path $src)) { throw "wwwroot non trovata: $src" }
    Remove-Item "$root\web" -Recurse -Force -ErrorAction SilentlyContinue
    Copy-Item $src "$root\web" -Recurse
}

Push-Location $root
try {
    if ($Debug) { cargo build } else { cargo build --release }
    if ($LASTEXITCODE -ne 0) { throw "cargo build fallita" }
} finally { Pop-Location }

# The gnullvm build loads WebView2Loader.dll at runtime: it must sit next to the exe.
$loader = Get-ChildItem "$root\target\$(if ($Debug) {'debug'} else {'release'})\build" -Recurse -Filter WebView2Loader.dll -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -match '\\x64\\' } | Select-Object -First 1
if (-not $loader) {
    $loader = Get-ChildItem "$env:USERPROFILE\.cargo\registry\src" -Recurse -Filter WebView2Loader.dll -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match 'webview2-com-sys.*\\x64\\' } | Select-Object -First 1
}
if (-not $loader) { throw "WebView2Loader.dll non trovata" }

if ($Debug) {
    Copy-Item $loader.FullName "$root\target\debug\" -Force
    $out = "$root\target\debug"
} else {
    $out = "$root\dist"
    New-Item -ItemType Directory -Force $out | Out-Null
    Copy-Item "$root\target\release\padnook.exe" "$out\PadNook.exe" -Force
    Copy-Item $loader.FullName "$out\" -Force

    # PadNook-Setup.exe: one file with both of the above, the download for new users.
    Push-Location "$root\setup"
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "compilazione del setup fallita" }
    } finally { Pop-Location }
    Copy-Item "$root\setup\target\release\padnook-setup.exe" "$out\PadNook-Setup.exe" -Force
}

if ($CopyTo) {
    New-Item -ItemType Directory -Force $CopyTo | Out-Null
    Copy-Item "$out\$(if ($Debug) {'padnook.exe'} else {'PadNook.exe'})", "$out\WebView2Loader.dll" $CopyTo -Force
}
Write-Host "OK -> $out"
