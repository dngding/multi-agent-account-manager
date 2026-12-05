[CmdletBinding()]
param(
    [string]$RepositoryRoot = "",
    [string]$BaselinePath = "",
    [string]$OutputDirectory = "",
    [string]$TargetTag = "latest",
    [switch]$SkipFetch,
    [switch]$SkipRelease,
    [switch]$FailOnDrift
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version 2.0

if ([string]::IsNullOrWhiteSpace($RepositoryRoot)) {
    $RepositoryRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
} else {
    $RepositoryRoot = (Resolve-Path -LiteralPath $RepositoryRoot).Path
}

if ([string]::IsNullOrWhiteSpace($BaselinePath)) {
    $BaselinePath = Join-Path $RepositoryRoot "upstream-baseline.json"
} else {
    $BaselinePath = (Resolve-Path -LiteralPath $BaselinePath).Path
}

if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    $OutputDirectory = Join-Path $RepositoryRoot ".upstream-drift"
}
$OutputDirectory = [IO.Path]::GetFullPath(
    $(if ([IO.Path]::IsPathRooted($OutputDirectory)) {
        $OutputDirectory
    } else {
        Join-Path $RepositoryRoot $OutputDirectory
    })
)
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null

function Invoke-Git {
    param(
        [Parameter(Mandatory = $true)]
        [string[]]$Arguments,
        [switch]$AllowFailure
    )

    $previousErrorActionPreference = $ErrorActionPreference
    try {
        # Git writes normal progress to stderr. Capture it without letting
        # ErrorActionPreference turn a successful native command into an error.
        $ErrorActionPreference = "Continue"
        $output = & git -C $RepositoryRoot -c core.quotepath=false @Arguments 2>&1
        $exitCode = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previousErrorActionPreference
    }
    if (-not $AllowFailure -and $exitCode -ne 0) {
        $detail = ($output | ForEach-Object { "$_" }) -join [Environment]::NewLine
        throw "git $($Arguments -join ' ') failed with exit code $exitCode.`n$detail"
    }
    return [pscustomobject]@{
        ExitCode = $exitCode
        Output = @($output | ForEach-Object { "$_" })
    }
}

function Normalize-RemoteUrl {
    param([string]$Url)

    $value = $Url.Trim().TrimEnd("/")
    if ($value.EndsWith(".git", [StringComparison]::OrdinalIgnoreCase)) {
        $value = $value.Substring(0, $value.Length - 4)
    }
    if ($value -match "^git@github\.com:(.+)$") {
        $value = "https://github.com/$($Matches[1])"
    }
    return $value.ToLowerInvariant()
}

function Find-OrAddUpstreamRemote {
    param([string]$UpstreamUrl)

    $remoteResult = Invoke-Git -Arguments @("remote")
    foreach ($name in $remoteResult.Output) {
        if ([string]::IsNullOrWhiteSpace($name)) {
            continue
        }
        $urlResult = Invoke-Git -Arguments @("remote", "get-url", $name) -AllowFailure
        if ($urlResult.ExitCode -eq 0 -and
            (Normalize-RemoteUrl -Url ($urlResult.Output -join "")) -eq
            (Normalize-RemoteUrl -Url $UpstreamUrl)) {
            return $name
        }
    }

    $addResult = Invoke-Git -Arguments @("remote", "add", "upstream", $UpstreamUrl) -AllowFailure
    if ($addResult.ExitCode -ne 0) {
        throw "No git remote points at $UpstreamUrl, and adding one named 'upstream' failed.`n$($addResult.Output -join [Environment]::NewLine)"
    }
    return "upstream"
}

function Get-StableTagObjects {
    param([string[]]$TagNames)

    $objects = @()
    foreach ($name in $TagNames) {
        if ($name -notmatch "^v(?<major>\d+)\.(?<minor>\d+)\.(?<patch>\d+)$") {
            continue
        }
        $objects += [pscustomobject]@{
            Name = $name
            Version = [version]::new(
                [int]$Matches["major"],
                [int]$Matches["minor"],
                [int]$Matches["patch"]
            )
        }
    }
    return @($objects | Sort-Object -Property Version -Descending)
}

function ConvertTo-MarkdownCell {
    param([AllowNull()][string]$Value)
    if ($null -eq $Value) {
        return ""
    }
    return (($Value -replace "\|", "\|") -replace "`r?`n", " ")
}

function Get-OptionalRelease {
    param([string]$Repository)

    $result = [ordered]@{
        checked = $false
        tag = $null
        name = $null
        url = $null
        publishedAt = $null
        prerelease = $null
        error = $null
    }

    if ($SkipRelease) {
        $result.error = "release check skipped"
        return [pscustomobject]$result
    }

    $release = $null
    $errors = @()
    $gh = Get-Command gh -ErrorAction SilentlyContinue
    if ($gh) {
        $raw = & gh api "repos/$Repository/releases/latest" 2>&1
        $exitCode = $LASTEXITCODE
        if ($exitCode -eq 0) {
            try {
                $release = (($raw | ForEach-Object { "$_" }) -join [Environment]::NewLine) | ConvertFrom-Json
            } catch {
                $errors += "Could not parse GitHub CLI release response: $($_.Exception.Message)"
            }
        } else {
            $errors += (($raw | ForEach-Object { "$_" }) -join [Environment]::NewLine)
        }
    }

    if ($null -eq $release) {
        try {
            if ($PSVersionTable.PSVersion.Major -le 5) {
                [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
            }
            $headers = @{
                "Accept" = "application/vnd.github+json"
                "User-Agent" = "maam-upstream-drift"
            }
            $token = if ($env:GH_TOKEN) { $env:GH_TOKEN } else { $env:GITHUB_TOKEN }
            if (-not [string]::IsNullOrWhiteSpace($token)) {
                $headers["Authorization"] = "Bearer $token"
            }
            $release = Invoke-RestMethod `
                -Uri "https://api.github.com/repos/$Repository/releases/latest" `
                -Headers $headers `
                -Method Get `
                -TimeoutSec 20
        } catch {
            $errors += "GitHub REST release check failed: $($_.Exception.Message)"
        }
    }

    if ($null -eq $release) {
        $result.error = ($errors -join [Environment]::NewLine)
        return [pscustomobject]$result
    }

    try {
        $result.checked = $true
        $result.tag = $release.tag_name
        $result.name = $release.name
        $result.url = $release.html_url
        $result.publishedAt = $release.published_at
        $result.prerelease = [bool]$release.prerelease
    } catch {
        $result.error = "Could not read GitHub release fields: $($_.Exception.Message)"
    }
    return [pscustomobject]$result
}

$baseline = Get-Content -LiteralPath $BaselinePath -Raw -Encoding UTF8 | ConvertFrom-Json
if ($baseline.schemaVersion -ne 1) {
    throw "Unsupported upstream-baseline schemaVersion: $($baseline.schemaVersion)"
}
if ([string]::IsNullOrWhiteSpace($baseline.upstream.url) -or
    [string]::IsNullOrWhiteSpace($baseline.upstream.commit) -or
    [string]::IsNullOrWhiteSpace($baseline.upstream.tag)) {
    throw "upstream-baseline.json is missing upstream url, tag, or commit."
}

$upstreamRemote = Find-OrAddUpstreamRemote -UpstreamUrl $baseline.upstream.url
if (-not $SkipFetch) {
    $fetch = Invoke-Git -Arguments @("fetch", "--force", "--tags", $upstreamRemote) -AllowFailure
    if ($fetch.ExitCode -ne 0) {
        throw "Could not fetch $upstreamRemote.`n$($fetch.Output -join [Environment]::NewLine)"
    }
    $remoteTagResult = Invoke-Git -Arguments @("ls-remote", "--tags", "--refs", $upstreamRemote, "refs/tags/v*")
    $remoteTagNames = @(
        foreach ($line in $remoteTagResult.Output) {
            if ($line -match "refs/tags/(?<tag>v[^`t ]+)$") {
                $Matches["tag"]
            }
        }
    )
    $tags = @(Get-StableTagObjects -TagNames $remoteTagNames)
} else {
    $localTagResult = Invoke-Git -Arguments @("tag", "--list", "v*")
    $tags = @(Get-StableTagObjects -TagNames $localTagResult.Output)
}

if ($tags.Count -eq 0) {
    throw "No stable vX.Y.Z tags were found. Fetch upstream tags first or omit -SkipFetch."
}

$selected = $null
if ($TargetTag -eq "latest") {
    $selected = $tags[0]
} else {
    foreach ($tag in $tags) {
        if ($tag.Name -eq $TargetTag) {
            $selected = $tag
            break
        }
    }
}
if ($null -eq $selected) {
    throw "Stable upstream tag '$TargetTag' was not found."
}

$baseVersionMatch = [regex]::Match($baseline.upstream.tag, "^v(?<version>\d+\.\d+\.\d+)$")
if (-not $baseVersionMatch.Success) {
    throw "Baseline tag '$($baseline.upstream.tag)' is not a stable vX.Y.Z tag."
}
$baseVersion = [version]$baseVersionMatch.Groups["version"].Value
if ($selected.Version -lt $baseVersion) {
    throw "Selected tag $($selected.Name) is older than baseline $($baseline.upstream.tag)."
}

$targetCommitResult = Invoke-Git -Arguments @("rev-list", "-n", "1", $selected.Name)
$targetCommit = ($targetCommitResult.Output -join "").Trim()
$baselineCommitResult = Invoke-Git -Arguments @("rev-parse", "--verify", "$($baseline.upstream.commit)^{commit}")
$baselineCommit = ($baselineCommitResult.Output -join "").Trim()

$hasDrift = ($selected.Name -ne $baseline.upstream.tag) -or ($targetCommit -ne $baselineCommit)
$changedFiles = @()
$commitCount = 0
$commitSubjects = @()
$shortStatResult = Invoke-Git -Arguments @("diff", "--shortstat", "$baselineCommit..$targetCommit") -AllowFailure
$shortStat = ($shortStatResult.Output -join " ").Trim()

if ($hasDrift) {
    $nameStatus = Invoke-Git -Arguments @("diff", "--name-status", "--find-renames", "$baselineCommit..$targetCommit")
    foreach ($line in $nameStatus.Output) {
        if ([string]::IsNullOrWhiteSpace($line)) {
            continue
        }
        $parts = $line.Split([char]9)
        $status = $parts[0]
        $path = $parts[$parts.Length - 1]
        $changedFiles += [pscustomobject]@{
            status = $status
            path = $path
        }
    }

    $countResult = Invoke-Git -Arguments @("rev-list", "--count", "$baselineCommit..$targetCommit")
    $commitCount = [int](($countResult.Output -join "").Trim())
    $logResult = Invoke-Git -Arguments @("log", "--no-merges", "--format=%h%x09%s", "-n", "50", "$baselineCommit..$targetCommit")
    $commitSubjects = @($logResult.Output | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
}

$highConflict = @($baseline.highConflictFiles)
$highConflictChanged = @(
    $changedFiles |
        Where-Object { $highConflict -contains $_.path } |
        ForEach-Object { $_.path }
)
$otherChanged = @(
    $changedFiles |
        Where-Object { $highConflict -notcontains $_.path } |
        ForEach-Object { $_.path }
)

$release = Get-OptionalRelease -Repository $baseline.upstream.repository
$releaseTagDrift = $false
if ($release.checked -and $release.tag -match "^v(?<version>\d+\.\d+\.\d+)$") {
    $releaseVersion = [version]$Matches["version"]
    if ($releaseVersion -gt $baseVersion) {
        $releaseTagDrift = $true
    }
}
$hasDrift = $hasDrift -or $releaseTagDrift
$generatedAt = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
$report = [ordered]@{
    schemaVersion = 1
    generatedAt = $generatedAt
    baseline = [ordered]@{
        tag = $baseline.upstream.tag
        commit = $baselineCommit
        adaptedCommit = $baseline.adaptation.commit
    }
    target = [ordered]@{
        tag = $selected.Name
        version = $selected.Version.ToString()
        commit = $targetCommit
    }
    latestRelease = $release
    hasDrift = $hasDrift
    releaseTagDrift = $releaseTagDrift
    commitCount = $commitCount
    shortStat = $shortStat
    changedFileCount = $changedFiles.Count
    highConflictChanged = $highConflictChanged
    otherChanged = $otherChanged
    changedFiles = $changedFiles
    recentCommits = $commitSubjects
}

$jsonPath = Join-Path $OutputDirectory "upstream-drift.json"
$markdownPath = Join-Path $OutputDirectory "upstream-drift.md"
$report | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $jsonPath -Encoding UTF8

$statusLine = if ($hasDrift) {
    "New upstream version detected: $($selected.Name)"
} else {
    "Upstream baseline is current: $($selected.Name)"
}

$markdown = New-Object System.Collections.Generic.List[string]
$markdown.Add("# Upstream drift report")
$markdown.Add("")
$markdown.Add($statusLine)
$markdown.Add("")
$markdown.Add("| Field | Value |")
$markdown.Add("| --- | --- |")
$markdown.Add("| Generated | $generatedAt |")
$markdown.Add("| Baseline | $($baseline.upstream.tag) / ``$baselineCommit`` |")
$markdown.Add("| Target | $($selected.Name) / ``$targetCommit`` |")
$markdown.Add("| New commits | $commitCount |")
$markdown.Add("| Diff | $(ConvertTo-MarkdownCell -Value $shortStat) |")
if ($release.checked) {
    $markdown.Add("| Latest GitHub release | $(ConvertTo-MarkdownCell -Value $release.tag) |")
} elseif ($release.error) {
    $markdown.Add("| Latest GitHub release | unavailable: $(ConvertTo-MarkdownCell -Value $release.error) |")
} else {
    $markdown.Add("| Latest GitHub release | not checked |")
}
$markdown.Add("")
$markdown.Add("## High-conflict files")
$markdown.Add("")
if ($highConflictChanged.Count -eq 0) {
    $markdown.Add("No baseline high-conflict file changed.")
} else {
    foreach ($path in $highConflictChanged) {
        $markdown.Add("- ``$path``")
    }
}
$markdown.Add("")
$markdown.Add("## Other changed files")
$markdown.Add("")
if ($otherChanged.Count -eq 0) {
    $markdown.Add("None.")
} else {
    $previewCount = [Math]::Min($otherChanged.Count, 80)
    for ($index = 0; $index -lt $previewCount; $index++) {
        $markdown.Add("- ``$($otherChanged[$index])``")
    }
    if ($otherChanged.Count -gt $previewCount) {
        $markdown.Add("- ... $($otherChanged.Count - $previewCount) more; see JSON report.")
    }
}
$markdown.Add("")
$markdown.Add("## Recent commits")
$markdown.Add("")
if ($commitSubjects.Count -eq 0) {
    $markdown.Add("None.")
} else {
    foreach ($subject in $commitSubjects) {
        $markdown.Add("- $(ConvertTo-MarkdownCell -Value $subject)")
    }
}
$markdown.Add("")
$markdown.Add("## Next commands")
$markdown.Add("")
$markdown.Add('```powershell')
if ($hasDrift) {
    $markdown.Add(".\scripts\sync-upstream.ps1 -TargetTag $($selected.Name)")
} else {
    $markdown.Add(".\scripts\check-upstream-drift.ps1 -SkipFetch")
}
$markdown.Add('```')
$markdown.Add("")
$markdown.Add("The scripts never push branches or modify the production installation.")
$markdown | Set-Content -LiteralPath $markdownPath -Encoding UTF8

Write-Output "JSON=$jsonPath"
Write-Output "MARKDOWN=$markdownPath"
Write-Output "HAS_DRIFT=$($hasDrift.ToString().ToLowerInvariant())"
Write-Output "BASELINE_TAG=$($baseline.upstream.tag)"
Write-Output "TARGET_TAG=$($selected.Name)"
Write-Output "TARGET_COMMIT=$targetCommit"
Write-Output "HIGH_CONFLICT_COUNT=$($highConflictChanged.Count)"

if ($FailOnDrift -and $hasDrift) {
    exit 2
}
