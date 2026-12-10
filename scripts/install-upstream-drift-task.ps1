[CmdletBinding()]
param(
    [ValidateSet("Install", "Status", "RunNow", "Uninstall")]
    [string]$Action = "Status",
    [string]$RepositoryRoot = "",
    [string]$TaskName = "MAAM-UpstreamDrift-Weekly",
    [ValidatePattern("^\d{2}:\d{2}$")]
    [string]$Time = "11:17"
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version 2.0

if ([string]::IsNullOrWhiteSpace($RepositoryRoot)) {
    $RepositoryRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
} else {
    $RepositoryRoot = (Resolve-Path -LiteralPath $RepositoryRoot).Path
}

$checkScript = Join-Path $RepositoryRoot "scripts\check-upstream-drift.ps1"
if (-not (Test-Path -LiteralPath $checkScript)) {
    throw "Missing drift checker: $checkScript"
}

$schtasks = Join-Path $env:SystemRoot "System32\schtasks.exe"
if (-not (Test-Path -LiteralPath $schtasks)) {
    throw "schtasks.exe was not found. This helper requires Windows."
}

if ($Action -eq "Install") {
    $powershell = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\powershell.exe"
    if (-not (Test-Path -LiteralPath $powershell)) {
        throw "Windows PowerShell was not found."
    }
    $outputDirectory = Join-Path $RepositoryRoot ".upstream-drift\latest"
    $taskCommand = (
        '"{0}" -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "{1}" ' +
        '-RepositoryRoot "{2}" -OutputDirectory "{3}" -TargetTag latest'
    ) -f $powershell, $checkScript, $RepositoryRoot, $outputDirectory

    & $schtasks /Create /TN $TaskName /SC WEEKLY /D MON /ST $Time /TR $taskCommand /F
    if ($LASTEXITCODE -ne 0) {
        throw "Could not create scheduled task $TaskName."
    }
    Write-Output "INSTALLED=$TaskName"
    Write-Output "SCHEDULE=weekly Monday $Time local time"
    Write-Output "REPORT=$outputDirectory"
    exit 0
}

if ($Action -eq "Status") {
    & $schtasks /Query /TN $TaskName /V /FO LIST
    if ($LASTEXITCODE -ne 0) {
        Write-Output "NOT_INSTALLED=$TaskName"
        exit 1
    }
    exit 0
}

if ($Action -eq "RunNow") {
    & $schtasks /Run /TN $TaskName
    if ($LASTEXITCODE -ne 0) {
        throw "Could not start scheduled task $TaskName."
    }
    Write-Output "STARTED=$TaskName"
    exit 0
}

if ($Action -eq "Uninstall") {
    & $schtasks /Delete /TN $TaskName /F
    if ($LASTEXITCODE -ne 0) {
        throw "Could not remove scheduled task $TaskName."
    }
    Write-Output "REMOVED=$TaskName"
    exit 0
}
