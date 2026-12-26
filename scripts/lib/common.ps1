# Shared helpers for the measurement scripts. Dot-source it: . "$PSScriptRoot\lib\common.ps1"
# Works in Windows PowerShell 5.1 and PowerShell 7.

$script:AppId = 'com.solodevabu.desktop-automation-studio'
$script:ExeName = 'desktop-automation-studio'
$script:RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path

function Resolve-AppExe([string]$Path) {
    if (-not $Path) { $Path = Join-Path $script:RepoRoot "target\release\$script:ExeName.exe" }
    if (-not (Test-Path $Path)) {
        throw "Release executable not found at $Path. Build it first: pnpm tauri build --bundles nsis"
    }
    (Resolve-Path $Path).Path
}

# Roaming data folder of the application (database, background.json).
function Get-AppDataDir { Join-Path $env:APPDATA $script:AppId }

function Assert-AppNotRunning {
    $running = Get-Process -Name $script:ExeName -ErrorAction SilentlyContinue
    if ($running) {
        throw "Desktop Automation Studio is already running (PID $($running.Id -join ', ')). Quit it from the tray first: a second start only brings the running one forward."
    }
}

# The process and every descendant (WebView2 runs as child processes while a window is open).
function Get-ProcessTree([int]$RootId) {
    $all = Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, Name
    $ids = New-Object System.Collections.Generic.List[int]
    $queue = New-Object System.Collections.Generic.Queue[int]
    $queue.Enqueue($RootId)
    while ($queue.Count -gt 0) {
        $id = $queue.Dequeue()
        if ($ids.Contains($id)) { continue }
        $ids.Add($id)
        foreach ($child in $all) {
            if ($child.ParentProcessId -eq $id -and $child.ProcessId -ne $id) { $queue.Enqueue([int]$child.ProcessId) }
        }
    }
    foreach ($id in $ids) {
        $process = Get-Process -Id $id -ErrorAction SilentlyContinue
        if ($process) { $process }
    }
}

# One sample of a process tree: memory now, CPU time used so far.
function Measure-ProcessTree([int]$RootId) {
    $processes = @(Get-ProcessTree $RootId)
    $cpu = 0.0
    foreach ($process in $processes) {
        try { $cpu += $process.TotalProcessorTime.TotalMilliseconds } catch { }
    }
    [pscustomobject]@{
        Processes       = $processes.Count
        Names           = ($processes | Group-Object ProcessName | ForEach-Object { "$($_.Name) x$($_.Count)" }) -join ', '
        WorkingSetBytes = ($processes | Measure-Object WorkingSet64 -Sum).Sum
        PrivateBytes    = ($processes | Measure-Object PrivateMemorySize64 -Sum).Sum
        Threads         = ($processes | ForEach-Object { $_.Threads.Count } | Measure-Object -Sum).Sum
        Handles         = ($processes | Measure-Object HandleCount -Sum).Sum
        CpuMs           = $cpu
    }
}

function Stop-ProcessTree([int]$RootId) {
    foreach ($process in @(Get-ProcessTree $RootId)) {
        Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    }
}

function Format-MB([double]$Bytes) { '{0:N2} MB' -f ($Bytes / 1MB) }

# Waits until the process has a visible top-level window; returns its handle or 0 on timeout.
function Wait-MainWindow([System.Diagnostics.Process]$Process, [int]$TimeoutMs = 15000) {
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    while ($watch.ElapsedMilliseconds -lt $TimeoutMs) {
        $Process.Refresh()
        if ($Process.HasExited) { return [IntPtr]::Zero }
        if ($Process.MainWindowHandle -ne [IntPtr]::Zero) { return $Process.MainWindowHandle }
        Start-Sleep -Milliseconds 5
    }
    [IntPtr]::Zero
}
