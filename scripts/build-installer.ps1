# Builds the Files installer with the next version number and puts it on the Desktop.
#   .\scripts\build-installer.ps1          0.2.5 -> 0.2.6 (the last number is the build number, it always goes up)
#   .\scripts\build-installer.ps1 -Minor   0.2.6 -> 0.3.7
#   .\scripts\build-installer.ps1 -Major   0.3.7 -> 1.0.8
# The version is written to Cargo.toml and tauri.conf.json (the app's About page reads it from there).
# Older Files installers on the Desktop are removed, so only the newest one is left.
param([switch]$Minor, [switch]$Major, [string]$Out = [Environment]::GetFolderPath('Desktop'))
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

$conf = Join-Path $root 'tauri.conf.json'
$cargo = Join-Path $root 'Cargo.toml'
$text = [IO.File]::ReadAllText($conf)
if ($text -notmatch '"version":\s*"(\d+)\.(\d+)\.(\d+)"') { throw 'No version in tauri.conf.json' }
[int]$ma = $Matches[1]; [int]$mi = $Matches[2]; [int]$build = [int]$Matches[3] + 1
if ($Major) { $ma++; $mi = 0 } elseif ($Minor) { $mi++ }
$old = "$($Matches[1]).$($Matches[2]).$($Matches[3])"
$new = "$ma.$mi.$build"

$utf8 = New-Object Text.UTF8Encoding($false)
[IO.File]::WriteAllText($conf, ($text -replace '("version":\s*")\d+\.\d+\.\d+(")', "`${1}$new`${2}"), $utf8)
$c = [IO.File]::ReadAllText($cargo)
[IO.File]::WriteAllText($cargo, ([regex]'(?m)^version = "\d+\.\d+\.\d+"').Replace($c, "version = `"$new`"", 1), $utf8)
Write-Host "Version $old -> $new"

# Only the dev build (it locks target\release\files.exe); an installed Files keeps running.
Get-Process files -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq (Join-Path $root 'target\release\files.exe') } | Stop-Process -Force
$ErrorActionPreference = 'Continue'  # cargo prints progress on stderr
cargo tauri build 2>&1 | Out-Host
$ErrorActionPreference = 'Stop'
if ($LASTEXITCODE -ne 0) { throw "Build failed (exit $LASTEXITCODE). The version stays at $new; run again to build $ma.$mi.$($build + 1)." }

$setup = Join-Path $root "target\release\bundle\nsis\Files_${new}_x64-setup.exe"
if (-not (Test-Path $setup)) { throw "Installer not found: $setup" }
Get-ChildItem $Out -Filter 'Files_*.exe' | Where-Object { $_.Name -match '^Files_(x64_EN_)?[\d.]+' } | Remove-Item -Force
$dest = Join-Path $Out "Files_x64_EN_$new.exe"
Copy-Item $setup $dest
Write-Host "Installer: $dest"
Write-Host "SHA-256:   $((Get-FileHash $dest).Hash)"
