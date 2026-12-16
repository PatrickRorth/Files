# Builds Files and runs all tests: the Rust ones, and the window tests, which start the real app and use it with
# mouse and keyboard.
#   .\scripts\test.ps1              everything
#   .\scripts\test.ps1 -Window      only the window tests (builds first if something changed)
#   .\scripts\test.ps1 -Window -Name "rename"   only window tests with this in their name
param([switch]$Window, [string]$Name = '')
$ErrorActionPreference = 'Continue'  # cargo prints progress on stderr; exit codes decide
Set-Location (Split-Path $PSScriptRoot -Parent)

if (-not $Window) {
    cargo test --release
    if ($LASTEXITCODE -ne 0) { Write-Host 'The Rust tests failed.' -ForegroundColor Red; exit 1 }
}
cargo build --release
if ($LASTEXITCODE -ne 0) { Write-Host 'The build failed.' -ForegroundColor Red; exit 1 }

$v = try { [version]((node --version) -replace '^v', '') } catch { $null }
if (-not $v -or $v.Major -lt 22) { Write-Host 'The window tests need Node.js 22 or newer.' -ForegroundColor Red; exit 1 }
$opts = @('--test', '--test-concurrency=1', '--test-reporter=spec')
if ($Name) { $opts += "--test-name-pattern=/$Name/i" }
node @opts 'tests/ui/*.test.mjs'
if ($LASTEXITCODE -ne 0) { Write-Host 'The window tests failed.' -ForegroundColor Red; exit 1 }
Write-Host 'All tests passed.' -ForegroundColor Green
exit 0
