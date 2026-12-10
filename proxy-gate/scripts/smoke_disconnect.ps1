param(
    [string]$Exe = "target\x86_64-pc-windows-msvc\release\proxy-gate.exe",
    [string]$Pythonw = "",
    [int]$MockPort = 37982,
    [int]$GatePort = 19100
)

$ErrorActionPreference = "Stop"
$gateRoot = Split-Path -Parent $PSScriptRoot
$repoRoot = Split-Path -Parent $gateRoot
$exePath = if ([IO.Path]::IsPathRooted($Exe)) {
    (Resolve-Path -LiteralPath $Exe).Path
} else {
    (Resolve-Path -LiteralPath (Join-Path $gateRoot $Exe)).Path
}
$smoke = Join-Path $repoRoot "acceptance-artifacts\windows-disconnect-acceptance"
New-Item -ItemType Directory -Path $smoke -Force | Out-Null

$mockScript = Join-Path $gateRoot "scripts\mock_socks5.py"
$workBuddyPythonw = Join-Path $env:USERPROFILE ".workbuddy\binaries\python\envs\default\Scripts\pythonw.exe"
if ($Pythonw) {
    $pythonw = (Resolve-Path -LiteralPath $Pythonw).Path
} elseif (Test-Path -LiteralPath $workBuddyPythonw) {
    $pythonw = $workBuddyPythonw
} else {
    $pythonwCommand = Get-Command pythonw.exe -ErrorAction SilentlyContinue
    $pythonCommand = Get-Command python.exe -ErrorAction SilentlyContinue
    if ($pythonwCommand -and $pythonwCommand.Source -notmatch "\\WindowsApps\\") {
        $pythonw = $pythonwCommand.Source
    } elseif ($pythonCommand) {
        $pythonw = $pythonCommand.Source
    } else {
        throw "Neither pythonw.exe nor python.exe was found on PATH."
    }
}

$mockProcess = $null
$gateProcess = $null
$first = $null
$held = $null
$blocked = $null
$controlPath = $null

function Write-Utf8NoBom {
    param([string]$Path, [string]$Content)
    [IO.File]::WriteAllText($Path, $Content, [Text.UTF8Encoding]::new($false))
}

function Assert-FreePort {
    param([int]$Port)
    $listener = $null
    try {
        $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $Port)
        $listener.Start()
    } catch {
        throw "Port $Port is already in use"
    } finally {
        if ($listener) {
            $listener.Stop()
        }
    }
}

function Wait-TcpListener {
    param([int]$Port, [int]$TimeoutSeconds = 8)
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    do {
        Start-Sleep -Milliseconds 200
        $client = [System.Net.Sockets.TcpClient]::new()
        try {
            $client.Connect("127.0.0.1", $Port)
            return $true
        } catch {
        } finally {
            $client.Close()
        }
    } until ((Get-Date) -gt $deadline)
    return $false
}

function Open-GateConnection {
    $client = [System.Net.Sockets.TcpClient]::new()
    $client.ReceiveTimeout = 5000
    $client.Connect("127.0.0.1", $GatePort)
    $stream = $client.GetStream()
    $request = [Text.Encoding]::ASCII.GetBytes("CONNECT example.test:443 HTTP/1.1`r`nHost: example.test:443`r`n`r`n")
    $stream.Write($request, 0, $request.Length)
    $bytes = [Collections.Generic.List[byte]]::new()
    while ($true) {
        $value = $stream.ReadByte()
        if ($value -lt 0) {
            break
        }
        $bytes.Add([byte]$value)
        if ($bytes.Count -ge 4 -and
            $bytes[$bytes.Count - 4] -eq 13 -and
            $bytes[$bytes.Count - 3] -eq 10 -and
            $bytes[$bytes.Count - 2] -eq 13 -and
            $bytes[$bytes.Count - 1] -eq 10) {
            break
        }
    }
    return [pscustomobject]@{
        Client = $client
        Stream = $stream
        Header = [Text.Encoding]::ASCII.GetString($bytes.ToArray())
    }
}

function Assert-TunnelEcho {
    param($Connection)
    $ping = [Text.Encoding]::ASCII.GetBytes("ping")
    $Connection.Stream.Write($ping, 0, $ping.Length)
    $pong = New-Object byte[] 4
    $offset = 0
    while ($offset -lt 4) {
        $read = $Connection.Stream.Read($pong, $offset, 4 - $offset)
        if ($read -le 0) {
            break
        }
        $offset += $read
    }
    if ($offset -ne 4 -or [Text.Encoding]::ASCII.GetString($pong) -ne "pong") {
        throw "Tunnel echo failed: read=$offset bytes=$([BitConverter]::ToString($pong))"
    }
}

try {
    Assert-FreePort -Port $MockPort
    Assert-FreePort -Port $GatePort

    $sidecar = @"
proxies:
  - name: fixed
    type: ss
    server: mock.example.invalid
    port: 443
    cipher: aes-128-gcm
    password: acceptance
listeners:
  - name: smoke
    type: socks
    listen: 127.0.0.1
    port: $MockPort
    proxy: fixed
"@
    $pool = Join-Path $smoke "sidecar.yaml"
    Write-Utf8NoBom -Path $pool -Content $sidecar

    $mockOut = Join-Path $smoke "mock.out.log"
    $mockErr = Join-Path $smoke "mock.err.log"
    $mockProcess = Start-Process -FilePath $pythonw -ArgumentList @($mockScript, "--port", "$MockPort") -WindowStyle Hidden -RedirectStandardOutput $mockOut -RedirectStandardError $mockErr -PassThru
    if (-not (Wait-TcpListener -Port $MockPort)) {
        throw "Mock SOCKS5 proxy did not start"
    }

    $config = Join-Path $smoke "proxy-gate.json"
    if (Test-Path -LiteralPath $config) {
        Remove-Item -LiteralPath $config -Force
    }
    & $exePath --config $config inspect --pool $pool --json | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "proxy-gate inspect failed"
    }

    $parsedConfig = Get-Content -LiteralPath $config -Raw -Encoding UTF8 | ConvertFrom-Json
    $parsedConfig.healthIntervalSeconds = 1
    $parsedConfig.portStart = $GatePort
    $parsedConfig.portEnd = $GatePort
    Write-Utf8NoBom -Path $config -Content ($parsedConfig | ConvertTo-Json -Depth 8)

    & $exePath --config $config assign smoke-user "socks5:$MockPort" | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "proxy-gate assign failed"
    }

    $gateOut = Join-Path $smoke "gate.out.log"
    $gateErr = Join-Path $smoke "gate.err.log"
    $gateProcess = Start-Process -FilePath $exePath -ArgumentList @("--config", $config, "run") -WindowStyle Hidden -RedirectStandardOutput $gateOut -RedirectStandardError $gateErr -PassThru

    $statusPath = Join-Path $smoke "proxy-gate-status.json"
    $controlPath = Join-Path $smoke "proxy-gate-control.json"
    $statusDeadline = (Get-Date).AddSeconds(15)
    do {
        Start-Sleep -Milliseconds 250
        $ready = (Test-Path -LiteralPath $statusPath) -and (Test-Path -LiteralPath $controlPath)
    } until ($ready -or (Get-Date) -gt $statusDeadline)
    if (-not $ready) {
        $gateError = if (Test-Path -LiteralPath $gateErr) {
            Get-Content -LiteralPath $gateErr -Raw
        } else {
            "(no stderr)"
        }
        throw "Proxy Gate did not publish status and control files. $gateError"
    }

    $control = Get-Content -LiteralPath $controlPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($control.protocolVersion -ne 1 -or
        $control.transport -ne "tcp-jsonl" -or
        $control.host -ne "127.0.0.1" -or
        $control.port -le 0 -or
        $control.port -gt 65535) {
        throw "Unexpected PGCP/1 descriptor"
    }

    $status = Get-Content -LiteralPath $statusPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if (-not $status.assignments[0].allowed) {
        throw "Initial assignment was blocked: $($status.assignments[0].error)"
    }

    $first = Open-GateConnection
    if (-not $first.Header.StartsWith("HTTP/1.1 200")) {
        throw "Expected 200, got: $($first.Header)"
    }
    Assert-TunnelEcho -Connection $first

    $held = Open-GateConnection
    if (-not $held.Header.StartsWith("HTTP/1.1 200")) {
        throw "Expected second 200 before disconnect, got: $($held.Header)"
    }

    Stop-Process -Id $mockProcess.Id -Force
    $mockProcess.WaitForExit(5000) | Out-Null
    if (-not $mockProcess.HasExited) {
        throw "Mock SOCKS5 proxy did not stop"
    }

    $blockedDeadline = (Get-Date).AddSeconds(15)
    do {
        Start-Sleep -Milliseconds 300
        $status = Get-Content -LiteralPath $statusPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $blockedState = -not $status.assignments[0].allowed
    } until ($blockedState -or (Get-Date) -gt $blockedDeadline)
    if (-not $blockedState) {
        throw "Assignment remained allowed after upstream disconnect"
    }
    if ($gateProcess.HasExited) {
        throw "Proxy Gate exited after upstream disconnect"
    }

    $blocked = Open-GateConnection
    if (-not $blocked.Header.StartsWith("HTTP/1.1 503")) {
        throw "Expected 503 after upstream disconnect, got: $($blocked.Header)"
    }

    $held.Stream.ReadTimeout = 3000
    try {
        $closed = $held.Stream.ReadByte()
    } catch {
        $closed = -1
    }
    if ($closed -ne -1) {
        throw "Existing tunnel was not closed after upstream disconnect"
    }

    "PASS initial=200 disconnect=503 active_connection=closed gate=running pgcp=1 no_direct_fallback=true"
} finally {
    if ($blocked -and $blocked.Client) {
        $blocked.Client.Close()
    }
    if ($held -and $held.Client) {
        $held.Client.Close()
    }
    if ($first -and $first.Client) {
        $first.Client.Close()
    }
    if ($gateProcess -and -not $gateProcess.HasExited) {
        Stop-Process -Id $gateProcess.Id -Force -ErrorAction SilentlyContinue
        $gateProcess.WaitForExit(5000) | Out-Null
    }
    if ($mockProcess -and -not $mockProcess.HasExited) {
        Stop-Process -Id $mockProcess.Id -Force -ErrorAction SilentlyContinue
        $mockProcess.WaitForExit(5000) | Out-Null
    }
    if ($controlPath -and (Test-Path -LiteralPath $controlPath)) {
        Remove-Item -LiteralPath $controlPath -Force
    }
}
