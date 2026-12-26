param(
    [Parameter(Mandatory)] [string] $WorkRoot,
    [Parameter(Mandatory)] [string] $OutputDirectory,
    [string] $SourceArchive,
    [ValidatePattern('^[a-fA-F0-9]{64}$')] [string] $SourceArchiveSha256,
    [string] $SpeechArchive,
    [ValidatePattern('^[a-fA-F0-9]{40}$')] [string] $SourceCommit
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

if (-not $IsWindows -or [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'This build requires PowerShell 7 on Windows x64.'
}

if (-not $env:VULKAN_SDK) { throw 'Set VULKAN_SDK to the Vulkan SDK installation directory.' }
foreach ($command in 'cl.exe', 'cmake', 'ninja', 'rustup', 'git', 'curl.exe', 'tar.exe') {
    Get-Command $command -ErrorAction Stop | Out-Null
}

$commit = '0e4a35931e53635e0ed9280f34bec75779d3cb81'
$archiveHash = '19a1cfdebf09078b2696b98ae88680d6323b8187c39a02d1b05d929ac52cd3e3'
$compiler = '1.99.0-x86_64-pc-windows-msvc'
$package = 'OverlaySubs-v0.9.0-reference-windows-x64'
$appName = 'overlaysubs'
$work = [System.IO.Path]::GetFullPath($WorkRoot)
$output = [System.IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Path $work, $output -Force | Out-Null
$run = New-Item -ItemType Directory -Path (Join-Path $work ([guid]::NewGuid().ToString('N').Substring(0, 8)))
$archive = Join-Path $run.FullName 'source.tgz'
$env:CARGO_TARGET_DIR = Join-Path $work 't'
$env:CARGO_NET_GIT_FETCH_WITH_CLI = 'true'
$env:GGML_NATIVE = 'OFF'
$env:CMAKE_DISABLE_FIND_PACKAGE_OpenSSL = 'ON'
$env:CMAKE_GENERATOR = 'Ninja'
$env:Path = "$(Join-Path $env:VULKAN_SDK 'Bin');$env:Path"

if ([bool]$SourceArchive -ne [bool]$SourceArchiveSha256) {
    throw 'Specify both SourceArchive and SourceArchiveSha256 for a candidate build.'
}
if ($SourceCommit -and !$SourceArchive) { throw 'SourceCommit requires a SourceArchive.' }
$sourceKind = 'upstream'
$archivePrefix = $commit
$buildCommit = $commit
if ($SourceArchive) {
    $sourceKind = 'local-candidate'
    $archive = (Resolve-Path -LiteralPath $SourceArchive).Path
    $archiveHash = $SourceArchiveSha256.ToLowerInvariant()
    $package = "OpenlySub-candidate-$($archiveHash.Substring(0, 12))-windows-x64"
    $appName = 'openlysub'
    # Older candidate archives use the upstream commit in the directory name.
    # That name cannot establish a candidate's source commit.
    $buildCommit = 'unspecified'
    if ($SourceCommit) { $archivePrefix = $buildCommit = $SourceCommit.ToLowerInvariant() }
} else {
    & curl.exe --fail --location --retry 2 --output $archive "https://codeload.github.com/sp-yduck/overlaysubs/tar.gz/$commit"
}
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $archiveHash) {
    throw 'Source archive failed SHA-256 verification.'
}
& tar.exe -xzf $archive -C $run.FullName
$source = Join-Path $run.FullName "$appName-$archivePrefix"

if (-not (& rustup toolchain list | Select-String -Quiet ('^' + [regex]::Escape($compiler) + '(\s|$)'))) {
    & rustup toolchain install $compiler --profile minimal
}

# Match the path separator expected by the frozen upstream test.
if (!$SourceArchive) {
    $logTest = Join-Path $source 'crates/core/src/logfile.rs'
    $text = [IO.File]::ReadAllText($logTest)
    $fixture = 'home.join("models/a.gguf").display()'
    if (($text.Split($fixture, [StringSplitOptions]::None)).Count -ne 2) {
        throw 'The upstream logfile test fixture has changed.'
    }
    [IO.File]::WriteAllText($logTest, $text.Replace($fixture, 'home.join("models").join("a.gguf").display()'))
}

$features = 'vulkan diarize'
$llamaDlls = $null
Push-Location $source
try {
    & rustup run $compiler cargo test --locked -p "$appName-core"

    $registry = Get-Content -LiteralPath 'models.json' -Raw | ConvertFrom-Json
    $speakerModels = @(foreach ($kind in 'speaker', 'segmentation') {
        $models = @($registry.models | Where-Object kind -eq $kind)
        if ($models.Count -ne 1) { throw "Expected one model of kind $kind" }
        $models[0]
    })
    foreach ($model in $speakerModels) {
        $file = Join-Path 'src-tauri/speaker-models' $model.file
        & curl.exe --fail --location --retry 2 --output $file $model.url
        if ((Get-Item -LiteralPath $file).Length -ne $model.size -or
            (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $model.sha256) {
            throw "Speaker model failed verification: $($model.file)"
        }
    }

    # Tauri resolves this resource glob while compiling. Stage real DLLs after Cargo finishes.
    New-Item -ItemType Directory -Path 'src-tauri/libs' -Force | Out-Null
    New-Item -ItemType File -Path 'src-tauri/libs/placeholder.dll' | Out-Null
    & rustup run $compiler cargo build --locked --release -p $appName --features $features --message-format=json-render-diagnostics |
        ForEach-Object {
            $message = $_ | ConvertFrom-Json
            if ($message.reason -eq 'build-script-executed' -and $message.package_id -match '#llama-cpp-sys-2@') {
                $llamaDlls = Join-Path $message.out_dir 'bin'
            }
        }
} finally {
    Pop-Location
}

$release = Join-Path $env:CARGO_TARGET_DIR 'release'
if (-not $llamaDlls -or -not (Test-Path -LiteralPath (Join-Path $llamaDlls 'llama.dll'))) {
    throw 'Cargo did not report the llama.cpp DLL output directory.'
}

$speakerDlls = 'sherpa-onnx-c-api.dll', 'sherpa-onnx-cxx-api.dll', 'onnxruntime.dll', 'onnxruntime_providers_shared.dll'
$stage = New-Item -ItemType Directory -Path (Join-Path $run.FullName $package)
$soundScript = Join-Path $source 'scripts/stage-sound.ps1'
if (Test-Path -LiteralPath $soundScript) {
    & $soundScript -Destination $stage.FullName
} elseif (Select-String -LiteralPath (Join-Path $source 'models.json') -SimpleMatch 'yamnet.tflite' -Quiet) {
    throw 'Missing LiteRT staging script'
}
$required = 'ggml-base.dll', 'ggml-cpu.dll', 'ggml-vulkan.dll', 'ggml.dll', 'llama-common.dll', 'llama.dll'
foreach ($file in $required) {
    Copy-Item -LiteralPath (Join-Path $llamaDlls $file) -Destination $stage.FullName
}
foreach ($file in $speakerDlls) {
    Copy-Item -LiteralPath (Join-Path $release $file) -Destination $stage.FullName
}
Copy-Item -LiteralPath (Join-Path $source 'src-tauri/speaker-models') -Destination $stage.FullName -Recurse
Copy-Item -LiteralPath (Join-Path $source 'licenses/onnxruntime/ThirdPartyNotices.txt') -Destination (Join-Path $stage.FullName 'onnxruntime-ThirdPartyNotices.txt')
$loaders = @(
    (Join-Path $env:VULKAN_SDK 'runtime/x64/vulkan-1.dll'),
    (Join-Path $env:windir 'System32/vulkan-1.dll')
)
$loader = $loaders | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $loader) { throw 'The Vulkan loader was not found.' }
Copy-Item -LiteralPath $loader -Destination $stage.FullName
Copy-Item -LiteralPath (Join-Path $release "$appName.exe") -Destination $stage.FullName
foreach ($file in 'LICENSE', 'THIRD_PARTY_NOTICES.md') {
    Copy-Item -LiteralPath (Join-Path $source $file) -Destination $stage.FullName
}

# Run the harness with the same adjacent DLLs as the packaged app. PATH alone can select
# the unrelated System32 onnxruntime.dll before the sherpa-onnx copy.
$appTest = $null
Push-Location $source
try {
    & rustup run $compiler cargo test --locked --release -p $appName --bin $appName --features $features --no-run --message-format=json-render-diagnostics |
        ForEach-Object {
            $message = $_ | ConvertFrom-Json
            if ($message.reason -eq 'compiler-artifact' -and $message.target.name -eq $appName -and $message.profile.test) {
                $appTest = $message.executable
            }
        }
} finally {
    Pop-Location
}
if (-not $appTest -or -not (Test-Path -LiteralPath $appTest)) { throw 'Cargo did not report the App test executable.' }
$testDir = New-Item -ItemType Directory -Path (Join-Path $run.FullName 'app-tests')
foreach ($file in ($required + $speakerDlls + 'vulkan-1.dll')) {
    Copy-Item -LiteralPath (Join-Path $stage.FullName $file) -Destination $testDir.FullName
}
$testExe = Join-Path $testDir.FullName "$appName-tests.exe"
Copy-Item -LiteralPath $appTest -Destination $testExe
& $testExe

$speechInfo = @()
if (Test-Path -LiteralPath (Join-Path $source 'src-tauri/src/speech_asr.rs')) {
    $speechVersion = '0.11.0'
    $speechName = "speech-$speechVersion-windows-x64-vulkan.zip"
    $speechHash = 'b64f498179fc46d08149317eaea9fe6f24e6fa0cd194557b374c97e76ccc9c67'
    if ($SpeechArchive) {
        $speechZip = (Resolve-Path -LiteralPath $SpeechArchive).Path
    } else {
        $speechZip = Join-Path $run.FullName $speechName
        & curl.exe --fail --location --retry 2 --output $speechZip "https://github.com/nyosegawa/speech.cpp/releases/download/v$speechVersion/$speechName"
    }
    if ((Get-FileHash -LiteralPath $speechZip -Algorithm SHA256).Hash -ne $speechHash) {
        throw 'speech.cpp archive failed SHA-256 verification.'
    }
    $speechStage = Join-Path $stage.FullName 'speech-runtime'
    $speechExtract = Join-Path $run.FullName 'speech-extracted'
    Expand-Archive -LiteralPath $speechZip -DestinationPath $speechExtract
    New-Item -ItemType Directory -Path $speechStage | Out-Null
    foreach ($file in 'speech.exe', 'speech.dll') {
        Copy-Item -LiteralPath (Join-Path $speechExtract $file) -Destination $speechStage
    }
    Copy-Item -LiteralPath $loader -Destination $speechStage
    Copy-Item -LiteralPath (Join-Path $source 'licenses/speechcpp-MIT.txt') -Destination $speechStage
    $runningVersion = & (Join-Path $speechStage 'speech.exe') --version
    if ($runningVersion -notmatch "^speech\.cpp $([regex]::Escape($speechVersion))(,|$)") {
        throw "Unexpected bundled speech.cpp version: $runningVersion"
    }
    $speechInfo = @("speech_cpp=$speechVersion", "speech_archive_sha256=$speechHash")
}

$provenance = Join-Path $stage.FullName 'BUILD-INFO.txt'
(@("upstream=https://github.com/sp-yduck/overlaysubs", "commit=$buildCommit", "source_kind=$sourceKind", "source_sha256=$archiveHash",
    "rust=$compiler", 'target=x86_64-pc-windows-msvc', "features=$features", "vulkan_sdk=$env:VULKAN_SDK",
    "binary=$appName.exe") + $speechInfo) |
    Set-Content -LiteralPath $provenance -Encoding utf8
$zip = Join-Path $output "$package.zip"
if (Test-Path -LiteralPath $zip) { throw "Output already exists: $zip" }
Compress-Archive -LiteralPath $stage.FullName -DestinationPath $zip
$digest = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
"$digest  $package.zip" | Set-Content -LiteralPath (Join-Path $output 'SHA256SUMS.txt') -Encoding ascii
Write-Host "Built $zip"
