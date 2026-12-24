[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+$')][string]$Version,
    [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
Push-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
try {
    $params = @('-B', '-X', 'utf8', '-m', 'tools.publish', $Version)
    if ($DryRun) { $params += '--dry-run' }
    & python @params
    if ($LASTEXITCODE) { throw 'Release check or tag push failed. Inspect the message above.' }
} finally {
    Pop-Location
}
