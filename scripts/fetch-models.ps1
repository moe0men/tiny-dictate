#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$Revision = "c2e03f26442ab2e4b9e14c3919a85eede2f86d84",
    [string]$TranslationRevision = "7a5531ca12c0712394664dd7dc9f94d888c9a6c5",
    [string]$Destination = "",
    [string]$TranslationDestination = ""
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

$dest = [System.IO.Path]::GetFullPath($Destination)
if ([string]::IsNullOrWhiteSpace($TranslationDestination)) {
    $TranslationDestination = Join-Path $dest "translation"
}
$translationDest = [System.IO.Path]::GetFullPath($TranslationDestination)

function Get-VerifiedModel {
    param(
        [string]$Name,
        [string]$Sha256,
        [string]$Url,
        [string]$DestinationDir
    )

    New-Item -ItemType Directory -Force -Path $DestinationDir | Out-Null
    $target = Join-Path $DestinationDir $Name
    if (Test-Path -LiteralPath $target) {
        $existing = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
        if ($existing -eq $Sha256) {
            Write-Host "$Name`: already present"
            return
        }
        Remove-Item -LiteralPath $target -Force
    }

    $download = Join-Path $DestinationDir "$Name.download"
    Write-Host "Downloading $Name..."
    Invoke-WebRequest -Uri $Url -OutFile $download -UseBasicParsing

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
    if ($hash -ne $Sha256) {
        Remove-Item -LiteralPath $target -Force -ErrorAction SilentlyContinue
        throw "$Name`: SHA-256 mismatch (got $hash)"
    }
    Write-Host "$Name`: ready"
}

$models = @(
    @{ Name = "en-ru-uk.tzf";    Sha256 = "78AB8BFDF294829DCC804EC9403283BB9CE4E69483EA59812C49EA5934B7EE69" },
    @{ Name = "silero_vad.onnx"; Sha256 = "F6F4407B41E05E277E7F5CFD9B9AE957B1DFE763C6076A934734C0B448E09B31" },
    @{ Name = "tinylid.bin";     Sha256 = "FD4535843D26625A3267B5CA269E145007C62188DA718672930BB409653E64BC" }
)

foreach ($model in $models) {
    $url = "https://raw.githubusercontent.com/dkaraush/tinyasr/$Revision/models/$($model.Name).gz"
    Get-VerifiedModel -Name $model.Name -Sha256 $model.Sha256 -Url $url -DestinationDir $dest
}

# tinytranslate ships directional packs. Both ru<->en directions share core,
# the ru and en embedding files and the in/out layers below.
$translationModels = @(
    @{ Name = "core.ttpack";   Sha256 = "2CC9AA2B5A71791B7ABC46D939A826D4B9138FBEFB9D4973A119BE2F41370C9A" },
    @{ Name = "ru.ttpack";     Sha256 = "CE67B4C66EE0CA4BB98EF5188534849D27F5802EFB6AEE958BE1176442CD5FE0" },
    @{ Name = "ru_in.ttpack";  Sha256 = "C55EF0FA6ECE29F7B5FC34D498DCEB506F888C2E7834925DDF7B19ED05E0F8A5" },
    @{ Name = "ru_out.ttpack"; Sha256 = "1BC48625A2E6E245491096A8CC566F0F0F84E1990BEEBEEE82EB251F36796FA8" },
    @{ Name = "en.ttpack";     Sha256 = "66AB41E23F772AD1EF1215C373D822C4066F79DBF778D64371A3CFB05C2E96E7" },
    @{ Name = "en_in.ttpack";  Sha256 = "B30BE5C10C32CCF21616D0EABB28E008EA3539E1D3B98421F195008776BD211B" },
    @{ Name = "en_out.ttpack"; Sha256 = "705733907FA68270A3F83EE4C8308050EAFD3C6C4B67D08819111DBA028C0168" }
)

foreach ($model in $translationModels) {
    $source = [System.IO.Path]::GetFileNameWithoutExtension($model.Name)
    $url = "https://raw.githubusercontent.com/dkaraush/tinytranslate/$TranslationRevision/models/$source.ttpack.gz"
    Get-VerifiedModel -Name $model.Name -Sha256 $model.Sha256 -Url $url -DestinationDir $translationDest
}
