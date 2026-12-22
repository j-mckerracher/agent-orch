# DPES-1535 native check of open_wsl_folder: real wsl.exe, real explorer.exe, a disposable distro.
# Drives the ignored live_* tests in apps/desktop/src-tauri/src/open_path_tests.rs and reads the Explorer
# window each open produced. Writes raw values only. Needs an interactive Windows session.
param(
    [Parameter(Mandatory = $true)][string]$Distro,
    [Parameter(Mandatory = $true)][string]$OutputPath,
    [string]$CargoTargetDir,
    [ValidateRange(1, 50)][int]$Samples = 10
)

$ErrorActionPreference = 'Stop'
if ($Distro -ne 'mcao-probe-noble') { throw 'refusing: this runner only targets the disposable probe distro' }

$repo = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
$manifest = Join-Path $repo 'apps\desktop\src-tauri\Cargo.toml'
$wsl = Join-Path $env:SystemRoot 'System32\wsl.exe'
$pinDir = Join-Path $env:LOCALAPPDATA 'agent-orch'
$pinFile = Join-Path $pinDir 'wsl-distro.json'
$home_ = '/root/mcao home'
$spaced = "$home_/proj one"
if ($CargoTargetDir) { $env:CARGO_TARGET_DIR = $CargoTargetDir }

function Get-WslText([string[]]$ArgList) {
    $bytes = & $wsl @ArgList 2>&1 | Out-String
    ($bytes -replace "`0", '').Trim()
}

function Test-Running { (Get-WslText @('--list', '--running', '--quiet')) -split "`r?`n" | Where-Object { $_.Trim() -eq $Distro } }

function Get-DistroList { Get-WslText @('--list', '--verbose') }

function Get-ExplorerWindows {
    $shell = New-Object -ComObject Shell.Application
    @($shell.Windows() | Where-Object { $_.FullName -like '*\explorer.exe' } | ForEach-Object {
            [ordered]@{ hwnd = [int64]$_.HWND; location_url = $_.LocationURL; location_name = $_.LocationName }
        })
}

function Close-ExplorerWindow([int64]$Hwnd) {
    $shell = New-Object -ComObject Shell.Application
    $shell.Windows() | Where-Object { [int64]$_.HWND -eq $Hwnd } | ForEach-Object { $_.Quit() }
}

if (Test-Path -LiteralPath $pinFile) { throw "refusing: $pinFile already exists" }

$build = & cargo test --locked --manifest-path $manifest --no-run --message-format=json 2>$null | ForEach-Object { try { $_ | ConvertFrom-Json } catch { $null } }
$exe = ($build | Where-Object { $_.executable -and $_.profile.test -and $_.target.name -eq 'agent_orch_desktop_lib' } | Select-Object -Last 1).executable
if (-not $exe) { throw 'could not find the test executable' }

function Invoke-Live([string]$Name, [string]$Target) {
    if ($Target) { $env:MCAO_LIVE_TARGET = $Target } else { Remove-Item Env:MCAO_LIVE_TARGET -ErrorAction SilentlyContinue }
    $out = & $exe --ignored --exact "open_path::tests::$Name" --nocapture 2>&1 | Out-String
    Remove-Item Env:MCAO_LIVE_TARGET -ErrorAction SilentlyContinue
    $line = ($out -split "`r?`n" | Where-Object { $_ -like 'LIVE *' } | Select-Object -First 1)
    [ordered]@{ live = $(if ($line) { $line.Substring(5) | ConvertFrom-Json } else { $null }); test_passed = ($out -match 'test result: ok') }
}

function Invoke-OpenCase([string]$CaseName, [bool]$StartStopped, [string]$Target) {
    if ($StartStopped) { $null = & $wsl --terminate $Distro } else { $null = & $wsl --distribution $Distro --exec /bin/true }
    $before = Get-ExplorerWindows
    $beforeHwnds = @($before | ForEach-Object { $_.hwnd })
    $running = [bool](Test-Running)
    $r = Invoke-Live 'live_open_wsl_folder' $Target
    $new = @()
    for ($i = 0; $i -lt 60 -and -not $new; $i++) {
        Start-Sleep -Milliseconds 250
        $new = @(Get-ExplorerWindows | Where-Object { $beforeHwnds -notcontains $_.hwnd })
    }
    foreach ($w in $new) { Close-ExplorerWindow $w.hwnd }
    [ordered]@{ case = $CaseName; target = $(if ($Target) { $Target } else { '(none: pinned home)' }); distro_running_before_open = $running; result = $r; new_explorer_windows = $new }
}

$result = [ordered]@{
    metadata = [ordered]@{
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        windows_version = [Environment]::OSVersion.VersionString
        powershell_version = $PSVersionTable.PSVersion.ToString()
        wsl_version = (Get-WslText @('--version'))
        git_head = (& git -C $repo rev-parse HEAD).Trim()
        distro = $Distro
        test_executable = $exe
        distro_list_before = Get-DistroList
    }
}
New-Item -ItemType Directory -Force -Path $pinDir | Out-Null
try {
    $null = & $wsl --distribution $Distro --exec /bin/sh -c "mkdir -p '$spaced' && rm -f /root/INJECTED"
    [System.IO.File]::WriteAllText($pinFile, (@{ distro = $Distro; home = $home_ } | ConvertTo-Json -Compress), (New-Object System.Text.UTF8Encoding($false)))

    $result.open_cases = @(
        (Invoke-OpenCase 'stopped_distro_path_with_spaces' $true $spaced),
        (Invoke-OpenCase 'running_distro_path_with_spaces' $false $spaced),
        (Invoke-OpenCase 'stopped_distro_pinned_home' $true $null)
    )

    $cold = @(); $warm = @()
    for ($i = 0; $i -lt $Samples; $i++) {
        $null = & $wsl --terminate $Distro
        $cold += (Invoke-Live 'live_translation_elapsed' $spaced).live.elapsed_ms
    }
    for ($i = 0; $i -lt $Samples; $i++) { $warm += (Invoke-Live 'live_translation_elapsed' $spaced).live.elapsed_ms }
    $result.translation_ms = [ordered]@{ cold_after_terminate = $cold; warm = $warm }

    # A path with shell syntax must reach wslpath as text. The marker file shows whether the shell ran it.
    $inject = "$home_/`$(touch /root/INJECTED)"
    $null = & $wsl --terminate $Distro
    $injectRun = Invoke-Live 'live_translation_elapsed' $inject
    $null = & $wsl --distribution $Distro --exec /usr/bin/test -e /root/INJECTED
    $result.shell_syntax_path = [ordered]@{ target = $inject; result = $injectRun; marker_exists_after = ($LASTEXITCODE -eq 0) }
}
finally {
    Remove-Item -LiteralPath $pinFile -ErrorAction SilentlyContinue
    $null = & $wsl --distribution $Distro --exec /bin/sh -c "rm -rf '$home_' /root/INJECTED"
    $null = & $wsl --terminate $Distro
    $result.pin_file_removed = -not (Test-Path -LiteralPath $pinFile)
    $result.distro_list_after = Get-DistroList
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent ([System.IO.Path]::GetFullPath($OutputPath))) | Out-Null
    [System.IO.File]::WriteAllText([System.IO.Path]::GetFullPath($OutputPath), (($result | ConvertTo-Json -Depth 12) + "`n"), (New-Object System.Text.UTF8Encoding($false)))
}
Write-Output "wrote $OutputPath"
