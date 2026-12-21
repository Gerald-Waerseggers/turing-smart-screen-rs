<#
.SYNOPSIS
    Starts the Turing screen dashboard when you sign in to Windows, or undoes that.

.DESCRIPTION
    Copies target\release\turing-screen-bg.exe, turing-screen-settings.exe and
    turing-screen-replug.exe (which the settings window installs for freeze recovery) to
    %LOCALAPPDATA%\Programs\turing-screen, so that rebuilding the project does not collide with a
    running dashboard, adds "Turing Screen Settings" to the Start menu, and registers the scheduled
    task "Turing Screen Dashboard". The task starts the dashboard at your sign-in with your normal
    rights; the dashboard logs to turing-screen-bg.log in that folder. The script also disables
    Turing System Monitor's own sign-in task, which would take the screen's COM port, and starts
    the dashboard at once. Run it again after rebuilding to update the copies.

    -Uninstall stops the dashboard, removes the task, the Start menu entry and the folder, and
    enables Turing System Monitor's sign-in task again. The settings file stays, in
    %APPDATA%\turing-screen.

.PARAMETER Arguments
    Options for the dashboard, as for `turing-screen run`, for example "--port COM4". A setting
    given here, such as "--brightness 60", stays fixed: the settings window cannot change it.

.EXAMPLE
    pwsh -File scripts\autostart.ps1 -Arguments "--brightness 60"
#>
param(
    [switch]$Uninstall,
    [string]$Arguments = ""
)

$ErrorActionPreference = "Stop"
$TaskName = "Turing Screen Dashboard"
$VendorTask = "turing system monitor python"
$Dir = Join-Path $env:LOCALAPPDATA "Programs\turing-screen"
$Exe = Join-Path $Dir "turing-screen-bg.exe"
$Gui = Join-Path $Dir "turing-screen-settings.exe"
$Shortcut = Join-Path ([Environment]::GetFolderPath("Programs")) "Turing Screen Settings.lnk"
$User = "$env:USERDOMAIN\$env:USERNAME"
# Left in $Dir when this script disabled the vendor's task, so that -Uninstall enables it again.
$Marker = Join-Path $Dir "vendor-task-disabled"

# Enables or disables Turing System Monitor's sign-in task and says whether it is now in that
# state. The task runs with highest privileges, so changing it takes administrator rights: when
# Windows refuses, this asks for them (a UAC prompt) for just this change.
function Set-VendorTask([bool]$Enabled) {
    $task = Get-ScheduledTask -TaskName $VendorTask -ErrorAction SilentlyContinue
    if (-not $task -or (($task.State -ne "Disabled") -eq $Enabled)) { return $true }
    try {
        if ($Enabled) { Enable-ScheduledTask -TaskName $VendorTask | Out-Null }
        else { Disable-ScheduledTask -TaskName $VendorTask | Out-Null }
    } catch {
        $flag = if ($Enabled) { "/ENABLE" } else { "/DISABLE" }
        $schtasks = Join-Path $env:SystemRoot "System32\schtasks.exe"
        try {
            Start-Process -FilePath $schtasks -ArgumentList "/Change /TN `"$VendorTask`" $flag" `
                -Verb RunAs -WindowStyle Hidden -Wait | Out-Null
        } catch {
            return $false  # the administrator prompt was declined
        }
    }
    $task = Get-ScheduledTask -TaskName $VendorTask
    return (($task.State -ne "Disabled") -eq $Enabled)
}

# Stop the installed dashboard, if it runs, so that it can be replaced or removed.
if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
    Stop-ScheduledTask -TaskName $TaskName
}
Get-Process -Name "turing-screen-bg" -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -eq $Exe } |
    ForEach-Object { $_.Kill(); $_.WaitForExit(5000) | Out-Null }
# A dashboard stopped this way leaves the Gaming design's frame-rate trace session running.
& (Join-Path $env:SystemRoot "System32\logman.exe") stop "turing-screen-fps" -ets *> $null
# An open settings window holds its file too: ask it to close.
Get-Process -Name "turing-screen-settings" -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -eq $Gui } |
    ForEach-Object {
        $_.CloseMainWindow() | Out-Null
        if (-not $_.WaitForExit(5000)) { $_.Kill(); $_.WaitForExit(5000) | Out-Null }
    }

if ($Uninstall) {
    if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
        Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
        Write-Host "Removed the scheduled task '$TaskName'."
    }
    if (Test-Path $Marker) {
        if (Set-VendorTask $true) {
            Write-Host "Turing System Monitor starts at sign-in again (task '$VendorTask' enabled)."
        } else {
            Write-Warning ("Turing System Monitor's sign-in task is still disabled. To enable it, " +
                "run as administrator: schtasks /Change /TN `"$VendorTask`" /ENABLE")
        }
    }
    if (Test-Path $Shortcut) {
        Remove-Item -Force $Shortcut
        Write-Host "Removed 'Turing Screen Settings' from the Start menu."
    }
    if (Test-Path $Dir) {
        Remove-Item -Recurse -Force $Dir
        Write-Host "Removed $Dir."
    }
    return
}

$build = Join-Path $PSScriptRoot "..\target\release"
$Files = "turing-screen-bg.exe", "turing-screen-settings.exe", "turing-screen-replug.exe"
foreach ($file in $Files) {
    if (-not (Test-Path (Join-Path $build $file))) {
        throw "$(Join-Path $build $file) not found; build it first with: cargo build --release"
    }
}
New-Item -ItemType Directory -Force -Path $Dir | Out-Null
foreach ($file in $Files) {
    # A stopped process can hold its file for a moment.
    for ($try = 1; ; $try++) {
        try {
            Copy-Item -Path (Join-Path $build $file) -Destination (Join-Path $Dir $file) -Force
            break
        } catch {
            if ($try -ge 10) { throw }
            Start-Sleep -Milliseconds 500
        }
    }
}
Write-Host "Copied the dashboard, the settings window and the replug helper to $Dir."

$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut($Shortcut)
$link.TargetPath = $Gui
$link.WorkingDirectory = $Dir
$link.Description = "Designs, themes, brightness and tools for the Turing Smart Screen dashboard"
$link.Save()
Write-Host "Added 'Turing Screen Settings' to the Start menu."

$action = if ($Arguments) {
    New-ScheduledTaskAction -Execute $Exe -Argument $Arguments -WorkingDirectory $Dir
} else {
    New-ScheduledTaskAction -Execute $Exe -WorkingDirectory $Dir
}
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $User
$principal = New-ScheduledTaskPrincipal -UserId $User -LogonType Interactive -RunLevel Limited
# No time limit (by default a task is stopped after 3 days), and one dashboard at a time.
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew `
    -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Principal $principal `
    -Settings $settings -Force `
    -Description "Turing Smart Screen dashboard (turing-screen-bg.exe), started at sign-in." | Out-Null
Write-Host "Registered the scheduled task '$TaskName': it starts the dashboard when $User signs in."

# Turing System Monitor's sign-in task would take the screen's COM port.
$vendor = Get-ScheduledTask -TaskName $VendorTask -ErrorAction SilentlyContinue
if ($vendor -and $vendor.State -ne "Disabled") {
    if (Set-VendorTask $false) {
        New-Item -ItemType File -Force -Path $Marker | Out-Null
        Write-Host "Disabled Turing System Monitor's sign-in task ('$VendorTask')."
    } else {
        Write-Warning ("Turing System Monitor's sign-in task is still enabled and may take the " +
            "screen's COM port. To disable it, run as administrator: " +
            "schtasks /Change /TN `"$VendorTask`" /DISABLE")
    }
}

Start-ScheduledTask -TaskName $TaskName
Write-Host "Started the dashboard. Its log: $(Join-Path $Dir 'turing-screen-bg.log')"
