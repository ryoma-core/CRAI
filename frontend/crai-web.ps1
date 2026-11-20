
param(
    [Parameter(Position = 0)]
    [ValidateSet("start", "stop", "status")]
    [string]$Action
)

$ErrorActionPreference = "Stop"

$Project = $PSScriptRoot
$HomeDir = if ($env:CRAI_HOME) { $env:CRAI_HOME } else { "C:\RYOMA-AI" }
$Runtime = Join-Path $HomeDir "runtime"

$PidFile = Join-Path $Runtime "crai-web.pid"
$LogFile = Join-Path $Runtime "crai-web.log"
$ErrorFile = Join-Path $Runtime "crai-web-error.log"

$Port = 5173
$Url = "http://127.0.0.1:$Port/"

New-Item -ItemType Directory -Force $Runtime | Out-Null

function Get-WebProcess {
    if (-not (Test-Path $PidFile)) {
        return $null
    }

    $savedPid = [int](Get-Content $PidFile -Raw)

    $process = Get-CimInstance Win32_Process `
        -Filter "ProcessId = $savedPid" `
        -ErrorAction SilentlyContinue

    if (-not $process) {
        Remove-Item $PidFile -Force
        return $null
    }

    if (
        $process.Name -ne "cmd.exe" -or
        $process.CommandLine -notlike "*npm run dev*"
    ) {
        throw "PID mismatch. Refusing to terminate unrelated process."
    }

    return $process
}

switch ($Action) {
    "start" {
        if (Get-WebProcess) {
            Write-Host "CRAI Web is already running."
            exit 0
        }

        $portCheck = Get-NetTCPConnection `
            -LocalPort $Port `
            -State Listen `
            -ErrorAction SilentlyContinue

        if ($portCheck) {
            throw "Port $Port is already occupied."
        }

        $arguments = "/d /c npm run dev -- --host 127.0.0.1 --port $Port --strictPort"

        $process = Start-Process `
            -FilePath $env:ComSpec `
            -ArgumentList $arguments `
            -WorkingDirectory $Project `
            -PassThru `
            -WindowStyle Hidden `
            -RedirectStandardOutput $LogFile `
            -RedirectStandardError $ErrorFile

        Set-Content -Path $PidFile -Value $process.Id

        Write-Host "Starting CRAI Web... PID=$($process.Id)"

        $ready = $false

        for ($i = 0; $i -lt 30; $i++) {
            Start-Sleep -Seconds 1

            if ($process.HasExited) {
                Remove-Item $PidFile -Force -ErrorAction SilentlyContinue
                throw "CRAI Web exited. Check crai-web-error.log."
            }

            try {
                $response = Invoke-WebRequest -Uri $Url -UseBasicParsing -TimeoutSec 2

                if ($response.StatusCode -eq 200) {
                    $ready = $true
                    break
                }
            }
            catch {
                # Vite is still starting.
            }
        }

        if (-not $ready) {
            throw "Web health check timed out."
        }

        Write-Host "CRAI Web is ready: $Url"
    }

    "stop" {
        $process = Get-WebProcess

        if (-not $process) {
            Write-Host "CRAI Web is already stopped."
            exit 0
        }

        & taskkill.exe /PID $process.ProcessId /T /F | Out-Null

        Remove-Item $PidFile -Force -ErrorAction SilentlyContinue

        Write-Host "CRAI Web stopped."
    }

    "status" {
        $process = Get-WebProcess

        if ($process) {
            Write-Host "CRAI Web: RUNNING (PID=$($process.ProcessId))"

            try {
                $response = Invoke-WebRequest -Uri $Url -UseBasicParsing -TimeoutSec 2
                Write-Host "HTTP Status: $($response.StatusCode)"
            }
            catch {
                Write-Warning "Web HTTP check failed."
            }
        }
        else {
            Write-Host "CRAI Web: STOPPED"
        }
    }
}
