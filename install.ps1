[CmdletBinding()]
param(
    [string]$InstallDir = $(if ($env:DAM_INSTALL_DIR) { $env:DAM_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "DualAudioMixer" }),
    [string]$Repo = $(if ($env:DAM_REPO) { $env:DAM_REPO } else { "JuveDK/DualAudioMixer" }),
    [switch]$Startup = ($env:DAM_STARTUP -eq "1"),
    [switch]$HookVolumeMixer = ($env:DAM_HOOK_MIXER -eq "1"),
    [switch]$FromSource = ($env:DAM_FROM_SOURCE -eq "1"),
    [switch]$NoLaunch = ($env:DAM_NO_LAUNCH -eq "1")
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

Write-Host "=== Instalador de DualAudioMixer ===" -ForegroundColor Cyan

if (-not [Environment]::Is64BitOperatingSystem) {
    throw "DualAudioMixer requiere Windows de 64 bits (x64)."
}

function Stop-RunningBinaries {
    foreach ($proc in @("DualAudioMixer", "VolumeDispatcher")) {
        Get-Process -Name $proc -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    }
    Start-Sleep -Milliseconds 350
}

function Add-UserPath([string]$Dir) {
    $current = [Environment]::GetEnvironmentVariable("Path", "User")
    $parts = @()
    if ($current) {
        $parts = $current -split ";" | Where-Object { $_ -and ($_.Trim() -ne "") }
    }
    $normTarget = $Dir.TrimEnd('\')
    if (-not ($parts | Where-Object { $_.TrimEnd('\') -ieq $normTarget })) {
        $newPath = (@($parts) + $normTarget) -join ";"
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        $env:Path = "$env:Path;$normTarget"
        Write-Host "[OK] Agregado al PATH del usuario: $normTarget" -ForegroundColor Green
    }
}

function New-StartMenuShortcut([string]$ExePath, [string]$WorkDir) {
    $programsDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
    $shortcutPath = Join-Path $programsDir "DualAudioMixer.lnk"
    $shell = New-Object -ComObject WScript.Shell
    $sc = $shell.CreateShortcut($shortcutPath)
    $sc.TargetPath = $ExePath
    $sc.WorkingDirectory = $WorkDir
    $sc.Description = "Panel Divisor de Audio y Mezclador Dual WASAPI"
    $sc.IconLocation = "$ExePath,0"
    $sc.Save()
    Write-Host "[OK] Acceso directo creado en Menú Inicio." -ForegroundColor Green
}

function Register-Startup([string]$ExePath) {
    $runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
    if (-not (Test-Path $runKey)) {
        New-Item -Path $runKey -Force | Out-Null
    }
    Set-ItemProperty -Path $runKey -Name "DualAudioMixer" -Value "`"$ExePath`" --silent"
    Write-Host "[OK] Inicio automático con Windows habilitado (--silent)." -ForegroundColor Green
}

function Register-VolumeMixerHook([string]$DispatcherPath, [string]$Dir) {
    $msKey = "HKCU\Software\Classes\ms-settings"
    $backupFile = Join-Path $Dir "ms-settings-backup.reg"
    if ((Test-Path "Registry::$msKey") -and -not (Test-Path $backupFile)) {
        cmd /c "reg export `"$msKey`" `"$backupFile`" /y >nul 2>&1"
    }
    $cmdPath = "Registry::$msKey\Shell\Open\command"
    New-Item -Path $cmdPath -Force | Out-Null
    Set-ItemProperty -Path $cmdPath -Name "(Default)" -Value "`"$DispatcherPath`" `"%1`""
    Set-ItemProperty -Path $cmdPath -Name "DelegateExecute" -Value ""
    Write-Host "[OK] Redirección opcional ms-settings:apps-volume habilitada." -ForegroundColor Green
}

Stop-RunningBinaries
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

$installedFrom = $null
$localDir = $PSScriptRoot
if ($localDir -and (Test-Path (Join-Path $localDir "DualAudioMixer.exe")) -and -not $FromSource) {
    Write-Host "[*] Instalando binarios locales desde $localDir..." -ForegroundColor Yellow
    foreach ($bin in @("DualAudioMixer.exe", "dual_cli.exe", "VolumeDispatcher.exe", "list_all_endpoints.exe")) {
        $src = Join-Path $localDir $bin
        if (Test-Path $src) {
            Copy-Item $src (Join-Path $InstallDir $bin) -Force
        }
    }
    $installedFrom = "local"
}

if (-not $installedFrom -and -not $FromSource) {
    $headers = @{ "User-Agent" = "DualAudioMixer-Installer" }
    $apiUrl = "https://api.github.com/repos/$Repo/releases/latest"
    try {
        Write-Host "[*] Consultando último release en GitHub ($Repo)..." -ForegroundColor Yellow
        $rel = Invoke-RestMethod -Uri $apiUrl -Headers $headers -TimeoutSec 20
        $zipAsset = $rel.assets | Where-Object { $_.name -like "*.zip" } | Select-Object -First 1
        if ($zipAsset) {
            $tmpRoot = Join-Path $env:TEMP ("DualAudioMixer-" + [guid]::NewGuid().ToString("N"))
            New-Item -ItemType Directory -Force -Path $tmpRoot | Out-Null
            try {
                $zipFile = Join-Path $tmpRoot $zipAsset.name
                Write-Host "[*] Descargando $($zipAsset.name)..." -ForegroundColor Yellow
                Invoke-WebRequest -Uri $zipAsset.browser_download_url -OutFile $zipFile -Headers $headers -UseBasicParsing -TimeoutSec 60

                $shaAsset = $rel.assets | Where-Object { $_.name -eq "$($zipAsset.name).sha256" } | Select-Object -First 1
                if ($shaAsset) {
                    $shaResp = Invoke-WebRequest -Uri $shaAsset.browser_download_url -Headers $headers -UseBasicParsing -TimeoutSec 20
                    $shaRaw = if ($shaResp.Content -is [byte[]]) {
                        [System.Text.Encoding]::UTF8.GetString($shaResp.Content)
                    } else {
                        [string]$shaResp.Content
                    }
                    $shaText = $shaRaw.Trim()
                    $expectedHash = ($shaText -split "\s+")[0].ToLowerInvariant()
                    $actualHash = (Get-FileHash -Path $zipFile -Algorithm SHA256).Hash.ToLowerInvariant()
                    if ($expectedHash -and ($expectedHash -ne $actualHash)) {
                        throw "Verificación SHA256 fallida ($actualHash != $expectedHash)."
                    }
                    Write-Host "[OK] Checksum SHA256 verificado." -ForegroundColor Green
                }

                $extractDir = Join-Path $tmpRoot "unpacked"
                Expand-Archive -Path $zipFile -DestinationPath $extractDir -Force
                $exeFound = Get-ChildItem -Path $extractDir -Recurse -Filter "DualAudioMixer.exe" | Select-Object -First 1
                if (-not $exeFound) {
                    throw "El paquete descargado no contiene DualAudioMixer.exe."
                }
                $srcFolder = $exeFound.DirectoryName
                foreach ($bin in @("DualAudioMixer.exe", "dual_cli.exe", "VolumeDispatcher.exe", "list_all_endpoints.exe")) {
                    $candidate = Join-Path $srcFolder $bin
                    if (Test-Path $candidate) {
                        Copy-Item $candidate (Join-Path $InstallDir $bin) -Force
                    }
                }
                $installedFrom = "release"
            } finally {
                Remove-Item -Path $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    } catch {
        Write-Host "[!] No se encontró un release precompilado descargable ($($_.Exception.Message))." -ForegroundColor DarkYellow
    }
}

if (-not $installedFrom) {
    $hasCargo = [bool](Get-Command cargo -ErrorAction SilentlyContinue)
    $hasGit = [bool](Get-Command git -ErrorAction SilentlyContinue)
    if (-not $hasCargo -or -not $hasGit) {
        throw "No hay release binario disponible y faltan herramientas para compilar desde fuente (git y cargo). Instala Rust (https://rustup.rs) y Git, o publica el release en GitHub."
    }
    $tmpBuild = Join-Path $env:TEMP ("DualAudioMixer-src-" + [guid]::NewGuid().ToString("N"))
    try {
        Write-Host "[*] Clonando y compilando desde fuente ($Repo)..." -ForegroundColor Yellow
        git clone --depth 1 "https://github.com/$Repo.git" $tmpBuild
        if ($LASTEXITCODE -ne 0) { throw "Falló git clone." }
        $cargoTargetDir = Join-Path $tmpBuild "target"
        Push-Location $tmpBuild
        try {
            cargo build --release --locked --target-dir $cargoTargetDir
            if ($LASTEXITCODE -ne 0) { throw "Falló cargo build --release." }
            foreach ($bin in @("DualAudioMixer.exe", "dual_cli.exe", "VolumeDispatcher.exe", "list_all_endpoints.exe")) {
                $built = Join-Path $cargoTargetDir "release\$bin"
                if (Test-Path $built) {
                    Copy-Item $built (Join-Path $InstallDir $bin) -Force
                }
            }
            $installedFrom = "source"
        } finally {
            Pop-Location
        }
    } finally {
        Remove-Item -Path $tmpBuild -Recurse -Force -ErrorAction SilentlyContinue
    }
}

$mainExe = Join-Path $InstallDir "DualAudioMixer.exe"
$dispExe = Join-Path $InstallDir "VolumeDispatcher.exe"
if (-not (Test-Path $mainExe)) {
    throw "Instalación incompleta: no se encontró $mainExe."
}

Add-UserPath $InstallDir
New-StartMenuShortcut -ExePath $mainExe -WorkDir $InstallDir

if ($Startup) {
    Register-Startup -ExePath $mainExe
}
if ($HookVolumeMixer -and (Test-Path $dispExe)) {
    Register-VolumeMixerHook -DispatcherPath $dispExe -Dir $InstallDir
}

Write-Host ""
Write-Host "[OK] DualAudioMixer instalado en: $InstallDir (origen: $installedFrom)" -ForegroundColor Green
Write-Host "     CLI disponible: dual_cli status | dual_cli list-devices" -ForegroundColor Gray

if (-not $NoLaunch) {
    Start-Process -FilePath $mainExe -WorkingDirectory $InstallDir
    Write-Host "[OK] DualAudioMixer ejecutándose en la bandeja del sistema." -ForegroundColor Cyan
}
