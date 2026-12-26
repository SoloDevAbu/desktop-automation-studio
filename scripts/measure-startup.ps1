<#
.SYNOPSIS
  Measures start-up of the release build: process start -> window -> first paint -> content.
.DESCRIPTION
  Each run starts the application, waits for its window and reads the paint timings of the
  WebView2 page through its DevTools port, then stops the process again. Times are counted from
  the process creation time the operating system recorded.

    window   a visible top-level window exists (polled every 5 ms)
    fcp      first contentful paint of the page
    lcp      largest contentful paint: the application's content is on screen ("usable")

  Budget: median lcp < 1000 ms (docs/PLAN.md: cold start to usable window < 1 s). Exits 1 when
  it is missed. The first run after a build or a reboot is the coldest; all runs are listed.

  A run whose paint times cannot be read fails the script instead of being counted: the page
  reports no paint while the screen is locked, the window is covered or minimised, or the
  remote session is disconnected.

  Data safety: your own data folder is never read or written. The application is started with
  DAS_DATA_DIR pointing at a new temporary folder with an empty database, so none of your
  workflows is armed or run, and the script stops if the executable does not open its database
  there (one built before that variable existed). The temporary folder is deleted afterwards.
  The application must not be running: it is single-instance.

  Needs the seeding tool, which creates the empty database: built on first use with
  `cargo build --release --bin das-seed` in benches/.
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\measure-startup.ps1 -Runs 5
#>
[CmdletBinding()]
param(
    [string]$Exe,
    [int]$Runs = 5,
    [int]$BudgetMs = 1000,
    [int]$Port = 9333,
    [switch]$Json
)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"
. "$PSScriptRoot\lib\cdp.ps1"
$Exe = Resolve-AppExe $Exe
Assert-AppNotRunning

$timings = @'
(async () => {
  const lcp = await new Promise((resolve) => {
    let last = null;
    new PerformanceObserver((list) => {
      const entries = list.getEntries();
      last = entries[entries.length - 1].startTime;
    }).observe({ type: 'largest-contentful-paint', buffered: true });
    // LCP is final once nothing larger has been painted for a moment.
    const poll = setInterval(() => {
      if (last !== null && performance.now() - last > 400) { clearInterval(poll); resolve(last); }
    }, 50);
    setTimeout(() => { clearInterval(poll); resolve(last); }, 6000);
  });
  const paint = performance.getEntriesByType('paint').find((e) => e.name === 'first-contentful-paint');
  const nav = performance.getEntriesByType('navigation')[0];
  return JSON.stringify({
    origin: performance.timeOrigin,
    fcp: paint ? paint.startTime : null,
    lcp,
    domContentLoaded: nav ? nav.domContentLoadedEventEnd : null,
    rendered: !!document.querySelector('#root > *'),
  });
})()
'@

$work = New-MeasureFolder
$results = @()
try {
    # Every run opens the same existing, empty database: none of them pays for creating it.
    Initialize-MeasureDatabase $work
    for ($run = 1; $run -le $Runs; $run++) {
        $process = Start-AppIsolated $Exe $work @() @{ WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=$Port" }
        try {
            $handle = Wait-MainWindow $process
            $windowAt = Get-Date
            if ($handle -eq [IntPtr]::Zero) { throw 'No window appeared within 15 s.' }
            Assert-AppUsesDataDir $process $work
            $started = $process.StartTime
            $startedMs = ([DateTimeOffset]$started).ToUnixTimeMilliseconds()
            $page = Get-CdpPage $Port
            if (-not $page) { throw "The WebView2 DevTools port $Port did not answer." }
            # The page may still be navigating when the port first answers: retry until it rendered.
            $paint = $null
            for ($attempt = 0; $attempt -lt 40 -and -not ($paint -and $paint.rendered -and $null -ne $paint.lcp); $attempt++) {
                try { $paint = Invoke-CdpEval $page.webSocketDebuggerUrl $timings 15000 | ConvertFrom-Json } catch { $paint = $null }
                if (-not ($paint -and $paint.rendered)) { Start-Sleep -Milliseconds 250 }
            }
            if (-not ($paint -and $paint.rendered)) { throw 'The page did not render the application.' }
            $results += ConvertTo-StartupRun $run ($windowAt - $started).TotalMilliseconds $startedMs $paint
        } finally {
            Stop-ProcessTree $process.Id
            $process.WaitForExit(5000) | Out-Null
            Start-Sleep -Milliseconds 800
        }
    }
} finally {
    Remove-MeasureFolder $work
}

function Get-Median([double[]]$Values) {
    $sorted = $Values | Sort-Object
    $middle = [int][math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2) { $sorted[$middle] } else { ($sorted[$middle - 1] + $sorted[$middle]) / 2 }
}
$summary = [pscustomobject]@{
    Runs           = $Runs
    WindowMedianMs = Get-Median $results.WindowMs
    FcpMedianMs    = Get-Median $results.FcpMs
    LcpMedianMs    = Get-Median $results.LcpMs
    LcpFirstRunMs  = $results[0].LcpMs
    LcpMaxMs       = ($results.LcpMs | Measure-Object -Maximum).Maximum
    BudgetMs       = $BudgetMs
}
if ($Json) {
    [pscustomobject]@{ runs = $results; summary = $summary } | ConvertTo-Json -Depth 4
} else {
    $results | Format-Table -AutoSize | Out-String | Write-Host
    $summary | Format-List | Out-String | Write-Host
}
if ($summary.LcpMedianMs -ge $BudgetMs) {
    Write-Error "Median time to content is $($summary.LcpMedianMs) ms, over the $BudgetMs ms budget."
    exit 1
}
