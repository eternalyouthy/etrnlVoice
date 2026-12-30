param(
    [ValidateSet("stage1", "all")]
    [string]$Scope = "all",
    [switch]$Force
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$ModelsDir = Join-Path $RootDir "models"
$BinDir = Join-Path $RootDir "bin"

New-Item -ItemType Directory -Force -Path $ModelsDir | Out-Null
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

$TinyAsrCommit = "c2e03f26442ab2e4b9e14c3919a85eede2f86d84"
$CleanupRevision = "79936c95e5c0ea9162ae7a435e64cb3127020e36"
$LlamaReleaseTag = "b13805"

$CleanupFile = @{
    Name   = "cleanup-1-q8_0.gguf"
    Url    = "https://huggingface.co/spokenly/cleanup-1-gguf/resolve/$CleanupRevision/cleanup-1-q8_0.gguf"
    Sha256 = "66509e0fe1578d2ac4b0773c79a6c83e8d6f218618dfe11e4532beacd999b6e8"
    Target = Join-Path $ModelsDir "cleanup-1-q8_0.gguf"
}

$LlamaArchive = @{
    Name   = "llama-$LlamaReleaseTag-bin-win-vulkan-x64.zip"
    Url    = "https://github.com/ggml-org/llama.cpp/releases/download/$LlamaReleaseTag/llama-$LlamaReleaseTag-bin-win-vulkan-x64.zip"
    Sha256 = "e1a5108f431c6aa7547f0b26a6470044854f774dbb8fc7f61ae4b87241736241"
    Target = Join-Path $BinDir "llama-$LlamaReleaseTag-bin-win-vulkan-x64.zip"
}

# Sha256 is that of the unpacked file.
$TinyAsrModels = @(
    @{
        Name   = "en-ru-uk.tzf.gz"
        Url    = "https://raw.githubusercontent.com/dkaraush/tinyasr/$TinyAsrCommit/models/en-ru-uk.tzf.gz"
        Sha256 = "78ab8bfdf294829dcc804ec9403283bb9ce4e69483ea59812c49ea5934b7ee69"
        Target = Join-Path $ModelsDir "en-ru-uk.tzf"
    },
    @{
        Name   = "fr-de.tzf.gz"
        Url    = "https://raw.githubusercontent.com/dkaraush/tinyasr/$TinyAsrCommit/models/fr-de.tzf.gz"
        Sha256 = "18d414e8063fc51930fde88790432d1072043f8a23962c494371471d3cdbb4dc"
        Target = Join-Path $ModelsDir "fr-de.tzf"
    },
    @{
        Name   = "en-es-it-pt.tzf.gz"
        Url    = "https://raw.githubusercontent.com/dkaraush/tinyasr/$TinyAsrCommit/models/en-es-it-pt.tzf.gz"
        Sha256 = "93d31b5893148bc52012611ad0075fd84d1b51eee5b32bac8fca39fa1c8afdf3"
        Target = Join-Path $ModelsDir "en-es-it-pt.tzf"
    },
    @{
        Name   = "pl-cs-sk.tzf.gz"
        Url    = "https://raw.githubusercontent.com/dkaraush/tinyasr/$TinyAsrCommit/models/pl-cs-sk.tzf.gz"
        Sha256 = "85fe86f3c4dd21c290d8e564def1b3c0b45c92590a39f17baf3205d16189ca84"
        Target = Join-Path $ModelsDir "pl-cs-sk.tzf"
    },
    @{
        Name   = "silero_vad.onnx.gz"
        Url    = "https://raw.githubusercontent.com/dkaraush/tinyasr/$TinyAsrCommit/models/silero_vad.onnx.gz"
        Sha256 = "f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31"
        Target = Join-Path $ModelsDir "silero_vad.onnx"
    },
    @{
        Name   = "tinylid.bin.gz"
        Url    = "https://raw.githubusercontent.com/dkaraush/tinyasr/$TinyAsrCommit/models/tinylid.bin.gz"
        Sha256 = "fd4535843d26625a3267b5ca269e145007c62188da718672930bb409653e64bc"
        Target = Join-Path $ModelsDir "tinylid.bin"
    }
)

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

# Stage 1: Spokenly Cleanup 1 model and llama-server (Vulkan build)
Invoke-DownloadFile -Url $CleanupFile.Url -Destination $CleanupFile.Target -ExpectedSha256 $CleanupFile.Sha256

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
    foreach ($model in $TinyAsrModels) {
        if (-not $Force -and (Test-Sha256 -Path $model.Target -Expected $model.Sha256)) {
            Write-Host "[skip] $($model.Target) (SHA256 verified)"
            continue
        }
        $gzPath = "$($model.Target).gz"
        $newPath = "$($model.Target).new"
        # A leftover of an interrupted download must not pass for a finished one.
        if (Test-Path -LiteralPath $gzPath) {
            Remove-Item -LiteralPath $gzPath -Force
        }
        Invoke-DownloadFile -Url $model.Url -Destination $gzPath -ExpectedSha256 ""
        Expand-GzipFile -Source $gzPath -Destination $newPath
        Remove-Item -LiteralPath $gzPath -Force
        if (-not (Test-Sha256 -Path $newPath -Expected $model.Sha256)) {
            Remove-Item -LiteralPath $newPath -Force
            Write-Error "SHA256 mismatch for $($model.Name). Expected: $($model.Sha256)"
            exit 1
        }
        Move-Item -LiteralPath $newPath -Destination $model.Target -Force
        Write-Host "[ok] $($model.Target) (SHA256 verified)"
    }
}

Write-Host "[done] Scope '$Scope' completed."
