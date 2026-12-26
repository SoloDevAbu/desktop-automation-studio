<#
.SYNOPSIS
  Reports the size of the release executable and the NSIS installer against their budgets.
.DESCRIPTION
  Build first:  pnpm tauri build --bundles nsis
  Budgets: installer <= 10 MB (docs/PLAN.md), executable <= 12 MB (tripwire, see release.yml).
  Exits 1 when a budget is exceeded. The POSIX twin used by CI is scripts/release-sizes.sh.
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\measure-size.ps1
#>
[CmdletBinding()]
param(
    [string]$TargetDir,
    [double]$InstallerBudgetMB = 10,
    [double]$ExeBudgetMB = 12,
    [switch]$Json
)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"
if (-not $TargetDir) { $TargetDir = Join-Path $script:RepoRoot 'target' }

$rows = @()
$exe = Join-Path $TargetDir "release\$script:ExeName.exe"
if (Test-Path $exe) {
    $rows += [pscustomobject]@{ Kind = 'executable'; File = $exe; Bytes = (Get-Item $exe).Length; BudgetMB = $ExeBudgetMB }
}
$bundle = Join-Path $TargetDir 'release\bundle'
if (Test-Path $bundle) {
    Get-ChildItem $bundle -Recurse -File -Include '*-setup.exe', '*.msi' | ForEach-Object {
        $rows += [pscustomobject]@{ Kind = 'installer'; File = $_.FullName; Bytes = $_.Length; BudgetMB = $InstallerBudgetMB }
    }
}
if (-not $rows) { throw "Nothing to measure under $TargetDir. Build first: pnpm tauri build --bundles nsis" }

$over = $false
$report = foreach ($row in $rows) {
    $isOver = $row.Bytes -gt $row.BudgetMB * 1MB
    if ($isOver) { $over = $true }
    [pscustomobject]@{
        Kind   = $row.Kind
        File   = Split-Path $row.File -Leaf
        Size   = Format-MB $row.Bytes
        Bytes  = $row.Bytes
        Budget = '{0} MB' -f $row.BudgetMB
        Result = if ($isOver) { 'OVER' } else { 'ok' }
    }
}
if ($Json) { $report | ConvertTo-Json } else { $report | Format-Table -AutoSize | Out-String | Write-Host }
if ($over) { Write-Error 'A size budget is exceeded.'; exit 1 }
