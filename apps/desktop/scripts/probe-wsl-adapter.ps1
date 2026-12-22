# WSL2 live probes P1-P7. Writes raw measurements to docs/verification/wsl-adapter-probe.json.
param(
    [Parameter(Mandatory = $true)][string]$Distro,
    [string]$OutputPath,
    [ValidateSet('P1', 'P2', 'P3', 'P4', 'P5', 'P6', 'P7')][string[]]$Probe = @('P1', 'P2', 'P3', 'P4', 'P5', 'P6', 'P7'),
    [ValidateSet('create_no_window', 'create_new_console', 'detached_process')][string[]]$P6Cases = @('create_no_window', 'detached_process'),
    [switch]$HoldVm,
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
        public System.Collections.Generic.List<Win> Windows = new System.Collections.Generic.List<Win>();
    }

    public sealed class Win
    {
        public long Hwnd;
        public int Pid;
        public string Process;
        public string Class;
        public string Title;
        public bool TaskbarEligible;
        public long FirstSeenMs;
        public long LastSeenMs;
    }

    delegate bool EnumProc(IntPtr h, IntPtr l);

    [DllImport("user32.dll")]
    static extern bool EnumWindows(EnumProc p, IntPtr l);

    [DllImport("user32.dll")]
    static extern bool IsWindowVisible(IntPtr h);

    [DllImport("user32.dll")]
    static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);

    [DllImport("user32.dll")]
    static extern IntPtr GetWindow(IntPtr h, uint cmd);

    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")]
    static extern IntPtr GetWindowLongPtr(IntPtr h, int idx);

    [DllImport("dwmapi.dll")]
    static extern int DwmGetWindowAttribute(IntPtr h, int attr, out int val, int size);

    // Visible top-level windows. A taskbar button needs: visible, not DWM-cloaked, no owner, and either
    // no WS_EX_TOOLWINDOW or WS_EX_APPWINDOW. This is the shell's documented rule, not a read of the taskbar.
    static System.Collections.Generic.List<Win> Snapshot()
    {
        var list = new System.Collections.Generic.List<Win>();
        EnumWindows((h, l) =>
        {
            if (!IsWindowVisible(h)) return true;
            uint pid;
            GetWindowThreadProcessId(h, out pid);
            var cls = new StringBuilder(256);
            var title = new StringBuilder(256);
            GetClassNameW(h, cls, cls.Capacity);
            GetWindowTextW(h, title, title.Capacity);
            long ex = GetWindowLongPtr(h, -20).ToInt64();
            int cloaked;
            DwmGetWindowAttribute(h, 14, out cloaked, 4);
            bool owned = GetWindow(h, 4) != IntPtr.Zero;
            var w = new Win();
            w.Hwnd = h.ToInt64();
            w.Pid = (int)pid;
            w.Class = cls.ToString();
            w.Title = title.ToString();
            w.TaskbarEligible = cloaked == 0 && !owned && ((ex & 0x80) == 0 || (ex & 0x40000) != 0);
            list.Add(w);
            return true;
        }, IntPtr.Zero);
        return list;
    }

    public static Result RunWatched(string app, string cmdLine, uint flags, byte[] input, int pollMs, int graceMs)
    {
        var seen = new System.Collections.Generic.Dictionary<long, Win>();
        var baseline = new System.Collections.Generic.HashSet<long>();
        foreach (var w in Snapshot()) baseline.Add(w.Hwnd);
        Result res = null;
        var t = new Thread(() => { res = Run(app, cmdLine, flags, input); });
        var sw = System.Diagnostics.Stopwatch.StartNew();
        t.Start();
        long doneAt = -1;
        while (true)
        {
            long now = sw.ElapsedMilliseconds;
            foreach (var w in Snapshot())
            {
                if (baseline.Contains(w.Hwnd)) continue;
                Win prev;
                if (seen.TryGetValue(w.Hwnd, out prev)) { prev.LastSeenMs = now; continue; }
                try { w.Process = System.Diagnostics.Process.GetProcessById(w.Pid).ProcessName; } catch (Exception) { w.Process = null; }
                w.FirstSeenMs = now;
                w.LastSeenMs = now;
                seen[w.Hwnd] = w;
            }
            if (!t.IsAlive && doneAt < 0) doneAt = now;
            if (doneAt >= 0 && now - doneAt >= graceMs) break;
            Thread.Sleep(pollMs);
        }
        t.Join();
        res.Windows.AddRange(seen.Values);
        return res;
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

# Reads /proc/<pid> inside the distro. Execs into a stopped distro start it, so call only when it is Running.
# alive needs the entry present, a state other than Z or X, and the child's command line. gone is only "/proc/<pid> absent".
# The grep pattern is a bracket class so this script's own sh -c command line cannot match it. A fresh VM reuses small pids, and the check can land on its own shell.
function Get-ChildProcState([string]$Distro, [int]$LinuxPid) {
    $script = 'd=/proc/__PID__; if [ ! -e $d ]; then echo absent; exit 0; fi; s=$(grep ''^State:'' $d/status | cut -f2 | cut -c1); if tr ''\0'' '' '' < $d/cmdline | grep -q ''wsl-probe-child[.]mjs''; then echo $s match; else echo $s nomatch; fi'.Replace('__PID__', [string]$LinuxPid)
    $r = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/sh', '-c', $script)
    $raw = (Get-TextFromBytes $r.stdout).Trim()
    $parts = @($raw -split '\s+' | Where-Object { $_ })
    $exists = $r.exit_code -eq 0 -and $parts.Count -gt 0 -and $parts[0] -ne 'absent'
    [ordered]@{
        raw           = $raw
        exit_code     = $r.exit_code
        proc_exists   = $exists
        state         = $(if ($exists -and $parts.Count -ge 1) { $parts[0] } else { $null })
        cmdline_match = $(if ($exists -and $parts.Count -ge 2) { $parts[1] -eq 'match' } else { $null })
        alive         = ($exists -and $parts.Count -ge 2 -and $parts[0] -notin @('Z', 'X') -and $parts[1] -eq 'match')
        gone          = ($r.exit_code -eq 0 -and $raw -eq 'absent')
    }
}

function Wait-DistroPidGone([string]$Distro, [int]$LinuxPid) {
    for ($i = 0; $i -lt 5; $i++) {
        if ((Get-ChildProcState $Distro $LinuxPid).gone) { return $true }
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
        alive_before_stop = $null; alive_at_30s = $null; child_state_at_30s = $null; distro_running_at_30s = $null
        vm_held = [bool]$HoldVm; vm_clock_offset_ms = $null; log_events = @(); cleanup = $null
    }
    $holder = $null
    try {
        if ($HoldVm) {
            $holder = [System.Diagnostics.Process]::Start((New-WslStartInfo @('--distribution', $Distro, '--exec', '/bin/sleep', '900')))
        }
        $copy = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/sh', '-c', "mkdir -p /var/tmp/mcao-wsl-probe && cat > $childLinux") -StdinBytes ([System.IO.File]::ReadAllBytes($ChildScript))
        if ($copy.exit_code -ne 0) { throw "child copy exited $($copy.exit_code)" }

        $psi = New-WslStartInfo @('--distribution', $Distro, '--exec', 'node', $childLinux, '--log', $remoteLog)
        $proc = [System.Diagnostics.Process]::Start($psi)
        $proc.BeginErrorReadLine()
        $firstLine = $proc.StandardOutput.ReadLineAsync()
        if (-not $firstLine.Wait(30000)) { throw 'no pid line within 30 s' }
        $linuxPid = [int]($firstLine.Result | ConvertFrom-Json).pid
        $result.linux_pid = $linuxPid
        $result.alive_before_stop = (Get-ChildProcState $Distro $linuxPid).alive

        $hostBefore = Get-UnixMs
        $vmNow = [long](Get-TextFromBytes (Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/date', '+%s%3N')).stdout).Trim()
        $hostAfter = Get-UnixMs
        $result.vm_clock_offset_ms = $vmNow - [long](($hostBefore + $hostAfter) / 2)
        $result.kill_ts_ms = Get-UnixMs
        Stop-Process -Id $proc.Id -Force
        Start-Sleep -Seconds 30
        $running = Test-DistroRunning $Distro
        $result.distro_running_at_30s = $running
        if ($running) {
            $state = Get-ChildProcState $Distro $linuxPid
            $result.child_state_at_30s = $state
            $result.alive_at_30s = $state.alive
        }
        else { $result.alive_at_30s = $false }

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
        # verified_gone is null (not measured) unless cleanup ran; true only when /proc/<pid> no longer exists.
        $cleanup = [ordered]@{ attempted = $false; exit_code = $null; verified_gone = $null; verified_gone_basis = 'not_measured_cleanup_did_not_run' }
        if ($null -ne $linuxPid -and (Test-DistroRunning $Distro) -and (Get-ChildProcState $Distro $linuxPid).alive) {
            $cleanup.attempted = $true
            $kill = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/kill', '-9', [string]$linuxPid)
            $cleanup.exit_code = $kill.exit_code
            $cleanup.verified_gone = Wait-DistroPidGone $Distro $linuxPid
            $cleanup.verified_gone_basis = 'proc_pid_absent'
        }
        $null = Invoke-WslCapture @('--distribution', $Distro, '--exec', '/bin/sh', '-c', 'rm -rf /var/tmp/mcao-wsl-probe')
        if ($holder -and -not $holder.HasExited) { Stop-Process -Id $holder.Id -Force -ErrorAction SilentlyContinue }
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
    # create_new_console is a positive control: it proves the window watcher can see a console that does appear.
    $flagSets = [ordered]@{ create_no_window = 0x08000000; create_new_console = 0x00000010; detached_process = 0x00000008 }
    $out = [ordered]@{}
    foreach ($name in $flagSets.Keys) {
        if ($P6Cases -notcontains $name) { continue }
        $r = [WslConsoleProbe]::RunWatched($appPath, $cmdLine, [uint32]$flagSets[$name], $payload, 15, 1500)
        $out[$name] = [ordered]@{
            spawn_ok            = $r.SpawnOk
            win32_error         = $r.Win32Error
            round_trip_match    = ($r.SpawnOk -and ((Get-Sha256Hex $r.Stdout) -eq (Get-Sha256Hex $payload)))
            exit_code           = $(if ($r.SpawnOk) { $r.ExitCode } else { $null })
            timed_out           = $r.TimedOut
            stdout_raw          = Get-TextFromBytes $r.Stdout
            stdout_complete     = $r.StdoutComplete
            stderr_bytes        = $r.StderrBytes
            visual_console_note = 'automated_window_enumeration_no_human_observer'
            window_observation  = [ordered]@{
                method                 = 'EnumWindows polling, 15 ms, 1500 ms after the child exits; windows present before launch excluded'
                new_visible_windows    = @($r.Windows | ForEach-Object {
                        [ordered]@{ hwnd = $_.Hwnd; pid = $_.Pid; process = $_.Process; class = $_.Class; title = $_.Title
                            taskbar_eligible = $_.TaskbarEligible; first_seen_ms = $_.FirstSeenMs; last_seen_ms = $_.LastSeenMs }
                    })
                new_taskbar_eligible   = @($r.Windows | Where-Object { $_.TaskbarEligible }).Count
            }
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

$wslVersion = Invoke-WslCapture @('--version')
$nodeVersion = Invoke-WslCapture @('--distribution', $Distro, '--exec', 'node', '--version')
function Get-LfSha256([string]$Path) {
    Get-Sha256Hex ([byte[]]@([System.IO.File]::ReadAllBytes($Path).Where({ $_ -ne 13 })))
}

function Get-GitHead {
    try { (& git -C $PSScriptRoot rev-parse HEAD 2>$null).Trim() } catch { $null }
}

$metadata = [ordered]@{
    timestamp_utc       = [DateTime]::UtcNow.ToString('o')
    git_head            = Get-GitHead
    probe_script_sha256 = Get-LfSha256 $PSCommandPath
    child_script_sha256 = Get-LfSha256 $ChildScript
    probes_selected     = $Probe
    p6_cases            = $P6Cases
    hold_vm             = [bool]$HoldVm
    windows_version     = [Environment]::OSVersion.VersionString
    powershell_version  = $PSVersionTable.PSVersion.ToString()
    wsl_version_output  = (Get-TextFromBytes $wslVersion.stdout).Trim()
    distro              = $Distro
    node_version        = (Get-TextFromBytes $nodeVersion.stdout).Trim()
    av_note             = Get-AvNote
    console_visual_note = 'pending_human_observation'
}

$probes = [ordered]@{}
if ($Probe -contains 'P1') { $probes.P1 = Invoke-ProbeP1 }
if ($Probe -contains 'P2') { $probes.P2 = Invoke-Probe { Invoke-ProbeP2 } }
if ($Probe -contains 'P3') { $probes.P3 = Invoke-Probe { Invoke-ProbeP3 } }
if ($Probe -contains 'P4') { $probes.P4 = Invoke-Probe { Invoke-ProbeP4 } }
if ($Probe -contains 'P5') { $probes.P5 = Invoke-Probe { Invoke-ProbeP5 } }
if ($Probe -contains 'P6') { $probes.P6 = Invoke-Probe { Invoke-ProbeP6 } }
if ($Probe -contains 'P7') { $probes.P7 = Invoke-Probe { Invoke-ProbeP7 } }

$artifact = [ordered]@{
    metadata           = $metadata
    decisions_informed = [ordered]@{
        D2 = 'P2'; D5 = 'P1'; D7 = 'P3'; D9 = 'P7'
        byte_stream = 'P5'; console_flags = 'P6'; failure_streams = 'P4'
    }
    probes             = $probes
}
$json = $artifact | ConvertTo-Json -Depth 12
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $OutputPath) | Out-Null
[System.IO.File]::WriteAllText($OutputPath, $json + "`n", (New-Object System.Text.UTF8Encoding($false)))
Write-Output "wrote $OutputPath"
