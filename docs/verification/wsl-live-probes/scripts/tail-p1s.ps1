# Runner main, P1 survivor cleanup (DPES-1462). The launcher exits only after the child logs started, so the child
# is running when its launcher exits. The cleanup branch runs only if the child is still alive at 20 s.
# Keepalive and metadata match the P1 runner.

function Invoke-ProbeP1Survivor {
    $uuid = [guid]::NewGuid().ToString('N')
    $childLinux = '/var/tmp/mcao-wsl-probe/wsl-probe-child.mjs'
    $remoteLog = "/var/tmp/mcao-wsl-probe/wsl-p1s-$uuid.jsonl"
    $linuxPid = $null
    $result = [ordered]@{
        launcher_exit_code = $null; launcher_stdout = $null; linux_pid = $null; started_at_poll = $null
        distro_running_at_20s = $null; alive_at_20s = $null; log_events = @(); error = $null; cleanup = $null
    }
    try {
        $copy = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/sh', '-c', "mkdir -p /var/tmp/mcao-wsl-probe && cat > $childLinux") -StdinBytes ([System.IO.File]::ReadAllBytes($ChildScript))
        if ($copy.exit_code -ne 0) { throw "child copy exited $($copy.exit_code)" }

        $launchScript = 'setsid node {0} --log {1} </dev/null >/dev/null 2>&1 & p=$!; i=0; while [ ! -s {1} ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i+1)); done; if kill -0 $p 2>/dev/null; then echo alive_at_launcher_exit=1; else echo alive_at_launcher_exit=0; fi' -f $childLinux, $remoteLog
        $launch = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/sh', '-c', $launchScript)
        $result.launcher_exit_code = $launch.exit_code
        $result.launcher_stdout = (Get-TextFromBytes $launch.stdout).Trim()
        if ($launch.exit_code -ne 0) { throw "launch exited $($launch.exit_code)" }

        for ($i = 1; $i -le 15 -and $null -eq $linuxPid; $i++) {
            Start-Sleep -Seconds 1
            $poll = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/cat', $remoteLog)
            if ($poll.exit_code -ne 0) { continue }
            $events = @((Get-TextFromBytes $poll.stdout) -split "`n" | Where-Object { $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json })
            $started = $events | Where-Object { $_.event -eq 'started' } | Select-Object -First 1
            if ($started) { $linuxPid = [int]$started.pid; $result.started_at_poll = $i }
        }
        if ($null -eq $linuxPid) { throw 'child did not log started within 15 s' }
        $result.linux_pid = $linuxPid

        Start-Sleep -Seconds 20
        $running = Test-DistroRunning $Distro
        $result.distro_running_at_20s = $running
        $result.alive_at_20s = $running -and (Test-ChildPidAlive $Distro $linuxPid)

        $log = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/cat', $remoteLog)
        $result.log_events = @((Get-TextFromBytes $log.stdout) -split "`n" | Where-Object { $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json })
    }
    catch { $result.error = $_.Exception.Message }
    finally {
        $cleanup = [ordered]@{ attempted = $false; exit_code = $null; verified_gone = $null }
        if ($null -ne $linuxPid -and (Test-DistroRunning $Distro) -and (Test-ChildPidAlive $Distro $linuxPid)) {
            $cleanup.attempted = $true
            $kill = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/kill', '-9', [string]$linuxPid)
            $cleanup.exit_code = $kill.exit_code
            $cleanup.verified_gone = Wait-DistroPidGone $Distro $linuxPid
        }
        $null = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/sh', '-c', 'rm -rf /var/tmp/mcao-wsl-probe')
        $result.cleanup = $cleanup
    }
    $result
}

if ($Distro -ne 'mcao-probe-noble') { throw "refusing: this runner only targets the disposable probe distro" }
$runnerStarted = [DateTime]::UtcNow.ToString('o')
$wslVersion = Invoke-WslCapture @('--version')
$nodeVersion = Invoke-WslCapture @('--distribution', $Distro, '--exec', 'node', '--version')
$kernel = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/uname', '-r')
$metadata = [ordered]@{
    timestamp_utc       = $runnerStarted
    windows_version     = [Environment]::OSVersion.VersionString
    powershell_version  = $PSVersionTable.PSVersion.ToString()
    wsl_version_output  = (Get-TextFromBytes $wslVersion.stdout).Trim()
    distro              = $Distro
    distro_kernel       = (Get-TextFromBytes $kernel.stdout).Trim()
    node_version        = (Get-TextFromBytes $nodeVersion.stdout).Trim()
    av_note             = Get-AvNote
    probe_script_sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $PSScriptRoot 'probe-wsl-adapter.ps1')).Hash.ToLower()
    child_script_sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $ChildScript).Hash.ToLower()
}

$keep = [System.Diagnostics.Process]::Start((New-WslStartInfo @('--distribution', $Distro, '--exec', '/bin/sleep', '900')))
$survivorRuns = New-Object System.Collections.ArrayList
try {
    for ($i = 0; $i -lt 30 -and -not (Test-DistroRunning $Distro); $i++) { Start-Sleep -Seconds 1 }
    if (-not (Test-DistroRunning $Distro)) { throw 'keepalive did not bring the distro to Running' }
    for ($run = 1; $run -le 3; $run++) {
        $survivorResult = Invoke-ProbeP1Survivor
        [void]$survivorRuns.Add([ordered]@{ run = $run; result = $survivorResult })
    }
}
finally {
    if (-not $keep.HasExited) { Stop-Process -Id $keep.Id -Force -ErrorAction SilentlyContinue }
    $null = Invoke-WslCapture @('--terminate', $Distro)
}

$runningAfter = Test-DistroRunning $Distro
$artifact = [ordered]@{
    metadata = $metadata
    probes   = [ordered]@{
        P1_survivor_cleanup = [ordered]@{
            case                     = 'child started by setsid under a shell that waits until the child logs started, records whether the child is alive, then exits. Host checks alive at 20 s. Cleanup runs kill -9 and verifies.'
            keepalive                = 'wsl --exec /bin/sleep 900, held open for the whole run, then wsl --terminate'
            distro_running_after_end = $runningAfter
            runs                     = $survivorRuns
        }
    }
}
$json = $artifact | ConvertTo-Json -Depth 12
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $OutputPath) | Out-Null
[System.IO.File]::WriteAllText($OutputPath, $json + "`n", (New-Object System.Text.UTF8Encoding($false)))
Write-Output "wrote $OutputPath"
