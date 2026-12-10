[CmdletBinding()]
param(
    [string]$RepositoryRoot = "",
    [switch]$InstallDependencies,
    [switch]$BuildInstaller,
    [switch]$SkipRust,
    [switch]$SkipInstaller
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version 2.0

if ([string]::IsNullOrWhiteSpace($RepositoryRoot)) {
    $RepositoryRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
} else {
    $RepositoryRoot = (Resolve-Path -LiteralPath $RepositoryRoot).Path
}

function Invoke-Native {
    param(
        [Parameter(Mandatory = $true)]
        [string]$WorkingDirectory,
        [Parameter(Mandatory = $true)]
        [string]$FilePath,
        [Parameter(Mandatory = $true)]
        [string[]]$Arguments
    )

    Write-Output "RUN: $FilePath $($Arguments -join ' ')"
    Push-Location $WorkingDirectory
    try {
        & $FilePath @Arguments
        $exitCode = $LASTEXITCODE
    } finally {
        Pop-Location
    }
    if ($exitCode -ne 0) {
        throw "$FilePath exited with code $exitCode."
    }
}

if ($InstallDependencies) {
    Invoke-Native -WorkingDirectory $RepositoryRoot -FilePath "npm" -Arguments @("ci")
}

Invoke-Native -WorkingDirectory $RepositoryRoot -FilePath "npm" -Arguments @("run", "build")
Invoke-Native -WorkingDirectory $RepositoryRoot -FilePath "npm" -Arguments @("run", "test:proxy-pool-watch")

if (-not $SkipRust) {
    Invoke-Native `
        -WorkingDirectory $RepositoryRoot `
        -FilePath "cargo" `
        -Arguments @(
            "test",
            "--manifest-path",
            "src-tauri/Cargo.toml",
            "--locked",
            "--lib",
            "--target",
            "x86_64-pc-windows-msvc"
        )
    Invoke-Native `
        -WorkingDirectory (Join-Path $RepositoryRoot "proxy-gate") `
        -FilePath "cargo" `
        -Arguments @("test", "--workspace", "--locked", "--target", "x86_64-pc-windows-msvc")
}

if ($BuildInstaller -and -not $SkipInstaller) {
    Invoke-Native `
        -WorkingDirectory $RepositoryRoot `
        -FilePath "npm" `
        -Arguments @(
            "run",
            "tauri",
            "--",
            "build",
            "--target",
            "x86_64-pc-windows-msvc",
            "--bundles",
            "nsis",
            "--ci"
        )

    $artifactRoot = Join-Path $RepositoryRoot ".release-artifacts"
    New-Item -ItemType Directory -Path $artifactRoot -Force | Out-Null
    $patterns = @(
        "src-tauri/target/x86_64-pc-windows-msvc/release/bundle/nsis/*-setup.exe",
        "src-tauri/target/x86_64-pc-windows-msvc/release/multi-agent-account-manager.exe",
        "proxy-gate/target/x86_64-pc-windows-msvc/release/proxy-gate.exe"
    )
    $rows = @()
    foreach ($pattern in $patterns) {
        $files = @(Get-ChildItem -Path (Join-Path $RepositoryRoot $pattern) -File -ErrorAction Stop)
        foreach ($file in $files) {
            $copyPath = Join-Path $artifactRoot $file.Name
            Copy-Item -LiteralPath $file.FullName -Destination $copyPath -Force
            $hash = (Get-FileHash -LiteralPath $copyPath -Algorithm SHA256).Hash.ToLowerInvariant()
            $rows += [pscustomobject]@{
                file = $file.Name
                size = $file.Length
                sha256 = $hash
            }
        }
    }
    $rows | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $artifactRoot "manifest.local.json") -Encoding UTF8
    Write-Output "ARTIFACTS=$artifactRoot"
}

Write-Output "VALIDATION=PASS"
