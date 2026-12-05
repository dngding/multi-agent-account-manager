[CmdletBinding()]
param(
    [string]$RepositoryRoot = "",
    [string]$BaselinePath = "",
    [string]$TargetTag = "latest",
    [string]$BranchName = "",
    [string]$WorktreePath = "",
    [string]$OutputDirectory = "",
    [switch]$SkipFetch,
    [switch]$ReportOnly,
    [switch]$ApplyPatch,
    [switch]$AllowDirty
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version 2.0

if ([string]::IsNullOrWhiteSpace($RepositoryRoot)) {
    $RepositoryRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
} else {
    $RepositoryRoot = (Resolve-Path -LiteralPath $RepositoryRoot).Path
}

$baselinePath = if ([string]::IsNullOrWhiteSpace($BaselinePath)) {
    Join-Path $RepositoryRoot "upstream-baseline.json"
} else {
    (Resolve-Path -LiteralPath $BaselinePath).Path
}

$status = & git -C $RepositoryRoot status --porcelain
if ($LASTEXITCODE -ne 0) {
    throw "Could not read git status."
}
if (-not $AllowDirty -and @($status).Count -gt 0) {
    throw "The repository has uncommitted changes. Commit them or pass -AllowDirty."
}

if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    $OutputDirectory = Join-Path $RepositoryRoot ".upstream-sync"
}
$OutputDirectory = [IO.Path]::GetFullPath(
    $(if ([IO.Path]::IsPathRooted($OutputDirectory)) {
        $OutputDirectory
    } else {
        Join-Path $RepositoryRoot $OutputDirectory
    })
)
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null

$checkScript = Join-Path $PSScriptRoot "check-upstream-drift.ps1"
& $checkScript `
    -RepositoryRoot $RepositoryRoot `
    -BaselinePath $baselinePath `
    -OutputDirectory $OutputDirectory `
    -TargetTag $TargetTag `
    -SkipFetch:$SkipFetch `
    -SkipRelease
if ($LASTEXITCODE -ne 0) {
    throw "Upstream drift check failed with exit code $LASTEXITCODE."
}

$driftPath = Join-Path $OutputDirectory "upstream-drift.json"
$drift = Get-Content -LiteralPath $driftPath -Raw -Encoding UTF8 | ConvertFrom-Json
if (-not [bool]$drift.hasDrift) {
    Write-Output "No upstream drift. Baseline and target are both $($drift.target.tag)."
    exit 0
}

$targetTag = $drift.target.tag
$patchPath = Join-Path $OutputDirectory "proxy-gate-adaptation-$targetTag.patch"
$headResult = & git -C $RepositoryRoot rev-parse HEAD
if ($LASTEXITCODE -ne 0) {
    throw "Could not resolve the current adaptation HEAD."
}
$adaptationHead = ($headResult -join "").Trim()

& git -C $RepositoryRoot diff --binary --full-index --output=$patchPath "$($drift.baseline.commit)..$adaptationHead"
if ($LASTEXITCODE -ne 0) {
    throw "Could not generate the adaptation patch."
}

Write-Output "DRIFT_TARGET=$targetTag"
Write-Output "PATCH=$patchPath"
Write-Output "ADAPTATION_HEAD=$adaptationHead"

if ($ReportOnly) {
    Write-Output "REPORT_ONLY=true"
    exit 0
}

if ([string]::IsNullOrWhiteSpace($WorktreePath)) {
    $WorktreePath = Join-Path (Split-Path -Parent $RepositoryRoot) "upstream-sync-$targetTag"
}
$WorktreePath = [IO.Path]::GetFullPath(
    $(if ([IO.Path]::IsPathRooted($WorktreePath)) {
        $WorktreePath
    } else {
        Join-Path $RepositoryRoot $WorktreePath
    })
)

$branchName = if ([string]::IsNullOrWhiteSpace($BranchName)) {
    "integration/proxy-gate-$targetTag"
} else {
    $BranchName
}
& git -C $RepositoryRoot show-ref --verify --quiet "refs/heads/$branchName"
$branchExit = $LASTEXITCODE

if (Test-Path -LiteralPath $WorktreePath) {
    $registered = & git -C $RepositoryRoot worktree list --porcelain
    if ($LASTEXITCODE -ne 0) {
        throw "Could not inspect registered git worktrees."
    }
    $registeredPaths = @(
        foreach ($line in $registered) {
            if ($line -match "^worktree (?<path>.+)$") {
                [IO.Path]::GetFullPath($Matches["path"]).TrimEnd("\", "/")
            }
        }
    )
    $normalizedTarget = $WorktreePath.TrimEnd("\", "/")
    $isRegistered = @(
        $registeredPaths |
            Where-Object { $_.Equals($normalizedTarget, [StringComparison]::OrdinalIgnoreCase) }
    ).Count -gt 0
    if (-not $isRegistered) {
        throw "Target path exists and is not a registered worktree: $WorktreePath"
    }
    $currentBranch = (& git -C $WorktreePath branch --show-current).Trim()
    if ($LASTEXITCODE -ne 0 -or $currentBranch -ne $branchName) {
        throw "Registered worktree is on '$currentBranch', expected '$branchName'."
    }
    Write-Output "WORKTREE_REUSED=$WorktreePath"
} else {
    if ($branchExit -eq 0) {
        & git -C $RepositoryRoot worktree add $WorktreePath $branchName
    } else {
        & git -C $RepositoryRoot worktree add -b $branchName $WorktreePath $targetTag
    }
    if ($LASTEXITCODE -ne 0) {
        throw "Could not create isolated upstream worktree."
    }
    Write-Output "WORKTREE_CREATED=$WorktreePath"
}

Write-Output "BRANCH=$branchName"

if ($ApplyPatch) {
    & git -C $WorktreePath apply --3way --index $patchPath
    $applyExit = $LASTEXITCODE
    if ($applyExit -eq 0) {
        Write-Output "PATCH_APPLIED=clean"
    } else {
        Write-Output "PATCH_APPLIED=conflict"
        Write-Output "Resolve conflicts in $WorktreePath. The script did not commit or push."
        exit 3
    }
}

Write-Output "NO_PUSH=true"
Write-Output "NO_INSTALL_CHANGE=true"
