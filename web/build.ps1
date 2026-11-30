param(
    [switch]$Release,
    [string]$EmsdkDir = "D:\tools\emsdk"
)
$ErrorActionPreference = "Stop"

if (-not (Test-Path "$EmsdkDir\upstream\emscripten\emcc.exe") -and -not (Test-Path "$EmsdkDir\upstream\emscripten\emcc.bat")) {
    throw "Emscripten SDK not found at $EmsdkDir. Install emsdk first."
}

$env:PATH = "$EmsdkDir;$EmsdkDir\upstream\emscripten;$EmsdkDir\node\24.19.0_64bit\bin;$env:PATH"
$env:EMSDK = $EmsdkDir.Replace("\", "/")
$env:EMSDK_NODE = "$EmsdkDir\node\24.19.0_64bit\node.exe"
$env:EMSDK_PYTHON = "$EmsdkDir\python\3.13.3_64bit\python.exe"
$emcc = if (Test-Path "$EmsdkDir\upstream\emscripten\emcc.exe") { "$EmsdkDir\upstream\emscripten\emcc.exe" } else { "$EmsdkDir\upstream\emscripten\emcc.bat" }
$emxx = if (Test-Path "$EmsdkDir\upstream\emscripten\em++.exe") { "$EmsdkDir\upstream\emscripten\em++.exe" } else { "$EmsdkDir\upstream\emscripten\em++.bat" }
$emar = if (Test-Path "$EmsdkDir\upstream\emscripten\emar.exe") { "$EmsdkDir\upstream\emscripten\emar.exe" } else { "$EmsdkDir\upstream\emscripten\emar.bat" }
$env:CC_wasm32_unknown_emscripten = $emcc
$env:CXX_wasm32_unknown_emscripten = $emxx
$env:AR_wasm32_unknown_emscripten = $emar
$env:CXXFLAGS_wasm32_unknown_emscripten = "-fwasm-exceptions"
$env:CARGO_TARGET_WASM32_UNKNOWN_EMSCRIPTEN_LINKER = $emxx

$emFlags = @(
    "-C", "link-arg=-sUSE_WEBGL2=1",
    "-C", "link-arg=-sFULL_ES3=1",
    "-C", "link-arg=-sALLOW_MEMORY_GROWTH=1",
    "-C", "link-arg=-sINITIAL_MEMORY=134217728",
    "-C", "link-arg=-sMAXIMUM_MEMORY=2147483648",
    "-C", "link-arg=-sSTACK_SIZE=16777216",
    "-C", "link-arg=-sFORCE_FILESYSTEM=1",
    "-C", "link-arg=-lidbfs.js",
    "-C", "link-arg=-sEXPORTED_RUNTIME_METHODS=FS,IDBFS,UTF8ToString,stringToUTF8",
    "-C", "link-arg=-sMAX_WEBGL_VERSION=2",
    "-C", "link-arg=-sMIN_WEBGL_VERSION=2",
    "-C", "link-arg=-sERROR_ON_UNDEFINED_SYMBOLS=0",
    "-C", "link-arg=-sEXIT_RUNTIME=0"
)
$env:CARGO_TARGET_WASM32_UNKNOWN_EMSCRIPTEN_RUSTFLAGS = ($emFlags -join " ")

$profileArgs = @("--target", "wasm32-unknown-emscripten", "--features", "blotworx-ui-render", "--bin", "blotworx")
if ($Release) {
    $profileArgs += "--release"
    $outSub = "release"
} else {
    $outSub = "debug"
}

Write-Host "Building Blotworx Engine for wasm32-unknown-emscripten ($outSub)..."
cargo build @profileArgs
if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed with exit code $LASTEXITCODE"
}

$dist = "web\dist"
New-Item -ItemType Directory -Force -Path $dist | Out-Null
Copy-Item -Force "target\wasm32-unknown-emscripten\$outSub\blotworx.js" "$dist\blotworx.js"
Copy-Item -Force "target\wasm32-unknown-emscripten\$outSub\blotworx.wasm" "$dist\blotworx.wasm"
Copy-Item -Force "web\index.html" "$dist\index.html"

Write-Host "Web bundle ready in $dist"
Get-ChildItem $dist | Format-Table Name, Length
