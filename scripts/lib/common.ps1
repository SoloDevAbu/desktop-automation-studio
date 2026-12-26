# Shared helpers for the measurement scripts. Dot-source it: . "$PSScriptRoot\lib\common.ps1"
# Works in Windows PowerShell 5.1 and PowerShell 7. Tests: scripts/tests/common.tests.ps1.

$script:ExeName = 'desktop-automation-studio'
# Environment variable that makes the application keep its database somewhere else than the
# user's data folder (see docs/PERFORMANCE.md). The scripts always set it: they never read,
# move or write the real folder.
$script:DataDirVariable = 'DAS_DATA_DIR'
$script:DatabaseFile = 'automation.sqlite3'
$script:RepoRoot = (Resolve-Path (Join-Path (Join-Path $PSScriptRoot '..') '..')).Path

function Resolve-AppExe([string]$Path) {
    if (-not $Path) { $Path = Join-Path $script:RepoRoot "target\release\$script:ExeName.exe" }
    if (-not (Test-Path $Path)) {
        throw "Release executable not found at $Path. Build it first: pnpm tauri build --bundles nsis"
    }
    (Resolve-Path $Path).Path
}

function Assert-AppNotRunning {
    $running = Get-Process -Name $script:ExeName -ErrorAction SilentlyContinue
    if ($running) {
        throw "Desktop Automation Studio is already running (PID $($running.Id -join ', ')). Quit it from the tray first: a second start only brings the running one forward."
    }
}

# A new, empty folder for one measurement. Remove it with Remove-MeasureFolder.
function New-MeasureFolder {
    $path = Join-Path ([System.IO.Path]::GetTempPath()) ("das-measure-{0}-{1}" -f $PID, [System.IO.Path]::GetRandomFileName().Replace('.', ''))
    New-Item -ItemType Directory -Force -Path $path | Out-Null
    (Resolve-Path $path).Path
}

# Deletes a measurement folder. The database files can stay locked for a moment after the
# application was stopped, so this retries; a folder that will not go is reported, not ignored.
function Remove-MeasureFolder([string]$Path) {
    if (-not $Path -or -not (Test-Path $Path)) { return }
    if ((Split-Path $Path -Leaf) -notlike 'das-measure-*') { throw "Refusing to delete ${Path}: not a measurement folder." }
    for ($attempt = 0; $attempt -lt 10 -and (Test-Path $Path); $attempt++) {
        Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction SilentlyContinue
        if (Test-Path $Path) { Start-Sleep -Milliseconds 500 }
    }
    if (Test-Path $Path) { Write-Warning "Could not delete the temporary folder $Path. It holds only measurement data; delete it by hand." }
}

# Creates the database in $DataDir (with the workflows in the given files, if any) through the
# store's own code. Builds the seeding tool on first use.
function Initialize-MeasureDatabase([string]$DataDir, [string[]]$WorkflowFiles = @()) {
    $seed = Join-Path $script:RepoRoot 'target\release\das-seed.exe'
    if (-not (Test-Path $seed)) {
        Push-Location (Join-Path $script:RepoRoot 'benches')
        try { cargo build --release --bin das-seed; if ($LASTEXITCODE) { throw 'Building das-seed failed.' } } finally { Pop-Location }
    }
    & $seed (Join-Path $DataDir $script:DatabaseFile) @WorkflowFiles | Write-Host
    if ($LASTEXITCODE) { throw 'Creating the measurement database failed.' }
}

# Starts the application on $DataDir instead of the user's data folder. $Environment holds more
# variables for the new process only. The caller's environment is left as it was.
function Start-AppIsolated([string]$Exe, [string]$DataDir, [string[]]$Arguments = @(), [hashtable]$Environment = @{}) {
    if (-not $DataDir -or -not (Test-Path $DataDir)) { throw "The data folder $DataDir does not exist." }
    $variables = @{} + $Environment
    $variables[$script:DataDirVariable] = $DataDir
    $previous = @{}
    foreach ($name in $variables.Keys) {
        $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        [Environment]::SetEnvironmentVariable($name, $variables[$name], 'Process')
    }
    try {
        if ($Arguments.Count) { Start-Process -FilePath $Exe -ArgumentList $Arguments -PassThru } else { Start-Process -FilePath $Exe -PassThru }
    } finally {
        foreach ($name in $previous.Keys) { [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process') }
    }
}

# Makes sure the started application really works in $DataDir: an executable built before the
# override existed ignores the variable and would open the user's own data. Such a process is
# stopped at once and the script ends.
function Assert-AppUsesDataDir([System.Diagnostics.Process]$Process, [string]$DataDir, [int]$TimeoutMs = 15000) {
    $since = $Process.StartTime.AddSeconds(-2)
    $database = Join-Path $DataDir $script:DatabaseFile
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    while ($watch.ElapsedMilliseconds -lt $TimeoutMs) {
        # Opening the database creates it, or its -wal and -shm companions, in the folder.
        $touched = Get-ChildItem -LiteralPath $DataDir -Filter "$script:DatabaseFile*" -ErrorAction SilentlyContinue |
            Where-Object { $_.LastWriteTime -ge $since -or $_.CreationTime -ge $since }
        if ($touched) { return }
        $Process.Refresh()
        if ($Process.HasExited) { throw "The application exited (code $($Process.ExitCode)) right after it was started." }
        # A database left by an earlier run may be opened without a new time stamp. The
        # application keeps it open, so it cannot be opened for exclusive use then. Not tried in
        # the first seconds, where it could get in the way of the application opening it.
        if ($watch.ElapsedMilliseconds -ge 3000 -and (Test-Path -LiteralPath $database)) {
            try {
                [System.IO.File]::Open($database, 'Open', 'ReadWrite', 'None').Dispose()
                break   # nobody has it open
            } catch [System.IO.IOException] { return }
        }
        Start-Sleep -Milliseconds 100
    }
    Stop-ProcessTree $Process.Id
    throw "The application did not open its database in $DataDir. This executable does not honour $script:DataDirVariable (built before the override existed?); it was stopped. Rebuild it: pnpm tauri build --bundles nsis"
}

# Which of $Processes (objects with ProcessId, ParentProcessId and CreationDate) form the tree
# under $RootId. Windows never clears the parent id of a process whose parent has exited and
# gives the ids of exited processes to new ones, so a parent id alone can point at an unrelated
# program. A real child was created after its parent; anything older is not one.
function Select-ProcessTreeIds([object[]]$Processes, [int]$RootId) {
    $byId = @{}
    foreach ($process in $Processes) { $byId[[int]$process.ProcessId] = $process }
    $ids = New-Object System.Collections.Generic.List[int]
    if (-not $byId.ContainsKey($RootId)) { return , $ids }
    $queue = New-Object System.Collections.Generic.Queue[int]
    $queue.Enqueue($RootId)
    while ($queue.Count -gt 0) {
        $id = $queue.Dequeue()
        if ($ids.Contains($id)) { continue }
        $ids.Add($id)
        $parent = $byId[$id]
        foreach ($child in $Processes) {
            if ([int]$child.ParentProcessId -ne $id -or [int]$child.ProcessId -eq $id) { continue }
            if ($null -eq $child.CreationDate -or $null -eq $parent.CreationDate) { continue }
            if ($child.CreationDate -lt $parent.CreationDate) { continue }
            $queue.Enqueue([int]$child.ProcessId)
        }
    }
    , $ids
}

# The process and every descendant (WebView2 runs as child processes while a window is open).
function Get-ProcessTree([int]$RootId) {
    $all = @(Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, CreationDate)
    foreach ($id in (Select-ProcessTreeIds $all $RootId)) {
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

# One start-up run from what was measured. $Paint is what the page reported: origin (epoch ms of
# the start of the page load) and fcp / lcp (ms after it). A paint the page did not report is an
# error: added to the origin it would count as 0 ms and pass any budget without being measured.
function ConvertTo-StartupRun([int]$Run, [double]$WindowMs, [double]$StartedMs, $Paint) {
    $missing = @()
    if ($null -eq $Paint.fcp) { $missing += 'first contentful paint' }
    if ($null -eq $Paint.lcp) { $missing += 'largest contentful paint' }
    if ($null -eq $Paint.origin) { $missing += 'page start time' }
    if ($missing) {
        throw ("Run {0}: the page reported no {1}. The window must be visible: unlock the screen, do not cover or minimise the window, keep a remote session connected. Nothing was measured." -f $Run, ($missing -join ' and no '))
    }
    [pscustomobject]@{
        Run      = $Run
        WindowMs = [math]::Round($WindowMs)
        PageMs   = [math]::Round($Paint.origin - $StartedMs)
        FcpMs    = [math]::Round($Paint.origin + $Paint.fcp - $StartedMs)
        LcpMs    = [math]::Round($Paint.origin + $Paint.lcp - $StartedMs)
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
