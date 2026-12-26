# Tests the helpers in scripts/lib/common.ps1 that can be tested without starting anything.
#
#   powershell -ExecutionPolicy Bypass -File scripts\tests\common.tests.ps1     (or: pwsh ...)
$ErrorActionPreference = 'Stop'
. (Join-Path (Join-Path (Join-Path $PSScriptRoot '..') 'lib') 'common.ps1')

$script:failures = 0
function Assert-Same([string]$Name, $Actual, $Expected) {
    $a = @($Actual) -join ','
    $e = @($Expected) -join ','
    if ($a -eq $e) { Write-Host "ok    $Name" } else { Write-Host "FAIL  ${Name}: expected [$e], got [$a]"; $script:failures++ }
}
function New-Row([int]$Id, [int]$Parent, $Created) {
    [pscustomobject]@{ ProcessId = $Id; ParentProcessId = $Parent; CreationDate = $Created }
}

$t = Get-Date '2026-01-01T10:00:00'
$processes = @(
    (New-Row 4 0 $t.AddDays(-3)),                 # System
    (New-Row 500 4 $t.AddDays(-3)),
    (New-Row 1000 500 $t),                        # the application
    (New-Row 1010 1000 $t.AddSeconds(1)),         # its webview
    (New-Row 1011 1010 $t.AddSeconds(2)),         # a renderer under the webview
    (New-Row 1012 1000 $t),                       # created in the same instant: still a child
    # An unrelated program that has been running for a day. Its parent exited long ago and the
    # application was later given that parent's id.
    (New-Row 2000 1000 $t.AddDays(-1)),
    (New-Row 2001 2000 $t.AddHours(-23)),         # and its own child
    (New-Row 3000 1010 $t.AddMinutes(-5)),        # same, one level down
    (New-Row 4000 1000 $null),                    # creation time unknown: not taken on trust
    (New-Row 5000 4321 $t.AddSeconds(3))          # somebody else's process
)

Assert-Same 'children created after their parent are in the tree' `
    ((Select-ProcessTreeIds $processes 1000) | Sort-Object) @(1000, 1010, 1011, 1012)
Assert-Same 'a process older than the root is not its child, nor are its children' `
    (@(2000, 2001, 3000, 4000) | Where-Object { (Select-ProcessTreeIds $processes 1000) -contains $_ }) @()
Assert-Same 'a subtree starts at the given root' ((Select-ProcessTreeIds $processes 1010) | Sort-Object) @(1010, 1011)
Assert-Same 'a root that does not exist has no tree' (Select-ProcessTreeIds $processes 9999) @()
Assert-Same 'a process that is its own parent does not loop' `
    (Select-ProcessTreeIds @((New-Row 7 7 $t)) 7) @(7)

$paint = [pscustomobject]@{ origin = 1000300.0; fcp = 410.4; lcp = 520.2 }
$run = ConvertTo-StartupRun 1 48.3 1000000 $paint
Assert-Same 'a start-up run counts from the process start' @($run.WindowMs, $run.PageMs, $run.FcpMs, $run.LcpMs) @(48, 300, 710, 820)
foreach ($case in @(
        @{ Name = 'largest contentful paint'; Paint = [pscustomobject]@{ origin = 1000300.0; fcp = 410.4; lcp = $null } },
        @{ Name = 'first contentful paint'; Paint = [pscustomobject]@{ origin = 1000300.0; fcp = $null; lcp = 520.2 } },
        # What ConvertFrom-Json gives when the page left the field out altogether.
        @{ Name = 'largest contentful paint'; Paint = ('{"origin":1000300,"fcp":410.4}' | ConvertFrom-Json) }
    )) {
    $message = ''
    try { [void](ConvertTo-StartupRun 2 48 1000000 $case.Paint) } catch { $message = "$_" }
    Assert-Same "a run without a $($case.Name) is an error, not a fast run" ($message -like "Run 2: the page reported no $($case.Name)*") $true
}

$folder = New-MeasureFolder
Assert-Same 'a measurement folder is created' (Test-Path $folder) $true
Remove-MeasureFolder $folder
Assert-Same 'and removed again' (Test-Path $folder) $false
$other = Join-Path ([System.IO.Path]::GetTempPath()) ("keep-me-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $other | Out-Null
$refused = $false
try { Remove-MeasureFolder $other } catch { $refused = $true }
Assert-Same 'a folder that is not a measurement folder is not deleted' @($refused, (Test-Path $other)) @($true, $true)
Remove-Item -LiteralPath $other

if ($script:failures) { Write-Host "$($script:failures) case(s) failed"; exit 1 }
Write-Host 'common.ps1 behaves as intended'
