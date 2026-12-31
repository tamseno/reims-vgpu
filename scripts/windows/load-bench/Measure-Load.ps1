#requires -Version 7.3
[CmdletBinding()]
param(
  [Parameter(Mandatory)][string]$VmDirectory,
  [Parameter(Mandatory)][string]$RuntimeRoot,
  [Parameter(Mandatory)][ValidatePattern('^[A-Za-z][A-Za-z0-9_-]{0,31}$')][string]$Account,
  [Parameter(Mandatory)][string]$LabDirectory,
  [string]$SccacheArchive='',
  [Parameter(Mandatory)][string]$KeyFile,
  [ValidateSet('setup','quick','detail','feed','store','verify','assets','icons','media','visual','motion','curve','screen','screen-compare','contention','all','clean','compare')][string]$Test='quick',
  [ValidateSet('idle','utility','equal','read','login')][string]$Load='utility',
  [ValidateSet('fast','daily')][string]$Pace='fast',
  [ValidateSet('finder','workspace')][string]$Api='finder',
  [ValidatePattern('^[A-Za-z0-9_-]{1,48}$')][string]$Label='auto',
  [ValidatePattern('^[A-Za-z0-9_-]{1,48}$')][string]$Baseline='auto',
  [ValidateRange(1,9)][int]$Runs=1,
  [ValidateRange(1,15)][int]$Rounds=3,
  [string]$Python='python'
)
$ErrorActionPreference='Stop'
if ($Test -eq 'screen-compare') {
    & $Python -B -X utf8 "$PSScriptRoot\screen_review.py" $LabDirectory $Baseline $Label
    if ($LASTEXITCODE) {throw 'Review needs matched screen measurements'}
    return
}
if ($Test -eq 'compare') {
    & $Python -B -X utf8 "$PSScriptRoot\analyze.py" $LabDirectory $Baseline $Label
    if ($LASTEXITCODE) {throw 'No comparable runs found'}
    return
}
if ($Test -in @('setup','clean') -and $Runs -ne 1) {throw 'Setup and Clean run only once'}
if (-not $IsWindows) { throw 'Use the Windows host for this launcher' }
$dir=[IO.Path]::GetFullPath($VmDirectory)
$runtime=[IO.Path]::GetFullPath($RuntimeRoot)
if (!$dir.EndsWith('\bench-data\vms\macOS-Tahoe',[StringComparison]::OrdinalIgnoreCase) -or
    $runtime -notmatch '(?i)\\reims-vgpu-160fps(?:\\Tamseno\\runtimes\\[0-9a-f]{9})?$') {
    throw 'Select the isolated bench-data folder and its portable runtime'
}
if ((Resolve-Path -LiteralPath $dir).Path -ne $dir -or (Resolve-Path -LiteralPath $runtime).Path -ne $runtime) {
    throw 'Unexpected bench paths'
}
$targetId=[int](Get-Content -Raw -LiteralPath (Join-Path $dir 'qemu.pid'))
if ($targetId -lt 1 -or $targetId -eq 16344) { throw 'Not an eligible bench target' }
$proc=Get-Process -Id $targetId
if ($proc.Path -ne (Join-Path $runtime 'qemu\bin\qemu-system-x86_64.exe') -or
    $proc.PriorityClass -ne 'Normal' -or $proc.ProcessorAffinity -ne 4294967295) {
    throw 'Check the bench runtime, normal priority and full affinity'
}
$cmd=(Get-CimInstance Win32_Process -Filter "ProcessId=$targetId").CommandLine
if (!$cmd.Contains($dir) -or !$cmd.Contains('hostfwd=tcp:127.0.0.1:2223-:22') -or
    $cmd -notmatch '-qmp\s+"?unix:([^,"]+\.qmp),') {
    throw 'VM directory, loopback SSH forward or QMP endpoint mismatch'
}
$socketPath=$Matches[1]
if (Get-CimInstance Win32_Process -Filter "ProcessId<>16344 AND (Name='cargo.exe' OR Name='rustc.exe' OR Name='ninja.exe')") {
    throw 'Run after the current build'
}
if (!(Test-Path -LiteralPath $KeyFile -PathType Leaf)) {throw 'Guest SSH key missing'}
$work=[IO.Path]::GetFullPath($LabDirectory)
if (!(Test-Path -LiteralPath $work)) {New-Item -Path $work -ItemType Directory|Out-Null}
$lockPath=Join-Path $work 'active.lock'
$lock=[IO.File]::Open($lockPath,'OpenOrCreate','ReadWrite','None')
$oldValues=@{}
try {
    if ($Label -eq 'auto') {$Label='session-'+$proc.StartTime.ToString('yyyyMMdd-HHmmss')}
    $partial=0
    $vars=@{
        W8TARGET=$targetId; W8HWND=$proc.MainWindowHandle; W8QMP=$socketPath
        W8RUNTIME=$runtime; W8LOG=(Join-Path $dir 'logs\qemu.log')
        W8KEY=[IO.Path]::GetFullPath($KeyFile); W8ACCOUNT=$Account
        W8RESULTS='pending'; W8LABEL=$Label; W8STATE=(Join-Path $work 'session.json')
        W8SCCACHE=$SccacheArchive
        CARGO_BUILD_JOBS='6'; REIMS_BUILD_JOBS='6'; REIMS_NINJA_JOBS='6'
        REIMS_RUSTC_THREADS='4'; RUSTFLAGS='-Zthreads=4'
        OPENBLAS_NUM_THREADS='1'; PYTHONUTF8='1'; PYTHONDONTWRITEBYTECODE='1'
    }
    foreach ($item in $vars.GetEnumerator()) {
        $oldValues[$item.Key]=[Environment]::GetEnvironmentVariable($item.Key,'Process')
        [Environment]::SetEnvironmentVariable($item.Key,[string]$item.Value,'Process')
    }
    for ($iteration=1;$iteration -le $Runs;$iteration++) {
        $tag=Get-Date -Format 'yyyyMMdd-HHmmss-fff'
        $env:W8RESULTS=Join-Path $work $tag
        if ($proc.HasExited) {throw 'VM exited'}
        if ($Test -eq 'contention') {
            & $Python -B -X utf8 "$PSScriptRoot\contention.py"
        } elseif ($Test -eq 'screen') {
            & $Python -B -X utf8 "$PSScriptRoot\curve.py" --screen
        } elseif ($Test -eq 'curve') {
            & $Python -B -X utf8 "$PSScriptRoot\curve.py"
        } elseif ($Test -eq 'detail') {
            & $Python -B -X utf8 "$PSScriptRoot\detail.py"
        } else {
            & $Python -B -X utf8 "$PSScriptRoot\launch.py" $Test.ToLowerInvariant() --rounds $Rounds --load $Load.ToLowerInvariant() --api $Api.ToLowerInvariant() --pace $Pace.ToLowerInvariant()
        }
        $code=$LASTEXITCODE
        if ($code -notin @(0,43)) {throw 'Load test incomplete. Keep the result out of comparisons.'}
        if (Test-Path -LiteralPath "$env:W8RESULTS\store.json") {
            & $Python -B -X utf8 "$PSScriptRoot\pauses.py" $env:W8RESULTS
            if ($LASTEXITCODE) {throw 'Could not summarize the scroll pauses'}
        }
        if ($code -eq 43) {$partial++}
    }
    if ($partial) { Write-Warning "$partial/$Runs routes incomplete. Results retained as stalls and excluded from matched travel." }
} finally {
    foreach ($entry in $oldValues.GetEnumerator()) {
        [Environment]::SetEnvironmentVariable($entry.Key,$entry.Value,'Process')
    }
    $lock.Dispose()
}
