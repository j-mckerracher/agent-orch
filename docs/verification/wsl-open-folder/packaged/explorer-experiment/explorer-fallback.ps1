# Throwaway experiment: does explorer.exe open Documents when it is given a WSL UNC path right after the distro starts?
param([switch]$Redirect, [string]$Distro = 'mcao-probe-noble', [int]$Cycles = 12, [ValidateSet('immediate', 'wait_path')][string]$Mode = 'immediate', [string]$Out)
if ($Distro -ne 'mcao-probe-noble') { throw 'disposable only' }
$wsl = Join-Path $env:SystemRoot 'System32\wsl.exe'
$shell = New-Object -ComObject Shell.Application
function Get-Win { @($shell.Windows() | ? { $_.FullName -like '*\explorer.exe' } | % { [ordered]@{ hwnd = [int64]$_.HWND; url = $_.LocationURL } }) }
$allow = 'SYSTEMROOT', 'WINDIR', 'USERPROFILE', 'HOMEDRIVE', 'HOMEPATH', 'USERNAME', 'COMPUTERNAME', 'LOCALAPPDATA', 'APPDATA', 'TEMP', 'TMP'
$null = & $wsl -d $Distro --exec /bin/sh -c "mkdir -p '/root/mcao home'"
$rows = @()
for ($i = 0; $i -lt $Cycles; $i++) {
    $null = & $wsl --terminate $Distro
    Start-Sleep -Seconds 2
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $unc = (& $wsl --distribution $Distro --exec wslpath -w '/root/mcao home' | Out-String).Trim()
    $translateMs = $sw.ElapsedMilliseconds
    $existsAtSpawn = Test-Path -LiteralPath $unc
    $waited = 0
    if ($Mode -eq 'wait_path') { while (-not (Test-Path -LiteralPath $unc) -and $waited -lt 10000) { Start-Sleep -Milliseconds 100; $waited += 100 } }
    $before = @(Get-Win | % { $_.hwnd })
    $psi = New-Object Diagnostics.ProcessStartInfo (Join-Path $env:SystemRoot 'explorer.exe')
    $psi.UseShellExecute = $false
    $psi.Arguments = '"' + $unc + '"'
    foreach ($k in @($psi.EnvironmentVariables.Keys)) { if ($allow -notcontains $k.ToUpper()) { $psi.EnvironmentVariables.Remove($k) } }
    if ($Redirect) { $scr = Join-Path $env:TEMP 'mcao-exp-redirect'; New-Item -ItemType Directory -Force -Path "$scr\local","$scr\roam" | Out-Null; $psi.EnvironmentVariables['LOCALAPPDATA'] = "$scr\local"; $psi.EnvironmentVariables['APPDATA'] = "$scr\roam" }
    $t0 = Get-Date
    [void][Diagnostics.Process]::Start($psi)
    $new = @()
    for ($j = 0; $j -lt 80 -and -not $new; $j++) { Start-Sleep -Milliseconds 100; $new = @(Get-Win | ? { $before -notcontains $_.hwnd }) }
    Start-Sleep -Milliseconds 1500
    $new = @(Get-Win | ? { $before -notcontains $_.hwnd })
    $rows += [ordered]@{ cycle = $i; mode = $Mode; redirect = [bool]$Redirect; translate_ms = $translateMs; path_existed_at_translate_return = $existsAtSpawn; waited_ms = $waited; urls = @($new | % { $_.url }) }
    foreach ($w in $new) { $shell.Windows() | ? { [int64]$_.HWND -eq $w.hwnd } | % { $_.Quit() } }
}
$null = & $wsl --terminate $Distro
$rows | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $Out
