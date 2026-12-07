<#
.SYNOPSIS
  Publishes a new PadNook (Rust) version on GitHub: sets the version, builds the Windows exe, writes
  SHA256SUMS and creates the release with PadNook-Setup.exe (the download for new users), PadNook.exe, WebView2Loader.dll, SHA256SUMS and a zip of both.
  Installed copies then offer the update. Pushing the tag also starts the macOS/Linux workflow, which
  attaches PadNook-rs-mac.zip and the .deb to the same release.
.EXAMPLE
  .\release.ps1 -Version 2.0.1 -NotesFile note.md
#>
param(
    [Parameter(Mandatory)] [string]$Version,
    [string]$Notes = '',
    [string]$NotesFile = '',
    [string]$Repo = 'AgaresFX/PadNook-rs'
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot

if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "Versione non valida: usa il formato 1.2.3" }
if (-not (Get-Command gh -ErrorAction SilentlyContinue)) { throw "GitHub CLI (gh) non trovato: https://cli.github.com" }

# 1. Version in Cargo.toml (the exe, the .deb and the updater read it from there)
$cargo = Join-Path $root 'Cargo.toml'
$utf8 = New-Object System.Text.UTF8Encoding($false)
$text = Get-Content $cargo -Raw
$text = [regex]::Replace($text, '(?m)^version = "[^"]+"', "version = `"$Version`"", 1)
[IO.File]::WriteAllText($cargo, $text, $utf8)

# 2. Build (dist\PadNook.exe + dist\WebView2Loader.dll)
& (Join-Path $root 'build.ps1')
if ($LASTEXITCODE) { throw "Compilazione non riuscita" }

# 3. Checksums checked by the updater before installing, and the zip for the first download
$dist = Join-Path $root 'dist'
$files = @('PadNook.exe', 'WebView2Loader.dll') | ForEach-Object { Join-Path $dist $_ }
$sums = $files | ForEach-Object { "$((Get-FileHash $_ -Algorithm SHA256).Hash.ToLower())  $(Split-Path $_ -Leaf)" }
$sumsFile = Join-Path $dist 'SHA256SUMS'
[IO.File]::WriteAllText($sumsFile, ($sums -join "`n") + "`n", $utf8)
$zip = Join-Path $dist 'PadNook-rs-windows.zip'
Remove-Item $zip -ErrorAction SilentlyContinue
Compress-Archive -Path $files -DestinationPath $zip

# 4. Commit the version, tag and GitHub release
git -C $root add Cargo.toml Cargo.lock
git -C $root commit -m "Versione $Version" | Out-Null
git -C $root push
$setup = Join-Path $dist 'PadNook-Setup.exe'
$ghArgs = @('release', 'create', "v$Version", $setup, $zip, $files[0], $files[1], $sumsFile, '--repo', $Repo, '--title', "PadNook $Version", '--target', 'main')
if ($NotesFile) { $ghArgs += @('--notes-file', $NotesFile) } elseif ($Notes) { $ghArgs += @('--notes', $Notes) } else { $ghArgs += '--generate-notes' }
& gh @ghArgs
if ($LASTEXITCODE) { throw "Creazione della release non riuscita" }
Write-Host "Release v$Version pubblicata. macOS e Linux arrivano tra qualche minuto (workflow Build macOS and Linux)."
