$ErrorActionPreference = "Stop"

$url = if ($env:AGENTBENCH_URL) { $env:AGENTBENCH_URL } else { "http://127.0.0.1:7420" }
$limit = if ($env:AGENTBENCH_CHECK_LIMIT) { [int]$env:AGENTBENCH_CHECK_LIMIT } else { 3 }

if (-not $env:AGENTBENCH_TOKEN) {
    [Console]::Error.WriteLine("set AGENTBENCH_TOKEN (and AGENTBENCH_URL if the server is not on $url)")
    exit 2
}

try {
    $body = Invoke-RestMethod -Uri "$url/api/autopilot" -Headers @{ Authorization = "Bearer $($env:AGENTBENCH_TOKEN)" } -TimeoutSec $limit
} catch {
    Write-Output "FAIL GET /api/autopilot did not answer"
    exit 1
}
if (-not $body.pressure) {
    Write-Output "FAIL /api/autopilot has no pressure block"
    exit 1
}

$p = $body.pressure
Write-Output "state $($p.state), effective cap $($p.effective_cap) of $($p.configured_cap)"

$holding = @()
foreach ($m in @($p.measures)) {
    $ten = if ($null -eq $m.ten) { "no reading" } else { $m.ten }
    $sixty = if ($null -eq $m.sixty) { "no reading" } else { $m.sixty }
    $note = if ($m.note) { " ($($m.note))" } else { "" }
    Write-Output "$($m.measure): 10 s $ten, 60 s $sixty, line $($m.line)$note"
    if ($null -ne $m.ten -and $null -ne $m.sixty -and $m.ten -ge $m.line -and $m.sixty -ge $m.line) {
        $holding += $m.measure
    }
}

if ($p.enabled -ne $true) {
    Write-Output "OK: the pressure watch is off, nothing can block starts"
    exit 0
}

if ($holding.Count -gt 0) {
    Write-Output "OK: $($holding -join ', ') at or above its line on both averages, so the graded cap ($($p.effective_cap) of $($p.configured_cap)) is expected"
    exit 0
}

if ($p.effective_cap -eq $p.configured_cap -and $p.state -eq "ok") {
    Write-Output "OK: every measure is under its line and the cap is the full $($p.configured_cap)"
    exit 0
}

Write-Output "FAIL: every measure is under its line but the cap is $($p.effective_cap) of $($p.configured_cap) (state $($p.state))."
Write-Output "If pressure only just eased this is the five minute cooldown: run it again in six minutes before rolling back."
Write-Output $p.reason
exit 1
