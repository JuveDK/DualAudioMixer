[CmdletBinding()]
param(
    [string]$InstallDir = $(if ($env:DAM_INSTALL_DIR) { $env:DAM_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "DualAudioMixer" }),
    [switch]$PurgeSettings = ($env:DAM_PURGE_SETTINGS -eq "1")
)

$ErrorActionPreference = "Stop"

Write-Host "=== Desinstalador de DualAudioMixer ===" -ForegroundColor Cyan

foreach ($proc in @("DualAudioMixer", "VolumeDispatcher")) {
    Get-Process -Name $proc -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
}
Start-Sleep -Milliseconds 350

$runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
if (Test-Path $runKey) {
    Remove-ItemProperty -Path $runKey -Name "DualAudioMixer" -ErrorAction SilentlyContinue
}

$msCmdKey = "Registry::HKCU\Software\Classes\ms-settings\Shell\Open\command"
$backupFile = Join-Path $InstallDir "ms-settings-backup.reg"
if (Test-Path $backupFile) {
    cmd /c "reg delete `"HKCU\Software\Classes\ms-settings`" /f >nul 2>&1"
    cmd /c "reg import `"$backupFile`" >nul 2>&1"
    Write-Host "[OK] Configuración ms-settings restaurada desde respaldo." -ForegroundColor Green
} elseif (Test-Path $msCmdKey) {
    $val = (Get-ItemProperty -Path $msCmdKey -ErrorAction SilentlyContinue).'(default)'
    if ($val -and ($val -like "*VolumeDispatcher.exe*")) {
        cmd /c "reg delete `"HKCU\Software\Classes\ms-settings`" /f >nul 2>&1"
        Write-Host "[OK] Redirección ms-settings de VolumeDispatcher eliminada." -ForegroundColor Green
    }
}

$currentPath = [Environment]::GetEnvironmentVariable("Path", "User")
if ($currentPath) {
    $normTarget = $InstallDir.TrimEnd('\')
    $filtered = $currentPath -split ";" | Where-Object { $_ -and ($_.TrimEnd('\') -ine $normTarget) }
    [Environment]::SetEnvironmentVariable("Path", ($filtered -join ";"), "User")
}

$shortcutPath = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\DualAudioMixer.lnk"
Remove-Item -Path $shortcutPath -Force -ErrorAction SilentlyContinue

if (Test-Path $InstallDir) {
    Remove-Item -Path $InstallDir -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host "[OK] Carpeta eliminada: $InstallDir" -ForegroundColor Green
}

if ($PurgeSettings) {
    Remove-Item -Path "Registry::HKCU\Software\DualAudioMixer" -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host "[OK] Preferencias en HKCU\Software\DualAudioMixer eliminadas." -ForegroundColor Green
}

Write-Host "[OK] DualAudioMixer desinstalado correctamente." -ForegroundColor Cyan
