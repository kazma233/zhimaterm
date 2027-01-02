# Windows 用户级安装/卸载：把 `nsh package --target windows` 的产物目录
# (runner exe + nsh/ bundle,runner 找不到旁边的 nsh/ 起不来)装到
# %LOCALAPPDATA%\Programs,并注册开始菜单快捷方式。图标由 nsh 内嵌进 runner exe。
# 只装主程序;pty-probe 是开发探针,不随用户安装。
# nsh 产物按 nsh.json name 命名(Package),安装后改为 bin 名(App)以保持进程名。
param(
    [Parameter(Mandatory = $true)] [string]$App,
    [Parameter(Mandatory = $true)] [string]$Package,
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'

$pkgDir = Join-Path ".nsh\out" $Package
$binDir = Join-Path $env:LOCALAPPDATA "Programs\$App"
$exe = Join-Path $binDir "$App.exe"
$menuDir = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
$lnk = Join-Path $menuDir "$App.lnk"

if ($Uninstall) {
    Remove-Item -Force -ErrorAction SilentlyContinue $lnk
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $binDir
    Write-Host "uninstalled $App"
    exit 0
}

if (-not (Test-Path (Join-Path $pkgDir "$Package.exe"))) {
    Write-Error "package output not found: $pkgDir (run nsh package --target windows first)"
    exit 1
}

Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $binDir
New-Item -ItemType Directory -Force -Path $binDir | Out-Null
Copy-Item (Join-Path $pkgDir '*') $binDir -Recurse -Force
Rename-Item (Join-Path $binDir "$Package.exe") "$App.exe"

$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut($lnk)
$shortcut.TargetPath = $exe
$shortcut.WorkingDirectory = $binDir
$shortcut.IconLocation = "$exe,0"
$shortcut.Save()

Write-Host "installed $App -> $exe"
