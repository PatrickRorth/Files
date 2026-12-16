# Builds the Files installer with the next version number and puts it on the Desktop.
#   .\scripts\build-installer.ps1          0.2.5 -> 0.2.6 (the last number is the build number, it always goes up)
#   .\scripts\build-installer.ps1 -Minor   0.2.6 -> 0.3.7
#   .\scripts\build-installer.ps1 -Major   0.3.7 -> 1.0.8
# The version is written to Cargo.toml and tauri.conf.json (the app's About page reads it from there).
# Older Files installers on the Desktop are removed, so only the newest one is left.
# All tests run first (scripts\test.ps1, a few minutes). If one fails, there is no installer and the version stays.
# The installer is signed with the update key (-Key), and its signature goes next to it as <installer>.sig. Installed
# copies of Files only take updates signed with that key, so keep a copy of it somewhere safe (not in the repo).
#   .\scripts\build-installer.ps1 -Publish   also puts it on GitHub as a release, where Files looks for updates
param([switch]$Minor, [switch]$Major, [switch]$Publish, [string]$Notes = '', [string]$Out = [Environment]::GetFolderPath('Desktop'),
  [string]$Key = (Join-Path $HOME '.tauri\files-updates.key'))
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

# Everything that can stop the build is checked before the version changes.
if (-not (Get-Command cargo-tauri -ErrorAction SilentlyContinue)) { throw 'The installer needs the Tauri command line tool. Install it once with: cargo install tauri-cli --locked' }
# Where cargo puts its output; .cargo\config.toml can move it.
$target = (cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).target_directory
if (-not $target) { throw 'cargo metadata gave no target folder.' }
$exe = [IO.Path]::GetFullPath((Join-Path $target 'release\files.exe'))
if (-not (Test-Path $Key)) { throw "The update signing key is missing: $Key. Copy it back from your backup. A new key would mean that installed copies of Files no longer accept updates." }
if ($Publish) {
  $repo = (gh repo view --json nameWithOwner -q .nameWithOwner 2>$null)
  if ($LASTEXITCODE -ne 0 -or -not $repo) { throw 'Publishing needs the GitHub command line tool, signed in: gh auth login' }
}

# A running dev build locks files.exe, so it is asked to close; an installed Files keeps running.
$dev = @(Get-Process files -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe })
$dev | ForEach-Object { [void]$_.CloseMainWindow() }
foreach ($p in $dev) { if (-not $p.WaitForExit(10000)) { throw "Files is still open ($exe). Close it and run this again." } }

& (Join-Path $PSScriptRoot 'test.ps1')
if ($LASTEXITCODE -ne 0) { throw 'The tests did not pass (see above), so no installer was made. The version is unchanged.' }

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

$ErrorActionPreference = 'Continue'  # cargo prints progress on stderr
# The key is only in this process, and only while the installer is built and signed.
$env:TAURI_SIGNING_PRIVATE_KEY = [IO.File]::ReadAllText($Key)
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ''
try { cargo tauri build 2>&1 | Out-Host }
finally { Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY, Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue }
$ErrorActionPreference = 'Stop'
if ($LASTEXITCODE -ne 0) { throw "Build failed (exit $LASTEXITCODE). The version stays at $new; run again to build $ma.$mi.$($build + 1)." }

$setup = Join-Path $target "release\bundle\nsis\Files_${new}_x64-setup.exe"
if (-not (Test-Path $setup)) { throw "Installer not found: $setup" }
if (-not (Test-Path "$setup.sig")) { throw "The installer wasn't signed: $setup.sig is missing." }
Get-ChildItem $Out -Filter 'Files_*' | Where-Object { $_.Name -match '^Files_(x64_EN_)?[\d.]+.*\.exe(\.sig)?$' } | Remove-Item -Force
$dest = Join-Path $Out "Files_x64_EN_$new.exe"
Copy-Item $setup $dest
Copy-Item "$setup.sig" "$dest.sig"
Write-Host "Installer: $dest"
Write-Host "Signature: $dest.sig (for the GitHub release; Files checks it before it installs an update it downloaded)"
Write-Host "SHA-256:   $((Get-FileHash $dest).Hash)"
Write-Host "Update without internet: double-click it, or run Files_x64_EN_$new.exe /S"

if ($Publish) {
  # What Files asks for: tauri.conf.json > plugins > updater > endpoints (the latest release's latest.json).
  $name = Split-Path $dest -Leaf
  $latest = Join-Path (Split-Path $setup) 'latest.json'
  $info = [ordered]@{ version = $new; notes = $Notes; pub_date = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    platforms = [ordered]@{ 'windows-x86_64' = [ordered]@{ signature = [IO.File]::ReadAllText("$setup.sig").Trim(); url = "https://github.com/$repo/releases/download/v$new/$name" } } }
  [IO.File]::WriteAllText($latest, ($info | ConvertTo-Json -Depth 5), $utf8)
  gh release create "v$new" $dest "$dest.sig" $latest --repo $repo --title "Files $new" --notes $(if ($Notes) { $Notes } else { "Files $new" })
  if ($LASTEXITCODE -ne 0) { throw "The installer is built, but the release couldn't be made on GitHub. Try again with: gh release create v$new `"$dest`" `"$dest.sig`" `"$latest`" --repo $repo" }
  Write-Host "Published: https://github.com/$repo/releases/tag/v$new"
}
