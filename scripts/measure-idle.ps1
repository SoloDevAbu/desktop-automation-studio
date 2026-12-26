<#
.SYNOPSIS
  Measures idle RAM and CPU of the whole process tree in tray mode, with triggers armed.
.DESCRIPTION
  Sets up one folder-watch workflow and one schedule workflow (both enabled, neither fires during
  the measurement), then measures two situations:

    background     started with --background: no window was ever created (launch at login)
    closed-window  started normally, window closed to the tray

  For each it waits -SettleSeconds, then samples the process tree (the application and every
  child process, WebView2 included) every second for -SampleSeconds.

  Budgets (docs/PLAN.md): working set of the tree <= 30 MB, CPU ~0 % (here: <= 0.5 % of one core
  on average). Exits 1 when one is missed.

  Data safety: your own data folder is never read, moved or written. The application is started
  with DAS_DATA_DIR pointing at a new temporary folder that holds the two workflows, and the
  script stops if the executable does not open its database there (one built before that
  variable existed). The temporary folder is deleted afterwards. The application must not be
  running: it is single-instance, a second start would only bring yours forward.

  Launch at login is not part of this: do not switch it on in the measured instance, the entry
  it writes starts the application on your real data.

  Needs the seeding tool: built on first use with `cargo build --release --bin das-seed` in
  benches/.
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\measure-idle.ps1
#>
[CmdletBinding()]
param(
    [string]$Exe,
    [ValidateSet('both', 'background', 'closed-window')][string]$Mode = 'both',
    [int]$SettleSeconds = 30,
    [int]$SampleSeconds = 60,
    [double]$RamBudgetMB = 30,
    [double]$CpuBudgetPercent = 0.5,
    [switch]$Json
)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"
$Exe = Resolve-AppExe $Exe
Assert-AppNotRunning

$work = New-MeasureFolder
$dataDir = Join-Path $work 'data'
New-Item -ItemType Directory -Force -Path $dataDir, (Join-Path $work 'watched') | Out-Null

function New-TriggerWorkflow([string]$Id, [string]$Name, [string]$TriggerType, [hashtable]$TriggerConfig) {
    $file = Join-Path $work "$Id.json"
    $json = @{
        id = $Id; name = $Name; description = 'Created by scripts/measure-idle.ps1.'; enabled = $true
        nodes = @(
            @{ id = 'trigger'; type = $TriggerType; name = 'Trigger'; config = $TriggerConfig; position = @{ x = 0; y = 0 } },
            @{ id = 'log'; type = 'util.log'; name = 'Log'; config = @{ message = 'fired' }; position = @{ x = 260; y = 0 } }
        )
        edges = @(@{ id = 'trigger:out->log:in'; source = 'trigger'; target = 'log' })
    } | ConvertTo-Json -Depth 8
    # Not Set-Content: Windows PowerShell 5.1 would add a byte order mark, which is not valid JSON.
    [System.IO.File]::WriteAllText($file, $json)
    $file
}

function Measure-Idle([string]$Label, [string[]]$Arguments, [bool]$CloseWindow) {
    $process = Start-AppIsolated $Exe $dataDir $Arguments
    try {
        Assert-AppUsesDataDir $process $dataDir
        if ($CloseWindow) {
            if ((Wait-MainWindow $process) -eq [IntPtr]::Zero) { throw 'No window appeared within 15 s.' }
            Start-Sleep -Seconds 3   # let the page finish loading before closing it
            $process.Refresh()
            [void]$process.CloseMainWindow()
        }
        Start-Sleep -Seconds $SettleSeconds
        if ($process.HasExited) { throw "The application exited (code $($process.ExitCode)) instead of staying in the tray." }
        $first = Measure-ProcessTree $process.Id
        $watch = [System.Diagnostics.Stopwatch]::StartNew()
        $workingSets = @(); $privates = @()
        $last = $first
        while ($watch.Elapsed.TotalSeconds -lt $SampleSeconds) {
            Start-Sleep -Seconds 1
            $last = Measure-ProcessTree $process.Id
            $workingSets += $last.WorkingSetBytes
            $privates += $last.PrivateBytes
        }
        $elapsedMs = $watch.Elapsed.TotalMilliseconds
        [pscustomobject]@{
            Mode            = $Label
            Processes       = $last.Names
            WorkingSetMB    = [math]::Round((($workingSets | Measure-Object -Average).Average) / 1MB, 2)
            WorkingSetMaxMB = [math]::Round((($workingSets | Measure-Object -Maximum).Maximum) / 1MB, 2)
            PrivateMB       = [math]::Round((($privates | Measure-Object -Average).Average) / 1MB, 2)
            Threads         = $last.Threads
            Handles         = $last.Handles
            CpuMs           = [math]::Round($last.CpuMs - $first.CpuMs, 1)
            CpuPercent      = [math]::Round(100 * ($last.CpuMs - $first.CpuMs) / $elapsedMs, 3)
            SampleSeconds   = [math]::Round($elapsedMs / 1000)
        }
    } finally {
        Stop-ProcessTree $process.Id
        $process.WaitForExit(5000) | Out-Null
        Start-Sleep -Seconds 1
    }
}

$results = @()
try {
    $files = @(
        (New-TriggerWorkflow 'measure-watch' 'Measure: folder watch' 'trigger.file_watch' @{ path = (Join-Path $work 'watched') }),
        (New-TriggerWorkflow 'measure-schedule' 'Measure: schedule' 'trigger.schedule' @{ mode = 'interval'; every = 12; unit = 'hours' })
    )
    Initialize-MeasureDatabase $dataDir $files

    if ($Mode -in 'both', 'background') { $results += Measure-Idle 'background' @('--background') $false }
    if ($Mode -in 'both', 'closed-window') { $results += Measure-Idle 'closed-window' @() $true }
} finally {
    Remove-MeasureFolder $work
}

if ($Json) { $results | ConvertTo-Json } else { $results | Format-List | Out-String | Write-Host }
$over = $results | Where-Object { $_.WorkingSetMB -gt $RamBudgetMB -or $_.CpuPercent -gt $CpuBudgetPercent }
if ($over) {
    Write-Error "Idle budget missed (RAM <= $RamBudgetMB MB, CPU <= $CpuBudgetPercent %) in: $($over.Mode -join ', ')"
    exit 1
}
