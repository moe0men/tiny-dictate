#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$Revision = "c2e03f26442ab2e4b9e14c3919a85eede2f86d84",
    [string]$Destination = ""
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

if ([string]::IsNullOrWhiteSpace($Destination)) {
    $scriptDir = $PSScriptRoot
    if ([string]::IsNullOrWhiteSpace($scriptDir)) {
        $scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
    }
    $Destination = Join-Path $scriptDir "..\src-tauri\resources\models"
}

$models = @(
    @{ Name = "en-ru-uk.tzf";   Sha256 = "78AB8BFDF294829DCC804EC9403283BB9CE4E69483EA59812C49EA5934B7EE69" },
    @{ Name = "silero_vad.onnx"; Sha256 = "F6F4407B41E05E277E7F5CFD9B9AE957B1DFE763C6076A934734C0B448E09B31" },
    @{ Name = "tinylid.bin"; Sha256 = "FD4535843D26625A3267B5CA269E145007C62188DA718672930BB409653E64BC" }
)

$dest = [System.IO.Path]::GetFullPath($Destination)
New-Item -ItemType Directory -Force -Path $dest | Out-Null

foreach ($model in $models) {
    $target = Join-Path $dest $model.Name
    if (Test-Path -LiteralPath $target) {
        $existing = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
        if ($existing -eq $model.Sha256) {
            Write-Host "$($model.Name): already present"
            continue
        }
        Remove-Item -LiteralPath $target -Force
    }

    $url = "https://raw.githubusercontent.com/dkaraush/tinyasr/$Revision/models/$($model.Name).gz"
    $download = Join-Path $dest "$($model.Name).download"
    Write-Host "Downloading $($model.Name)..."
    Invoke-WebRequest -Uri $url -OutFile $download -UseBasicParsing

    try {
        $inStream = [System.IO.File]::OpenRead($download)
        $outStream = [System.IO.File]::Create($target)
        try {
            $gzip = [System.IO.Compression.GZipStream]::new($inStream, [System.IO.Compression.CompressionMode]::Decompress)
            try {
                $gzip.CopyTo($outStream)
            } finally {
                $gzip.Dispose()
            }
        } finally {
            $outStream.Dispose()
            $inStream.Dispose()
        }
    } finally {
        Remove-Item -LiteralPath $download -Force -ErrorAction SilentlyContinue
    }

    $hash = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
    if ($hash -ne $model.Sha256) {
        Remove-Item -LiteralPath $target -Force -ErrorAction SilentlyContinue
        throw "$($model.Name): SHA-256 mismatch (got $hash)"
    }
    Write-Host "$($model.Name): ready"
}
