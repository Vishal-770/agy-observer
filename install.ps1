$ErrorActionPreference = "Stop"

# Ensure TLS 1.2 on Windows PowerShell 5.1.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$Repo = "Vishal-770/agy-observer"
$Asset = "agy-observer-windows-x86_64.exe"
$Version = if ($env:AGY_OBSERVER_VERSION) { $env:AGY_OBSERVER_VERSION } else { "latest" }
$InstallDir = if ($env:AGY_OBSERVER_INSTALL_DIR) { $env:AGY_OBSERVER_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "agy-observer\bin" }
$InstallDirNorm = $InstallDir.TrimEnd('\', '/')

if ($Version -eq "latest") {
    $BaseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
    $BaseUrl = "https://github.com/$Repo/releases/download/$Version"
}

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("agy-observer-" + [System.Guid]::NewGuid().ToString("N"))

try {
    New-Item -ItemType Directory -Path $TmpDir -Force | Out-Null
    $BinTmp = Join-Path $TmpDir $Asset
    $SumsTmp = Join-Path $TmpDir "SHA256SUMS.txt"

    Write-Host "Downloading $Asset..."
    Invoke-WebRequest -Uri "$BaseUrl/$Asset" -OutFile $BinTmp -UseBasicParsing
    Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $SumsTmp -UseBasicParsing

    $Line = Get-Content $SumsTmp | Where-Object { $_ -match "\s+\*?$([regex]::Escape($Asset))$" } | Select-Object -First 1
    if (-not $Line) {
        throw "Checksum for $Asset not found in SHA256SUMS.txt"
    }
    $Expected = ($Line -split "\s+")[0].ToLowerInvariant()
    $Actual = (Get-FileHash -Path $BinTmp -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Actual -ne $Expected) {
        throw "SHA-256 mismatch for $Asset (expected $Expected, got $Actual)"
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $Target = Join-Path $InstallDir "agy-observer.exe"
    Move-Item -Path $BinTmp -Destination $Target -Force

    # Add install directory to the current user's PATH while preserving REG_EXPAND_SZ entries.
    $EnvKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment", $true)
    try {
        $RawUserPath = $EnvKey.GetValue("Path", "", [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        $Entries = if ($RawUserPath) { $RawUserPath -split ";" | Where-Object { $_ -ne "" } } else { @() }
        $AlreadyPresent = $Entries | Where-Object { $_.TrimEnd('\', '/') -ieq $InstallDirNorm }
        if (-not $AlreadyPresent) {
            $NewPath = (@($Entries) + $InstallDir) -join ";"
            $EnvKey.SetValue("Path", $NewPath, [Microsoft.Win32.RegistryValueKind]::ExpandString)
            $env:Path = "$env:Path;$InstallDir"
            Write-Host "Added $InstallDir to your user PATH."
        }
    } finally {
        if ($EnvKey) { $EnvKey.Close() }
    }

    Write-Host "Installed agy-observer to $Target"
    & $Target install-plugin
    if ($LASTEXITCODE -ne 0) {
        throw "agy-observer install-plugin failed with exit code $LASTEXITCODE"
    }

    Write-Host ""
    Write-Host "Done! Open Antigravity -> Plugins / Customizations and enable AGY Observer."
} finally {
    Remove-Item -Path $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
