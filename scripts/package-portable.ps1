#requires -Version 5.1
[CmdletBinding()]
param()

# Packages the release executable and verified models produced by
# `npm run tauri build` into a self-contained portable ZIP.

$ErrorActionPreference = "Stop"

$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
$package = Get-Content -LiteralPath (Join-Path $repoRoot "package.json") -Raw -Encoding UTF8 |
    ConvertFrom-Json
$version = [string]$package.version
if ([string]::IsNullOrWhiteSpace($version)) {
    throw "package.json does not contain a version"
}

$releaseDir = Join-Path $repoRoot "src-tauri\target\release"
$exePath = Join-Path $releaseDir "tiny-dictate.exe"
if (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) {
    throw "Release executable not found: $exePath. Run npm run tauri build first."
}

$modelsDir = Join-Path $releaseDir "models"
$modelNames = @("en-ru-uk.tzf", "silero_vad.onnx", "tinylid.bin")
$soundsDir = Join-Path $releaseDir "sounds"
$soundNames = @(
    "01_listen.wav",
    "01_stop.wav",
    "01_done.wav",
    "02_listen.wav",
    "02_stop.wav",
    "02_done.wav"
)
$translationModelNames = @(
    "core.ttpack",
    "ru.ttpack",
    "ru_in.ttpack",
    "ru_out.ttpack",
    "en.ttpack",
    "en_in.ttpack",
    "en_out.ttpack"
)
foreach ($modelName in $modelNames) {
    $modelPath = Join-Path $modelsDir $modelName
    if (-not (Test-Path -LiteralPath $modelPath -PathType Leaf)) {
        throw "Release model not found: $modelPath. Run npm run tauri build first."
    }
}
foreach ($modelName in $translationModelNames) {
    $modelPath = Join-Path $modelsDir "translation\$modelName"
    if (-not (Test-Path -LiteralPath $modelPath -PathType Leaf)) {
        throw "Release translation model not found: $modelPath. Run npm run tauri build first."
    }
}
foreach ($soundName in $soundNames) {
    $soundPath = Join-Path $soundsDir $soundName
    if (-not (Test-Path -LiteralPath $soundPath -PathType Leaf)) {
        throw "Release sound not found: $soundPath. Run npm run tauri build first."
    }
}

$artifactsDir = Join-Path $repoRoot "artifacts"
$stagingRoot = Join-Path $artifactsDir "portable"
$appDir = Join-Path $stagingRoot "TinyDictate"
$zipPath = Join-Path $artifactsDir "TinyDictate_${version}_portable_x64.zip"

New-Item -ItemType Directory -Force -Path $artifactsDir | Out-Null
if (Test-Path -LiteralPath $stagingRoot) {
    $resolvedStaging = (Resolve-Path -LiteralPath $stagingRoot).Path
    if (-not $resolvedStaging.StartsWith($artifactsDir + [System.IO.Path]::DirectorySeparatorChar, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to clean an unexpected staging path: $resolvedStaging"
    }
    Remove-Item -LiteralPath $resolvedStaging -Recurse -Force
}
New-Item -ItemType Directory -Force -Path (Join-Path $appDir "models") | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $appDir "models\translation") | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $appDir "sounds") | Out-Null

Copy-Item -LiteralPath $exePath -Destination (Join-Path $appDir "tiny-dictate.exe")
foreach ($modelName in $modelNames) {
    Copy-Item -LiteralPath (Join-Path $modelsDir $modelName) -Destination (Join-Path $appDir "models\$modelName")
}
foreach ($modelName in $translationModelNames) {
    Copy-Item -LiteralPath (Join-Path $modelsDir "translation\$modelName") -Destination (Join-Path $appDir "models\translation\$modelName")
}
foreach ($soundName in $soundNames) {
    Copy-Item -LiteralPath (Join-Path $soundsDir $soundName) -Destination (Join-Path $appDir "sounds\$soundName")
}
Copy-Item -LiteralPath (Join-Path $repoRoot "LICENSE") -Destination (Join-Path $appDir "LICENSE.txt")
Copy-Item -LiteralPath (Join-Path $repoRoot "THIRD_PARTY_NOTICES.md") -Destination (Join-Path $appDir "THIRD_PARTY_NOTICES.md")
Copy-Item -LiteralPath (Join-Path $repoRoot "docs\PORTABLE-README.txt") -Destination (Join-Path $appDir "README-PORTABLE.txt")

Set-Content -LiteralPath (Join-Path $appDir "portable.txt") -Encoding ASCII -Value @(
    "TinyDictate portable distribution."
    "Keep this file next to tiny-dictate.exe."
    "It enables settings and WebView2 data in the local data folder."
)

if (Test-Path -LiteralPath $zipPath) {
    Remove-Item -LiteralPath $zipPath -Force
}
Compress-Archive -LiteralPath $appDir -DestinationPath $zipPath -CompressionLevel Optimal

Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
try {
    $entries = @($archive.Entries | ForEach-Object { $_.FullName.Replace("\", "/") })
    $requiredEntries = @(
        "TinyDictate/tiny-dictate.exe",
        "TinyDictate/portable.txt",
        "TinyDictate/README-PORTABLE.txt",
        "TinyDictate/LICENSE.txt",
        "TinyDictate/THIRD_PARTY_NOTICES.md"
    )
    foreach ($modelName in $modelNames) {
        $requiredEntries += "TinyDictate/models/$modelName"
    }
    foreach ($modelName in $translationModelNames) {
        $requiredEntries += "TinyDictate/models/translation/$modelName"
    }
    foreach ($soundName in $soundNames) {
        $requiredEntries += "TinyDictate/sounds/$soundName"
    }
    foreach ($entry in $requiredEntries) {
        if ($entries -notcontains $entry) {
            throw "Portable archive is missing $entry"
        }
    }
} finally {
    $archive.Dispose()
}

$sizeMiB = [math]::Round((Get-Item -LiteralPath $zipPath).Length / 1MB, 2)
Write-Host "Portable archive: $zipPath ($sizeMiB MiB)"
