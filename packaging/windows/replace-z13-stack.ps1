# Replaces legacy G-Helper Flow Z13 & LM-Runner tray/web wrappers with the modular,
# dual-slot HRPC Edge + Tray runtime. Keeps ALL legacy files, models, and configs on disk
# as a fallback and preserves detached inference backends by default.
# Self-elevates via UAC so it can stop elevated legacy processes, disable \GHelperZ13,
# and register \HRPC-Edge (HighestAvailable) and \HRPC-Tray (Interactive Limited).

param(
    [string]$HrpcBinDir = "",
    [string]$LegacySmuBin = "D:\G-Helper\app\Pawn\RyzenSMU.bin",
    [switch]$NonInteractive,
    [switch]$KeepInference = $true
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($HrpcBinDir)) {
    $candidate = Join-Path $PSScriptRoot "..\..\target\release"
    $HrpcBinDir = (Resolve-Path $candidate).Path
}

# Self-elevate if not Administrator.
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    if ($NonInteractive) {
        Write-Error "Administrator privileges required to disable legacy tasks and register \HRPC-Edge / \HRPC-Tray. Re-run this script from an elevated PowerShell prompt (or without -NonInteractive to trigger UAC)."
        exit 2
    }
    Write-Host "Requesting elevation to replace legacy G-Helper Z13 / LM-Runner stack..."
    $argList = @(
        "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"",
        "-HrpcBinDir", "`"$HrpcBinDir`""
    )
    if ($KeepInference) { $argList += "-KeepInference" }
    Start-Process powershell.exe -Verb RunAs -ArgumentList $argList
    exit 0
}

$EdgeExe = Join-Path $HrpcBinDir "hrpc-edge.exe"
$DaemonExe = Join-Path $HrpcBinDir "hrpcd.exe"
$TrayExe = Join-Path $HrpcBinDir "hrpc-tray.exe"
$CtlExe = Join-Path $HrpcBinDir "hrpcctl.exe"

foreach ($req in @($EdgeExe, $DaemonExe, $TrayExe, $CtlExe)) {
    if (-not (Test-Path $req)) {
        throw "Missing HRPC binary: $req (run 'cargo build --release --workspace' first)"
    }
}

# 1. Stop legacy G-Helper Z13 / GHelper processes (files remain on disk as fallback).
Write-Host "Stopping legacy G-Helper processes (if running)..."
foreach ($name in @("g-helper-z13", "GHelper")) {
    Get-Process -Name $name -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
}

# 2. Stop legacy LM-Runner tray/web wrappers while preserving detached inference servers.
Write-Host "Stopping legacy LM-Runner tray/web wrapper processes (KeepInference=$KeepInference)..."
$legacyProcs = Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | Where-Object {
    $cmd = [string]$_.CommandLine
    if (-not $cmd) { return $false }
    if ($KeepInference -and $cmd -match 'llama-server|gufo\.exe|lemond\.exe|gufo-search-bridge\.py|ComfyUI\\main\.py') {
        return $false
    }
    $cmd -match 'qwen-tray\.ps1|remote_web\.py|agent_proxy\.py'
}
foreach ($p in $legacyProcs) {
    Write-Host "  Stopping legacy wrapper PID $($p.ProcessId): $($p.Name)"
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
}

# 3. Disable legacy scheduled tasks (never deleted — kept as fallback).
foreach ($taskName in @("GHelperZ13", "GHelper", "LM-Runner", "QwenTray")) {
    if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
        Disable-ScheduledTask -TaskName $taskName | Out-Null
        Write-Host "Disabled legacy scheduled task \$taskName."
    }
}

# 4. Remove legacy g-helper / LM-Runner Run registry entries (if present).
foreach ($regPath in @(
    "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run",
    "HKLM:\Software\Microsoft\Windows\CurrentVersion\Run"
)) {
    $props = Get-ItemProperty -Path $regPath -ErrorAction SilentlyContinue
    if (-not $props) { continue }
    foreach ($p in $props.PSObject.Properties) {
        if ($p.Name -in @("PSPath", "PSParentPath", "PSChildName", "PSDrive", "PSProvider")) { continue }
        $val = [string]$p.Value
        if ($p.Name -match 'g-?helper|lm-?runner|qwen-?tray' -or $val -match 'g-?helper|lm-?runner|qwen-?tray') {
            Remove-ItemProperty -Path $regPath -Name $p.Name -ErrorAction SilentlyContinue
            Write-Host "Removed legacy autostart entry '$($p.Name)' from $regPath."
        }
    }
}

# 4b. Stage PawnIO RyzenSMU.bin outside Git for Strix Halo SMU Curve Optimizer / PM Table access.
if (-not [string]::IsNullOrWhiteSpace($LegacySmuBin) -and (Test-Path $LegacySmuBin)) {
    $assetsDir = Join-Path $env:APPDATA "HRPC\assets"
    New-Item -ItemType Directory -Force -Path $assetsDir | Out-Null
    Copy-Item $LegacySmuBin (Join-Path $assetsDir "RyzenSMU.bin") -Force
    Write-Host "Staged RyzenSMU.bin to $assetsDir\RyzenSMU.bin (outside Git)."
}

# 5. Register \HRPC-Edge (HighestAvailable for ATKACPI/WMI) and \HRPC-Tray (interactive Limited).
$UserId = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name

$EdgeAction = New-ScheduledTaskAction -Execute $EdgeExe -WorkingDirectory $HrpcBinDir
$EdgeTrigger = New-ScheduledTaskTrigger -AtLogOn
$EdgePrincipal = New-ScheduledTaskPrincipal -UserId $UserId -LogonType Interactive -RunLevel Highest
$EdgeSettings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Seconds 0) -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName "HRPC-Edge" -Action $EdgeAction -Trigger $EdgeTrigger -Principal $EdgePrincipal -Settings $EdgeSettings -Force | Out-Null

$TrayAction = New-ScheduledTaskAction -Execute $TrayExe -WorkingDirectory $HrpcBinDir
$TrayTrigger = New-ScheduledTaskTrigger -AtLogOn
$TrayPrincipal = New-ScheduledTaskPrincipal -UserId $UserId -LogonType Interactive -RunLevel Limited
$TraySettings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Seconds 0) -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName "HRPC-Tray" -Action $TrayAction -Trigger $TrayTrigger -Principal $TrayPrincipal -Settings $TraySettings -Force | Out-Null

# 6. Upgrade live via dual-slot deploy (NEVER kill running hrpc-edge / hrpcd to upgrade).
$edgeRunning = Get-Process -Name "hrpc-edge" -ErrorAction SilentlyContinue
if ($edgeRunning) {
    Write-Host "hrpc-edge is already running — performing zero-downtime dual-slot deploy..."
    & $CtlExe deploy --from $DaemonExe --sync-both
    if ($LASTEXITCODE -ne 0) {
        throw "Dual-slot deploy failed (exit $LASTEXITCODE)"
    }
} else {
    Write-Host "Staging A/B slots and starting \HRPC-Edge..."
    foreach ($slot in @("a", "b")) {
        $slotDir = Join-Path $env:APPDATA "HRPC\slots\$slot"
        New-Item -ItemType Directory -Force -Path $slotDir | Out-Null
        Copy-Item $DaemonExe (Join-Path $slotDir "hrpcd.exe") -Force
    }
    Start-ScheduledTask -TaskName "HRPC-Edge"
    Start-Sleep -Seconds 3
}

if (-not (Get-Process -Name "hrpc-tray" -ErrorAction SilentlyContinue)) {
    Write-Host "Starting \HRPC-Tray..."
    Start-ScheduledTask -TaskName "HRPC-Tray"
    Start-Sleep -Seconds 2
}

Write-Host "Verifying HRPC Edge status..."
& $CtlExe status
Write-Host ""
Write-Host "Cutover complete! Legacy G-Helper / LM-Runner files remain untouched on disk as fallback."
if (-not $NonInteractive) {
    Write-Host "Press any key to close..."
    $null = $Host.UI.RawUI.ReadKey("NoEcho,IncludeKeyDown")
}
