param(
    [ValidateSet("runtime", "stage1", "all")]
    [string]$Scope = "all",
    [switch]$Force
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$ModelsDir = Join-Path $RootDir "models"
$BinDir = Join-Path $RootDir "bin"

New-Item -ItemType Directory -Force -Path $ModelsDir | Out-Null
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

$LlamaReleaseTag = "b13805"

# Shared with the setup, which downloads the same files. sha256 is that of the unpacked file.
$Models = Get-Content (Join-Path $PSScriptRoot "models.json") -Raw | ConvertFrom-Json

$LlamaArchive = @{
    Name   = "llama-$LlamaReleaseTag-bin-win-vulkan-x64.zip"
    Url    = "https://github.com/ggml-org/llama.cpp/releases/download/$LlamaReleaseTag/llama-$LlamaReleaseTag-bin-win-vulkan-x64.zip"
    Sha256 = "e1a5108f431c6aa7547f0b26a6470044854f774dbb8fc7f61ae4b87241736241"
    Target = Join-Path $BinDir "llama-$LlamaReleaseTag-bin-win-vulkan-x64.zip"
}

function Test-Sha256 {
    param(
        [string]$Path,
        [string]$Expected
    )
    if (-not (Test-Path -LiteralPath $Path)) {
        return $false
    }
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    return $actual -eq $Expected.ToLowerInvariant()
}

function Invoke-DownloadFile {
    param(
        [string]$Url,
        [string]$Destination,
        [string]$ExpectedSha256
    )

    if (-not $Force -and $ExpectedSha256 -and (Test-Sha256 -Path $Destination -Expected $ExpectedSha256)) {
        Write-Host "[skip] $Destination (SHA256 verified)"
        return
    }

    if (-not $Force -and -not $ExpectedSha256 -and (Test-Path -LiteralPath $Destination)) {
        Write-Host "[skip] $Destination (already exists)"
        return
    }

    Write-Host "[download] $Url"
    & curl.exe -fL --retry 3 --retry-delay 2 --progress-bar -o $Destination $Url
    if ($LASTEXITCODE -ne 0) {
        if (Test-Path -LiteralPath $Destination) {
            Remove-Item -LiteralPath $Destination -Force
        }
        Write-Error "Download failed (exit code $LASTEXITCODE): $Url"
        exit 1
    }

    if ($ExpectedSha256) {
        $actual = (Get-FileHash -LiteralPath $Destination -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $ExpectedSha256.ToLowerInvariant()) {
            Remove-Item -LiteralPath $Destination -Force
            Write-Error "SHA256 mismatch for $Destination. Expected: $ExpectedSha256, actual: $actual"
            exit 1
        }
        Write-Host "[ok] $Destination (SHA256 verified)"
    } else {
        Write-Host "[ok] $Destination"
    }
}

function Expand-GzipFile {
    param(
        [string]$Source,
        [string]$Destination
    )

    Write-Host "[extract] $Source -> $Destination"
    $inStream = [System.IO.File]::OpenRead($Source)
    try {
        $gzipStream = New-Object System.IO.Compression.GZipStream($inStream, [System.IO.Compression.CompressionMode]::Decompress)
        try {
            $outStream = [System.IO.File]::Create($Destination)
            try {
                $gzipStream.CopyTo($outStream)
            } finally {
                $outStream.Dispose()
            }
        } finally {
            $gzipStream.Dispose()
        }
    } finally {
        $inStream.Dispose()
    }
}

# Spokenly Cleanup 1 model
if ($Scope -ne "runtime") {
    foreach ($model in $Models | Where-Object { -not $_.gzip }) {
        Invoke-DownloadFile -Url $model.url -Destination (Join-Path $ModelsDir $model.name) -ExpectedSha256 $model.sha256
    }
}

# llama-server (Vulkan build), all that the "runtime" scope needs

$LlamaServerExe = Join-Path $BinDir "llama-server.exe"
if (-not $Force -and (Test-Path -LiteralPath $LlamaServerExe)) {
    Write-Host "[skip] $LlamaServerExe (already exists)"
} else {
    Invoke-DownloadFile -Url $LlamaArchive.Url -Destination $LlamaArchive.Target -ExpectedSha256 $LlamaArchive.Sha256
    $ExtractDir = Join-Path $BinDir "_extract"
    if (Test-Path -LiteralPath $ExtractDir) {
        Remove-Item -LiteralPath $ExtractDir -Recurse -Force
    }
    Write-Host "[extract] $($LlamaArchive.Target) -> $BinDir"
    Expand-Archive -LiteralPath $LlamaArchive.Target -DestinationPath $ExtractDir -Force

    Get-ChildItem -Path $ExtractDir -Recurse -File | Where-Object {
        $_.Name -eq "llama-server.exe" -or $_.Extension -eq ".dll"
    } | Sort-Object { $_.Extension -eq ".exe" } | ForEach-Object {
        # The exe goes last: once it is there, so is everything it needs.
        Move-Item -LiteralPath $_.FullName -Destination (Join-Path $BinDir $_.Name) -Force
    }

    Remove-Item -LiteralPath $ExtractDir -Recurse -Force
    Remove-Item -LiteralPath $LlamaArchive.Target -Force

    if (-not (Test-Path -LiteralPath $LlamaServerExe)) {
        Write-Error "llama-server.exe not found after extracting $($LlamaArchive.Name)"
        exit 1
    }
    Write-Host "[ok] $LlamaServerExe"
}

# Full scope: TinyASR models
if ($Scope -eq "all") {
    foreach ($model in $Models | Where-Object { $_.gzip }) {
        $target = Join-Path $ModelsDir $model.name
        if (-not $Force -and (Test-Sha256 -Path $target -Expected $model.sha256)) {
            Write-Host "[skip] $target (SHA256 verified)"
            continue
        }
        $gzPath = "$target.gz"
        $newPath = "$target.new"
        # A leftover of an interrupted download must not pass for a finished one.
        if (Test-Path -LiteralPath $gzPath) {
            Remove-Item -LiteralPath $gzPath -Force
        }
        Invoke-DownloadFile -Url $model.url -Destination $gzPath -ExpectedSha256 ""
        Expand-GzipFile -Source $gzPath -Destination $newPath
        Remove-Item -LiteralPath $gzPath -Force
        if (-not (Test-Sha256 -Path $newPath -Expected $model.sha256)) {
            Remove-Item -LiteralPath $newPath -Force
            Write-Error "SHA256 mismatch for $($model.name). Expected: $($model.sha256)"
            exit 1
        }
        Move-Item -LiteralPath $newPath -Destination $target -Force
        Write-Host "[ok] $target (SHA256 verified)"
    }
}

Write-Host "[done] Scope '$Scope' completed."
