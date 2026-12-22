# DPES-1535 app-level check: click Open WSL folder in the packaged Windows app and watch what happens.
# Unpacks the NSIS installer with 7-Zip into a scratch folder and never runs it, so the registry, the Start menu,
# and an installed MCAO are untouched. The app runs with its data, LOCALAPPDATA, and APPDATA redirected into the scratch
# folder, so the saved settings, the WebView2 profile, and the WSL pin file are all disposable.
# Needs an interactive Windows session, 7-Zip, node 22, and a disposable distro. Writes raw values only.
param(
    [Parameter(Mandatory = $true)][string]$Installer,
    [Parameter(Mandatory = $true)][string]$Distro,
    [Parameter(Mandatory = $true)][string]$OutputDir,
    [string]$SourceHead,
    [int]$Port = 9333
)

$ErrorActionPreference = 'Stop'
if ($Distro -ne 'mcao-probe-noble') { throw 'refusing: this runner only targets the disposable probe distro' }
if (Get-Process -Name MCAO -ErrorAction SilentlyContinue) { throw 'refusing: an MCAO process is already running. Quit it first' }

$wsl = Join-Path $env:SystemRoot 'System32\wsl.exe'
$sevenZip = Join-Path $env:ProgramFiles '7-Zip\7z.exe'
$cdp = Join-Path $PSScriptRoot 'cdp-drive.mjs'
$OutputDir = [System.IO.Path]::GetFullPath($OutputDir)
$shots = Join-Path $OutputDir 'shots'
New-Item -ItemType Directory -Force -Path $shots | Out-Null
$scratch = Join-Path $env:TEMP ("mcao-packaged-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
$appDir = Join-Path $scratch 'app'
$dataDir = Join-Path $scratch 'data'
$localDir = Join-Path $scratch 'local'
$roamDir = Join-Path $scratch 'roaming'
$savedHome = Join-Path $scratch 'saved home'
$pinDir = Join-Path $localDir 'agent-orch'
$pinFile = Join-Path $pinDir 'wsl-distro.json'
$pinnedHome = '/root/mcao home'
foreach ($d in $appDir, $dataDir, $localDir, $roamDir, $savedHome, $pinDir) { New-Item -ItemType Directory -Force -Path $d | Out-Null }

Add-Type -AssemblyName System.Drawing
Add-Type -ReferencedAssemblies System.Drawing.Common,System.Drawing.Primitives -TypeDefinition @'
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
public static class WinShot {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
    public static bool Save(long hwnd, string path) {
        RECT r; if (!GetWindowRect(new IntPtr(hwnd), out r)) return false;
        int w = r.R - r.L, h = r.B - r.T; if (w <= 0 || h <= 0) return false;
        using (var bmp = new Bitmap(w, h)) using (var g = Graphics.FromImage(bmp)) {
            IntPtr dc = g.GetHdc();
            bool ok = PrintWindow(new IntPtr(hwnd), dc, 2);
            g.ReleaseHdc(dc);
            bmp.Save(path, ImageFormat.Png);
            return ok;
        }
    }
}
'@

function Get-UnixMs { [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() }

function Get-WslText([string[]]$ArgList) { ((& $wsl @ArgList 2>&1 | Out-String) -replace "`0", '').Trim() }

$script:shell = New-Object -ComObject Shell.Application
function Get-ExplorerWindows {
    @($script:shell.Windows() | Where-Object { $_.FullName -like '*\explorer.exe' } | ForEach-Object {
            [ordered]@{ hwnd = [int64]$_.HWND; location_url = $_.LocationURL; location_name = $_.LocationName }
        })
}

function Close-ExplorerWindow([int64]$Hwnd) {
    $script:shell.Windows() | Where-Object { [int64]$_.HWND -eq $Hwnd } | ForEach-Object { $_.Quit() }
}

function Test-DistroRunning { [bool]((Get-WslText @('--list', '--running', '--quiet')) -split "`r?`n" | Where-Object { $_.Trim() -eq $Distro }) }

function Write-Pin { [System.IO.File]::WriteAllText($pinFile, (@{ distro = $Distro; home = $pinnedHome } | ConvertTo-Json -Compress), (New-Object System.Text.UTF8Encoding($false))) }

function Read-Store {
    $r = & node --no-warnings (Join-Path $PSScriptRoot 'read-store.mjs') (Join-Path $dataDir 'store.sqlite') 2>&1 | Out-String
    try { $r | ConvertFrom-Json } catch { [ordered]@{ error = $r.Trim() } }
}

$script:app = $null
function Start-App {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $script:exe
    $psi.WorkingDirectory = Split-Path -Parent $script:exe
    $psi.UseShellExecute = $false
    $psi.EnvironmentVariables['AGENT_ORCH_DATA_DIR'] = $dataDir
    $psi.EnvironmentVariables['LOCALAPPDATA'] = $localDir
    $psi.EnvironmentVariables['APPDATA'] = $roamDir
    $psi.EnvironmentVariables['WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS'] = "--remote-debugging-port=$Port"
    $script:app = [System.Diagnostics.Process]::Start($psi)
}

function Stop-App {
    if ($script:app -and -not $script:app.HasExited) { Stop-Process -Id $script:app.Id -Force -ErrorAction SilentlyContinue }
    Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith($appDir, [StringComparison]::OrdinalIgnoreCase) } | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 2
}

function Save-AppShot([string]$Path) {
    $script:app.Refresh()
    $h = [int64]$script:app.MainWindowHandle
    if ($h -ne 0) { [void][WinShot]::Save($h, $Path) }
    $h
}

function Invoke-Node([string[]]$NodeArgs, [string]$Name) {
    $stdout = Join-Path $OutputDir "$Name.json"
    $stderr = Join-Path $OutputDir "$Name.err"
    $quoted = @($cdp, '--port', $Port) + $NodeArgs | ForEach-Object { if ("$_" -match '\s') { '"' + $_ + '"' } else { "$_" } }
    $p = Start-Process node -ArgumentList $quoted -RedirectStandardOutput $stdout -RedirectStandardError $stderr -PassThru -NoNewWindow
    $p
}

function Invoke-Click([string]$Name) {
    $windowsBefore = @(Get-ExplorerWindows)
    $beforeHwnds = @($windowsBefore | ForEach-Object { $_.hwnd })
    $distroRunning = Test-DistroRunning
    $pinPresent = Test-Path -LiteralPath $pinFile
    $p = Invoke-Node @('--click', '--shot', (Join-Path $shots "$Name-app-after.png"), '--shot-opening', (Join-Path $shots "$Name-app-opening.png")) $Name
    $seen = [ordered]@{}
    $graceUntil = $null
    while ($true) {
        foreach ($w in Get-ExplorerWindows) {
            if ($beforeHwnds -notcontains $w.hwnd -and -not $seen.Contains([string]$w.hwnd)) {
                $seen[[string]$w.hwnd] = [ordered]@{ hwnd = $w.hwnd; location_url = $w.location_url; location_name = $w.location_name; first_seen_ms = Get-UnixMs }
            }
        }
        if ($p.HasExited -and -not $graceUntil) { $graceUntil = (Get-UnixMs) + 4000 }
        if ($graceUntil -and (Get-UnixMs) -ge $graceUntil) { break }
        Start-Sleep -Milliseconds 50
    }
    $json = Get-Content -Raw -LiteralPath (Join-Path $OutputDir "$Name.json") -ErrorAction SilentlyContinue
    $node = if ($json) { $json | ConvertFrom-Json } else { $null }
    $explorer = @($seen.Values)
    $first = $explorer | Select-Object -First 1
    foreach ($w in $explorer) { Close-ExplorerWindow ([int64]$w.hwnd) }
    Start-Sleep -Milliseconds 500
    $windowsAfterClose = @(Get-ExplorerWindows)
    [ordered]@{
        name = $Name
        distro_running_before_click = $distroRunning
        distro_running_after_click = (Test-DistroRunning)
        pin_present = $pinPresent
        click_ms = $(if ($node) { $node.click_ms } else { $null })
        node = $node
        node_stderr = (Get-Content -Raw -LiteralPath (Join-Path $OutputDir "$Name.err") -ErrorAction SilentlyContinue)
        explorer_windows_before = $windowsBefore
        explorer_windows_after_close = $windowsAfterClose
        explorer_windows = $explorer
        explorer_after_click_ms = $(if ($first -and $node) { $first.first_seen_ms - $node.click_ms } else { $null })
    }
}

$result = [ordered]@{ metadata = [ordered]@{
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        windows_version = [Environment]::OSVersion.VersionString
        powershell_version = $PSVersionTable.PSVersion.ToString()
        wsl_version = (Get-WslText @('--version'))
        distro = $Distro
        distro_list_before = (Get-WslText @('--list', '--verbose'))
        node_version = (& node --version)
        source_head = $SourceHead
        installer = [ordered]@{ path = $Installer; sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $Installer).Hash.ToLower(); bytes = (Get-Item -LiteralPath $Installer).Length }
        sevenzip = ((& $sevenZip | Select-Object -First 2) -join ' ').Trim()
        scratch = $scratch
    }
}
$scenarios = [ordered]@{}
try {
    & $sevenZip x $Installer "-o$appDir" -y | Out-Null
    $script:exe = (Get-ChildItem -LiteralPath $appDir -Recurse -Filter 'MCAO.exe' | Select-Object -First 1).FullName
    if (-not $script:exe) { throw 'MCAO.exe not found in the unpacked installer' }
    $result.metadata.app_exe = $script:exe
    $result.metadata.app_version = (Get-Item -LiteralPath $script:exe).VersionInfo.FileVersion
    $result.metadata.app_files = @(Get-ChildItem -LiteralPath (Split-Path -Parent $script:exe) | Select-Object -ExpandProperty Name)

    $null = & $wsl --distribution $Distro --exec /bin/sh -c "mkdir -p '$pinnedHome'"
    # wsl.exe must work with the redirected LOCALAPPDATA the app's children inherit.
    $env:LOCALAPPDATA_REAL = $env:LOCALAPPDATA
    $env:LOCALAPPDATA = $localDir
    try { $result.metadata.wsl_under_redirected_localappdata = (Get-WslText @('--list', '--quiet')) } finally { $env:LOCALAPPDATA = $env:LOCALAPPDATA_REAL; Remove-Item Env:LOCALAPPDATA_REAL }

    Start-App
    $scenarios.set_saved_home = [ordered]@{ node = (Invoke-Node @('--set-home', $savedHome, '--shot', (Join-Path $shots 'set-home.png')) 'set-home') }
    $scenarios.set_saved_home.node.WaitForExit(120000) | Out-Null
    $setHome = Get-Content -Raw -LiteralPath (Join-Path $OutputDir 'set-home.json') -ErrorAction SilentlyContinue
    $result.saved_home_set = $(if ($setHome) { $setHome | ConvertFrom-Json } else { $null })
    $result.store_after_set = Read-Store
    $scenarios.Remove('set_saved_home')
    Save-AppShot (Join-Path $shots 'app-window-before.png') | Out-Null

    Write-Pin
    $null = & $wsl --distribution $Distro --exec /bin/true
    $scenarios.running_distro_spaced_home = Invoke-Click 'running-distro'

    $null = & $wsl --terminate $Distro
    $scenarios.stopped_distro_spaced_home = Invoke-Click 'stopped-distro'

    Remove-Item -LiteralPath $pinFile
    $scenarios.controlled_failure_pin_missing = Invoke-Click 'failure-pin-missing'
    Write-Pin
    $scenarios.retry_after_failure = Invoke-Click 'retry-after-failure'

    $read = Invoke-Node @('--read-home') 'read-home-same-session'
    $read.WaitForExit(60000) | Out-Null
    $result.saved_home_same_session = (Get-Content -Raw -LiteralPath (Join-Path $OutputDir 'read-home-same-session.json') | ConvertFrom-Json)

    $result.store_after_clicks = Read-Store
    Stop-App
    $result.store_after_app_stopped = Read-Store
    $baseline = $result.saved_home_set.home_after.value
    $result.saved_home_unchanged = [bool]$baseline -and
        ($result.saved_home_same_session.home_after.value -eq $baseline) -and
        ($result.store_after_set.home_directory -eq $baseline) -and
        ($result.store_after_clicks.home_directory -eq $baseline) -and
        ($result.store_after_app_stopped.home_directory -eq $baseline) -and
        ($result.store_after_clicks.updated_at -eq $result.store_after_set.updated_at) -and
        ($result.store_after_app_stopped.updated_at -eq $result.store_after_set.updated_at)
}
finally {
    $result.scenarios = $scenarios
    $result.daemon_log_tail = (Get-Content -LiteralPath (Join-Path $dataDir 'daemon.log') -Tail 20 -ErrorAction SilentlyContinue) -join "`n"
    Stop-App
    $null = & $wsl --terminate $Distro
    $null = & $wsl --distribution $Distro --exec /bin/sh -c "rm -rf '$pinnedHome'"
    $null = & $wsl --terminate $Distro
    $result.distro_list_after = Get-WslText @('--list', '--verbose')
    for ($i = 0; $i -lt 5; $i++) { try { Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction Stop; break } catch { Start-Sleep -Seconds 2 } }
    $result.scratch_removed = -not (Test-Path -LiteralPath $scratch)
    [System.IO.File]::WriteAllText((Join-Path $OutputDir 'packaged-result.json'), (($result | ConvertTo-Json -Depth 14) + "`n"), (New-Object System.Text.UTF8Encoding($false)))
}
Write-Output "wrote $(Join-Path $OutputDir 'packaged-result.json')"
