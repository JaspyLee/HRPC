# Replaces legacy G-Helper X3D with the modular, dual-slot HRPC Edge + Tray runtime.
# Self-elevates via UAC so it can stop elevated g-helper-x3d.exe and register HighestAvailable tasks.

param(
    [string]$HrpcBinDir = "P:\hrpc\target\release",
    [string]$LegacySmuBin = "P:\g-helper-X3D\assets\RyzenSMU.bin"
)

$ErrorActionPreference = "Stop"

# Self-elevate if not Administrator.
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host "Requesting elevation to replace legacy G-Helper X3D..."
    Start-Process powershell.exe -Verb RunAs -ArgumentList @(
        "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"",
        "-HrpcBinDir", "`"$HrpcBinDir`"",
        "-LegacySmuBin", "`"$LegacySmuBin`""
    )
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

# Stage RyzenSMU.bin outside Git for PawnIO runtime loading.
$AssetsDir = Join-Path $env:APPDATA "HRPC\assets"
New-Item -ItemType Directory -Force -Path $AssetsDir | Out-Null
if (Test-Path $LegacySmuBin) {
    Copy-Item $LegacySmuBin (Join-Path $AssetsDir "RyzenSMU.bin") -Force
}

# Stop legacy g-helper-x3d and any running HRPC processes cleanly.
Write-Host "Stopping legacy g-helper-x3d and existing HRPC processes..."
foreach ($name in @("g-helper-x3d", "hrpc-tray", "hrpc-edge", "hrpcd")) {
    Get-Process -Name $name -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
}
Start-Sleep -Milliseconds 800

# Sync both A/B slots to the newly built hrpcd.exe.
foreach ($slot in @("a", "b")) {
    $slotDir = Join-Path $env:APPDATA "HRPC\slots\$slot"
    New-Item -ItemType Directory -Force -Path $slotDir | Out-Null
    Copy-Item $DaemonExe (Join-Path $slotDir "hrpcd.exe") -Force
}

# Disable legacy \GHelperX3D scheduled task if present.
if (Get-ScheduledTask -TaskName "GHelperX3D" -ErrorAction SilentlyContinue) {
    Disable-ScheduledTask -TaskName "GHelperX3D" | Out-Null
    Write-Host "Disabled legacy scheduled task \GHelperX3D."
}

# Register \HRPC-Edge (HighestAvailable for SMU/WMI/services) and \HRPC-Tray (interactive user).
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

Write-Host "Starting \HRPC-Edge and \HRPC-Tray..."
Start-ScheduledTask -TaskName "HRPC-Edge"
Start-Sleep -Seconds 2
Start-ScheduledTask -TaskName "HRPC-Tray"
Start-Sleep -Seconds 2

Write-Host "Verifying HRPC Edge status..."
& $CtlExe status
Write-Host ""
Write-Host "Cutover complete! Open http://127.0.0.1:7472/ or double-click the HRPC tray icon."
Write-Host "Press any key to close..."
$null = $Host.UI.RawUI.ReadKey("NoEcho,IncludeKeyDown")
