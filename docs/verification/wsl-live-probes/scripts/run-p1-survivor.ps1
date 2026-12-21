# WSL2 live probes P1-P7. Writes raw measurements to docs/verification/wsl-adapter-probe.json.
param(
    [Parameter(Mandatory = $true)][string]$Distro,
    [string]$OutputPath,
    [ValidateRange(1, 1000)][int]$ColdSamples = 10,
    [ValidateRange(0, 3600)][int]$IdleWaitSeconds = 70
)

$ErrorActionPreference = 'Stop'

$WslExe = Join-Path $env:SystemRoot 'System32\wsl.exe'
$ChildScript = Join-Path $PSScriptRoot 'wsl-probe-child.mjs'
if (-not (Test-Path -LiteralPath $WslExe)) { throw "wsl.exe not found at $WslExe" }
if (-not (Test-Path -LiteralPath $ChildScript)) { throw "missing $ChildScript" }
if (-not $OutputPath) {
    $OutputPath = Join-Path $PSScriptRoot '..\..\..\docs\verification\wsl-adapter-probe.json'
}
$OutputPath = [System.IO.Path]::GetFullPath($OutputPath)

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using Microsoft.Win32.SafeHandles;

public static class WslConsoleProbe
{
    [StructLayout(LayoutKind.Sequential)]
    public struct SECURITY_ATTRIBUTES
    {
        public int nLength;
        public IntPtr lpSecurityDescriptor;
        public bool bInheritHandle;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct STARTUPINFO
    {
        public int cb;
        public string lpReserved;
        public string lpDesktop;
        public string lpTitle;
        public int dwX;
        public int dwY;
        public int dwXSize;
        public int dwYSize;
        public int dwXCountChars;
        public int dwYCountChars;
        public int dwFillAttribute;
        public int dwFlags;
        public short wShowWindow;
        public short cbReserved2;
        public IntPtr lpReserved2;
        public IntPtr hStdInput;
        public IntPtr hStdOutput;
        public IntPtr hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct PROCESS_INFORMATION
    {
        public IntPtr hProcess;
        public IntPtr hThread;
        public int dwProcessId;
        public int dwThreadId;
    }

    public sealed class Result
    {
        public bool SpawnOk;
        public int Win32Error;
        public uint ExitCode;
        public bool TimedOut;
        public bool StdoutComplete;
        public bool StderrComplete;
        public byte[] Stdout;
        public int StderrBytes;
    }

    const uint PROCESS_WAIT_MS = 120000;

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CreatePipe(out IntPtr read, out IntPtr write, ref SECURITY_ATTRIBUTES sa, int size);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool SetHandleInformation(IntPtr handle, int mask, int flags);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CreateProcessW(string app, StringBuilder cmd, IntPtr procAttrs, IntPtr threadAttrs,
        bool inherit, uint flags, IntPtr env, string dir, ref STARTUPINFO si, out PROCESS_INFORMATION pi);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern uint WaitForSingleObject(IntPtr handle, uint ms);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool GetExitCodeProcess(IntPtr handle, out uint code);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CloseHandle(IntPtr handle);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool TerminateProcess(IntPtr handle, uint code);

    public static Result Run(string app, string cmdLine, uint flags, byte[] input)
    {
        var sa = new SECURITY_ATTRIBUTES();
        sa.nLength = Marshal.SizeOf(typeof(SECURITY_ATTRIBUTES));
        sa.bInheritHandle = true;

        IntPtr inRead, inWrite, outRead, outWrite, errRead, errWrite;
        if (!CreatePipe(out inRead, out inWrite, ref sa, 0)) throw new Win32Exception(Marshal.GetLastWin32Error());
        if (!CreatePipe(out outRead, out outWrite, ref sa, 0)) throw new Win32Exception(Marshal.GetLastWin32Error());
        if (!CreatePipe(out errRead, out errWrite, ref sa, 0)) throw new Win32Exception(Marshal.GetLastWin32Error());
        SetHandleInformation(inWrite, 1, 0);
        SetHandleInformation(outRead, 1, 0);
        SetHandleInformation(errRead, 1, 0);

        var si = new STARTUPINFO();
        si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
        si.dwFlags = 0x100;
        si.hStdInput = inRead;
        si.hStdOutput = outWrite;
        si.hStdError = errWrite;

        PROCESS_INFORMATION pi;
        bool ok = CreateProcessW(app, new StringBuilder(cmdLine), IntPtr.Zero, IntPtr.Zero, true, flags,
            IntPtr.Zero, null, ref si, out pi);
        int error = Marshal.GetLastWin32Error();
        CloseHandle(inRead);
        CloseHandle(outWrite);
        CloseHandle(errWrite);

        var r = new Result();
        r.SpawnOk = ok;
        r.Win32Error = error;
        if (!ok)
        {
            CloseHandle(inWrite);
            CloseHandle(outRead);
            CloseHandle(errRead);
            return r;
        }

        var outMs = new MemoryStream();
        var errMs = new MemoryStream();
        var outFs = new FileStream(new SafeFileHandle(outRead, true), FileAccess.Read, 4096, false);
        var errFs = new FileStream(new SafeFileHandle(errRead, true), FileAccess.Read, 4096, false);
        var tOut = new Thread(() => outFs.CopyTo(outMs)) { IsBackground = true };
        var tErr = new Thread(() => errFs.CopyTo(errMs)) { IsBackground = true };
        tOut.Start();
        tErr.Start();

        var stdin = new FileStream(new SafeFileHandle(inWrite, true), FileAccess.Write, 4096, false);
        if (input != null) stdin.Write(input, 0, input.Length);
        stdin.Close();

        r.TimedOut = WaitForSingleObject(pi.hProcess, PROCESS_WAIT_MS) == 0x102;
        if (r.TimedOut) TerminateProcess(pi.hProcess, 1);
        WaitForSingleObject(pi.hProcess, 10000);
        uint code;
        GetExitCodeProcess(pi.hProcess, out code);
        r.ExitCode = code;
        r.StdoutComplete = tOut.Join(30000);
        r.StderrComplete = tErr.Join(30000);
        r.Stdout = outMs.ToArray();
        r.StderrBytes = (int)errMs.Length;
        if (r.StdoutComplete) outFs.Close();
        if (r.StderrComplete) errFs.Close();
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        return r;
    }
}
'@

function ConvertTo-WinArg([string]$Arg) {
    if ($Arg.Length -gt 0 -and $Arg -notmatch '[\s"]') { return $Arg }
    $sb = New-Object System.Text.StringBuilder
    [void]$sb.Append([char]'"')
    $slashes = 0
    foreach ($c in $Arg.ToCharArray()) {
        if ($c -eq [char]'\') { $slashes++; continue }
        if ($c -eq [char]'"') { [void]$sb.Append([char]'\', $slashes * 2 + 1) } else { [void]$sb.Append([char]'\', $slashes) }
        [void]$sb.Append($c)
        $slashes = 0
    }
    [void]$sb.Append([char]'\', $slashes * 2)
    [void]$sb.Append([char]'"')
    $sb.ToString()
}

function Join-WinArgs([string[]]$ArgList) {
    ($ArgList | ForEach-Object { ConvertTo-WinArg $_ }) -join ' '
}

function New-WslStartInfo([string[]]$ArgList) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $WslExe
    $psi.Arguments = Join-WinArgs $ArgList
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi
}

function Invoke-WslCapture([string[]]$ArgList, [byte[]]$StdinBytes, [hashtable]$ChildEnv) {
    $psi = New-WslStartInfo $ArgList
    if ($ChildEnv) {
        foreach ($k in $ChildEnv.Keys) {
            if ($null -eq $ChildEnv[$k]) { [void]$psi.EnvironmentVariables.Remove($k) } else { $psi.EnvironmentVariables[$k] = $ChildEnv[$k] }
        }
    }
    $p = [System.Diagnostics.Process]::Start($psi)
    $outMs = New-Object System.IO.MemoryStream
    $errMs = New-Object System.IO.MemoryStream
    # Drain stdout and stderr before writing stdin, so a large stdin write cannot deadlock on full pipes.
    $outTask = $p.StandardOutput.BaseStream.CopyToAsync($outMs)
    $errTask = $p.StandardError.BaseStream.CopyToAsync($errMs)
    if ($StdinBytes) { $p.StandardInput.BaseStream.Write($StdinBytes, 0, $StdinBytes.Length) }
    $p.StandardInput.Close()
    $p.WaitForExit()
    $outTask.Wait()
    $errTask.Wait()
    $result = @{ exit_code = $p.ExitCode; stdout = $outMs.ToArray(); stderr = $errMs.ToArray() }
    $p.Close()
    $result
}

function Get-BytesEncoding([byte[]]$Bytes) {
    if ($null -eq $Bytes -or $Bytes.Length -eq 0) { return 'empty' }
    $oddNul = $false
    $evenNul = $false
    for ($i = 0; $i -lt [Math]::Min(64, $Bytes.Length); $i++) {
        if ($Bytes[$i] -eq 0) { if ($i % 2) { $oddNul = $true } else { $evenNul = $true } }
    }
    if ($oddNul -and -not $evenNul) { 'utf-16le' } else { 'utf-8' }
}

function Get-TextFromBytes([byte[]]$Bytes) {
    if ($null -eq $Bytes -or $Bytes.Length -eq 0) { return '' }
    if ((Get-BytesEncoding $Bytes) -eq 'utf-16le') { return [System.Text.Encoding]::Unicode.GetString($Bytes) }
    [System.Text.Encoding]::UTF8.GetString($Bytes)
}

function Get-HexPrefix([byte[]]$Bytes) {
    if ($null -eq $Bytes -or $Bytes.Length -eq 0) { return '' }
    [BitConverter]::ToString($Bytes, 0, [Math]::Min(64, $Bytes.Length))
}

function Get-Sha256Hex([byte[]]$Bytes) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try { [BitConverter]::ToString($sha.ComputeHash($Bytes)).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
}

function Get-ByteCount([byte[]]$Bytes, [byte]$Value) {
    $n = 0
    foreach ($b in $Bytes) { if ($b -eq $Value) { $n++ } }
    $n
}

function Get-CrlfCount([byte[]]$Bytes) {
    $n = 0
    for ($i = 1; $i -lt $Bytes.Length; $i++) {
        if ($Bytes[$i - 1] -eq 13 -and $Bytes[$i] -eq 10) { $n++ }
    }
    $n
}

function Get-UnixMs { [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() }

function Get-NearestRank([double[]]$Values, [double]$Pct) {
    $sorted = @($Values | Sort-Object)
    $rank = [int][Math]::Ceiling($Pct / 100 * $sorted.Count)
    $index = [Math]::Max($rank, 1) - 1
    $sorted[$index]
}

function Measure-WslExec([string[]]$ArgList) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $r = Invoke-WslCapture $ArgList
    $sw.Stop()
    @{ ms = [Math]::Round($sw.Elapsed.TotalMilliseconds, 1); exit_code = $r.exit_code }
}

function New-SeriesResult($Samples) {
    $ms = @($Samples | ForEach-Object { $_.ms })
    [ordered]@{
        samples_ms = $ms
        exit_codes = @($Samples | ForEach-Object { $_.exit_code })
        p50_ms     = Get-NearestRank $ms 50
        p95_ms     = Get-NearestRank $ms 95
        max_ms     = Get-NearestRank $ms 100
    }
}

function Test-DistroRunning([string]$Distro) {
    $text = (Get-TextFromBytes (Invoke-WslCapture @('--list', '--running', '--quiet')).stdout) -replace "`0", ''
    [bool]($text -split "`r?`n" | Where-Object { $_.Trim() -eq $Distro })
}

function Test-ChildPidAlive([string]$Distro, [int]$LinuxPid) {
    $check = "tr '\0' ' ' < /proc/$LinuxPid/cmdline 2>/dev/null | grep -q wsl-probe-child.mjs"
    (Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/sh', '-c', $check)).exit_code -eq 0
}

function Wait-DistroPidGone([string]$Distro, [int]$LinuxPid) {
    for ($i = 0; $i -lt 5; $i++) {
        if (-not (Test-ChildPidAlive $Distro $LinuxPid)) { return $true }
        Start-Sleep -Seconds 1
    }
    $false
}

function Invoke-ProbeP1 {
    $uuid = [guid]::NewGuid().ToString('N')
    # /tmp is cleared by the distro's tmpfiles rule on every start, so P1 scratch lives in /var/tmp.
    $childLinux = '/var/tmp/mcao-wsl-probe/wsl-probe-child.mjs'
    $remoteLog = "/var/tmp/mcao-wsl-probe/wsl-p1-$uuid.jsonl"
    $proc = $null
    $linuxPid = $null
    $result = [ordered]@{
        linux_pid = $null; kill_ts_ms = $null; stdin_end_ts_ms = $null; eof_latency_ms = $null
        alive_at_30s = $null; distro_running_at_30s = $null; vm_clock_offset_ms = $null; log_events = @(); cleanup = $null
    }
    try {
        $copy = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/sh', '-c', "mkdir -p /var/tmp/mcao-wsl-probe && cat > $childLinux") -StdinBytes ([System.IO.File]::ReadAllBytes($ChildScript))
        if ($copy.exit_code -ne 0) { throw "child copy exited $($copy.exit_code)" }

        $psi = New-WslStartInfo @('--distribution', $Distro, '--exec', 'node', $childLinux, '--log', $remoteLog)
        $proc = [System.Diagnostics.Process]::Start($psi)
        $proc.BeginErrorReadLine()
        $firstLine = $proc.StandardOutput.ReadLineAsync()
        if (-not $firstLine.Wait(30000)) { throw 'no pid line within 30 s' }
        $linuxPid = [int]($firstLine.Result | ConvertFrom-Json).pid
        $result.linux_pid = $linuxPid

        $hostBefore = Get-UnixMs
        $vmNow = [long](Get-TextFromBytes (Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/date', '+%s%3N')).stdout).Trim()
        $hostAfter = Get-UnixMs
        $result.vm_clock_offset_ms = $vmNow - [long](($hostBefore + $hostAfter) / 2)
        $result.kill_ts_ms = Get-UnixMs
        Stop-Process -Id $proc.Id -Force
        Start-Sleep -Seconds 30
        $running = Test-DistroRunning $Distro
        $result.distro_running_at_30s = $running
        $result.alive_at_30s = $running -and (Test-ChildPidAlive $Distro $linuxPid)

        $log = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/cat', $remoteLog)
        $text = Get-TextFromBytes $log.stdout
        $result.log_read_exit_code = $log.exit_code
        $result.log_stdout_bytes = $log.stdout.Length
        $result.log_stderr_raw = Get-TextFromBytes $log.stderr
        $events = @($text -split "`n" | Where-Object { $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json })
        $result.log_events = $events
        $end = $events | Where-Object { $_.event -eq 'stdin_end' } | Select-Object -First 1
        if ($end) {
            $result.stdin_end_ts_ms = $end.ts_ms
            # VM clock differs from host clock; subtract the measured offset before comparing to kill time.
            $result.eof_latency_ms = $end.ts_ms - $result.vm_clock_offset_ms - $result.kill_ts_ms
        }
    }
    catch { $result.error = $_.Exception.Message }
    finally {
        if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
        $cleanup = [ordered]@{ attempted = $false; exit_code = $null; verified_gone = $true }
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

function Invoke-ProbeP2 {
    $cases = [ordered]@{
        exec_literal_args = @('-d', $Distro, '--exec', '/bin/echo', '$HOME', '*')
        double_dash_args  = @('-d', $Distro, '--', '/bin/echo', '$HOME', '*')
        exec_space_arg    = @('-d', $Distro, '--exec', '/bin/echo', '/home/test user/fm home')
        cd_exec           = @('-d', $Distro, '--cd', '/tmp', '--exec', '/bin/pwd')
    }
    $out = [ordered]@{}
    foreach ($name in $cases.Keys) {
        $r = Invoke-WslCapture ($cases[$name])
        $out[$name] = [ordered]@{
            exit_code  = $r.exit_code
            stdout_raw = Get-TextFromBytes $r.stdout
            stderr_raw = Get-TextFromBytes $r.stderr
        }
    }
    $out
}

function Invoke-ProbeP3 {
    $trueArgs = @('--distribution', $Distro, '--exec', '/bin/true')
    $nodeArgs = @('--distribution', $Distro, '--exec', 'node', '--version')
    $terminateThenTrue = New-Object System.Collections.ArrayList
    $terminateThenNode = New-Object System.Collections.ArrayList
    $idleTrue = New-Object System.Collections.ArrayList
    $idleNode = New-Object System.Collections.ArrayList
    for ($i = 0; $i -lt $ColdSamples; $i++) {
        $null = Invoke-WslCapture @('--terminate', $Distro)
        [void]$terminateThenTrue.Add((Measure-WslExec $trueArgs))
    }
    for ($i = 0; $i -lt $ColdSamples; $i++) {
        $null = Invoke-WslCapture @('--terminate', $Distro)
        [void]$terminateThenNode.Add((Measure-WslExec $nodeArgs))
    }
    # Each idle sample times /bin/true first, which wakes the VM; the node figure therefore runs on a warm VM.
    for ($i = 0; $i -lt $ColdSamples; $i++) {
        Start-Sleep -Seconds $IdleWaitSeconds
        [void]$idleTrue.Add((Measure-WslExec $trueArgs))
        [void]$idleNode.Add((Measure-WslExec $nodeArgs))
    }
    [ordered]@{
        cold_samples        = $ColdSamples
        idle_wait_seconds   = $IdleWaitSeconds
        terminate_then_true = New-SeriesResult $terminateThenTrue
        terminate_then_node = New-SeriesResult $terminateThenNode
        idle_true           = New-SeriesResult $idleTrue
        idle_node           = New-SeriesResult $idleNode
    }
}

function Invoke-ProbeP4 {
    $missing = Invoke-WslCapture @('--distribution', 'mcao-nonexistent-distro-probe-9999', '--exec', '/bin/true')
    $list = Invoke-WslCapture @('--list', '--quiet')
    [ordered]@{
        nonexistent_distro = [ordered]@{
            exit_code         = $missing.exit_code
            stdout_byte_len   = $missing.stdout.Length
            stderr_byte_len   = $missing.stderr.Length
            stderr_hex_prefix = Get-HexPrefix $missing.stderr
            encoding          = Get-BytesEncoding $missing.stderr
            stderr_raw        = Get-TextFromBytes $missing.stderr
            stdout_hex_prefix = Get-HexPrefix $missing.stdout
            stdout_encoding   = Get-BytesEncoding $missing.stdout
            stdout_raw        = Get-TextFromBytes $missing.stdout
        }
        list_quiet = [ordered]@{
            exit_code         = $list.exit_code
            stdout_byte_len   = $list.stdout.Length
            stdout_hex_prefix = Get-HexPrefix $list.stdout
        }
    }
}

function Invoke-ProbeP5 {
    $target = 1048576
    $sb = New-Object System.Text.StringBuilder $target
    $seq = 0
    while (($target - $sb.Length) -gt 200) {
        [void]$sb.Append('{"seq":').Append($seq).Append(',"payload":"alpha\nbeta gamma delta"}').Append("`n")
        $seq++
    }
    $head = '{"seq":' + $seq + ',"pad":"'
    $tail = '"}'
    $padLen = $target - $sb.Length - $head.Length - $tail.Length - 1
    [void]$sb.Append($head).Append([char]'x', $padLen).Append($tail).Append("`n")
    $bytes = [System.Text.Encoding]::ASCII.GetBytes($sb.ToString())

    $r = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/cat') -StdinBytes $bytes
    $stdout = $r.stdout
    $inHash = Get-Sha256Hex $bytes
    $outHash = Get-Sha256Hex $stdout
    [ordered]@{
        input_bytes       = $bytes.Length
        output_bytes      = $stdout.Length
        input_sha256      = $inHash
        output_sha256     = $outHash
        sha256_match      = ($inHash -eq $outHash)
        crlf_count_input  = Get-CrlfCount $bytes
        crlf_count_output = Get-CrlfCount $stdout
        lf_count_input    = Get-ByteCount $bytes 10
        lf_count_output   = Get-ByteCount $stdout 10
        exit_code         = $r.exit_code
    }
}

function Invoke-ProbeP6 {
    $appPath = Join-Path $env:SystemRoot 'System32\wsl.exe'
    $cmdLine = Join-WinArgs @($appPath, '--distribution', $Distro, '--exec', '/bin/cat')
    $payload = [System.Text.Encoding]::ASCII.GetBytes("ping`n")
    $flagSets = [ordered]@{ create_no_window = 0x08000000; detached_process = 0x00000008 }
    $out = [ordered]@{}
    foreach ($name in $flagSets.Keys) {
        $r = [WslConsoleProbe]::Run($appPath, $cmdLine, [uint32]$flagSets[$name], $payload)
        $out[$name] = [ordered]@{
            spawn_ok            = $r.SpawnOk
            win32_error         = $r.Win32Error
            round_trip_match    = ($r.SpawnOk -and ((Get-Sha256Hex $r.Stdout) -eq (Get-Sha256Hex $payload)))
            exit_code           = $(if ($r.SpawnOk) { $r.ExitCode } else { $null })
            timed_out           = $r.TimedOut
            stdout_raw          = Get-TextFromBytes $r.Stdout
            stdout_complete     = $r.StdoutComplete
            stderr_bytes        = $r.StderrBytes
            visual_console_note = 'pending_human_observation'
        }
    }
    $out
}

function Get-EnvPresence($Result) {
    $text = Get-TextFromBytes $Result.stdout
    [ordered]@{
        exit_code        = $Result.exit_code
        listed_present   = [regex]::IsMatch($text, '(?m)^MCAO_PROBE_LISTED=')
        unlisted_present = [regex]::IsMatch($text, '(?m)^MCAO_PROBE_UNLISTED=')
    }
}

function Invoke-ProbeP7 {
    $env:MCAO_PROBE_LISTED = 'listed_val'
    $env:MCAO_PROBE_UNLISTED = 'unlisted_val'
    try {
        $envArgs = @('--distribution', $Distro, '--exec', '/usr/bin/env')
        $listed = Invoke-WslCapture $envArgs -ChildEnv @{ WSLENV = 'MCAO_PROBE_LISTED' }
        $removed = Invoke-WslCapture $envArgs -ChildEnv @{ WSLENV = $null }
        [ordered]@{
            wslenv_listed  = Get-EnvPresence $listed
            wslenv_removed = Get-EnvPresence $removed
        }
    }
    finally {
        Remove-Item Env:MCAO_PROBE_LISTED, Env:MCAO_PROBE_UNLISTED -ErrorAction SilentlyContinue
    }
}

function Get-AvNote {
    try { "RealTimeProtectionEnabled=$((Get-MpComputerStatus -ErrorAction Stop).RealTimeProtectionEnabled)" }
    catch { 'unreadable' }
}

function Invoke-Probe([scriptblock]$Body) {
    try { & $Body }
    catch { [ordered]@{ error = $_.Exception.Message } }
}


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
