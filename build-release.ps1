# 一键编译 Release 并自动按 Cargo.toml 版本号输出 熊猫装机盒-vX.Y.Z.exe
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

$verLine = Select-String -Path '.\Cargo.toml' -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
if (-not $verLine) { throw '无法从 Cargo.toml 读取版本号' }
$version = $verLine.Matches[0].Groups[1].Value
$outName = "熊猫装机盒-v$version.exe"

Write-Host "正在编译 $outName ..." -ForegroundColor Green
cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Copy-Item '.\target\release\win-installer.exe' ".\$outName" -Force
Write-Host "打包完成: $PSScriptRoot\$outName" -ForegroundColor Cyan
