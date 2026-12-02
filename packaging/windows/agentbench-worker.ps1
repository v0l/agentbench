param(
    [string]$Exe = "$env:ProgramFiles\agentbench\agentbench-server.exe",
    [string]$LinkFile = "$env:APPDATA\agentbench\primary-link",
    [switch]$Remove
)

$name = "agentbench-worker"
if ($Remove) {
    Stop-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $name -Confirm:$false
    return
}

$action = New-ScheduledTaskAction -Execute $Exe -Argument "worker --primary-file `"$LinkFile`""
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
Register-ScheduledTask -TaskName $name -Action $action -Trigger $trigger -Settings $settings -Force | Out-Null
Start-ScheduledTask -TaskName $name
