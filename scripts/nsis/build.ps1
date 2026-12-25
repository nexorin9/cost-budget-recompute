#Requires -Version 5.1
<#
.SYNOPSIS
  成本预算复算 —— NSIS 安装包离线构建（无需外网）。

.DESCRIPTION
  基于 tauri-bundler 2.11.1 的 installer.nsi 模板（已渲染 + 离线适配，偏差清单见
  同目录 README.md），用 NSIS 3.x 的 makensis 编译出医院可分发的安装包。

  前置条件：
    1) 已构建主程序：cargo build --release -p costreview-app
       （产出 target\release\costreview-app.exe）
    2) makensis.exe 可用（三选一）：
       - MSYS2：pacman -S mingw-w64-x86_64-nsis
       - 官方 NSIS 安装程序（安装后 makensis 在 PATH）
       - 设置环境变量 NSIS_PATH 指向含 makensis.exe 的目录

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File build.ps1
  powershell -ExecutionPolicy Bypass -File build.ps1 -BinaryPath D:\build\costreview-app.exe -OutFile D:\out\setup.exe
#>
param(
  [string]$BinaryPath = (Join-Path $PSScriptRoot '..\..\target\release\costreview-app.exe'),
  [string]$OutFile    = (Join-Path $PSScriptRoot '..\..\target\release\bundle\nsis\x64\成本预算复算_0.1.0_x64-setup.exe')
)
$ErrorActionPreference = 'Stop'

# 定位 makensis：NSIS_PATH → PATH → MSYS2 默认位置
$makensis = $null
if ($env:NSIS_PATH) {
  $c = Join-Path $env:NSIS_PATH 'makensis.exe'
  if (Test-Path $c) { $makensis = $c }
}
if (-not $makensis) {
  $cmd = Get-Command makensis.exe -ErrorAction SilentlyContinue
  if ($cmd) { $makensis = $cmd.Source }
}
if (-not $makensis) {
  $c = 'C:\msys64\mingw64\bin\makensis.exe'
  if (Test-Path $c) { $makensis = $c }
}
if (-not $makensis) {
  throw '未找到 makensis.exe：请安装 NSIS 3.x（MSYS2: pacman -S mingw-w64-x86_64-nsis；或官方安装包），或设置 NSIS_PATH'
}

if (-not (Test-Path $BinaryPath)) {
  throw "未找到主程序：$BinaryPath（请先运行：cargo build --release -p costreview-app）"
}
$BinaryPath = (Resolve-Path $BinaryPath).Path
# Tauri v2 要求 WebView2Loader.dll 与主程序同目录（安装包必须一并打包，否则安装后启动即退）
$loader = Join-Path (Split-Path $BinaryPath) 'WebView2Loader.dll'
if (-not (Test-Path $loader)) {
  throw "未找到 WebView2Loader.dll：$loader（Tauri v2 需与主程序同目录；请先 cargo build --release -p costreview-app）"
}
$license = (Resolve-Path (Join-Path $PSScriptRoot '..\..\LICENSE')).Path
$icon = (Resolve-Path (Join-Path $PSScriptRoot '..\..\crates\costreview-app\src-tauri\icons\icon.ico')).Path
New-Item -ItemType Directory -Force -Path (Split-Path $OutFile) | Out-Null

Write-Host "makensis : $makensis"
Write-Host "binary   : $BinaryPath"
Write-Host "output   : $OutFile"

# -INPUTCHARSET/-OUTPUTCHARSET 与 -V3 同 tauri-bundler 的 makensis 调用参数；
# 路径类 define 用 -D 覆盖 installer.nsi 里的 !ifndef 默认值（已实测 -D 语义）。
& $makensis '-INPUTCHARSET' 'UTF8' '-OUTPUTCHARSET' 'UTF8' '-V3' `
  "-DMAINBINARYSRCPATH=$BinaryPath" `
  "-DWEBVIEW2LOADERPATH=$loader" `
  "-DOUTFILE=$OutFile" `
  "-DLICENSE=$license" `
  "-DINSTALLERICON=$icon" `
  (Join-Path $PSScriptRoot 'installer.nsi')
if ($LASTEXITCODE -ne 0) { throw "makensis 失败（退出码 $LASTEXITCODE）" }

$sizeMB = [math]::Round((Get-Item $OutFile).Length / 1MB, 2)
Write-Host "安装包已生成：$OutFile（$sizeMB MB）"