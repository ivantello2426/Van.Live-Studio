# Genera el instalador de Van.Live Studio para Windows: dist\Van.Live-Studio-Setup-<versión>.exe
# Requiere Inno Setup 6 (winget install JRSoftware.InnoSetup).
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
Write-Host "Van.Live Studio ${version}: compilando la versión release..."
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "Falló la compilación" }

$iscc = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw "No se encontró Inno Setup 6: winget install JRSoftware.InnoSetup" }

& $iscc "/DAppVersion=$version" "installer\vanlive.iss"
if ($LASTEXITCODE -ne 0) { throw "Falló Inno Setup" }
Write-Host "Instalador: $root\dist\Van.Live-Studio-Setup-$version.exe"
