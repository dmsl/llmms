# Builds the LLM-MS+ node and the ChatUCY app on Windows. Run it in
# "x64 Native Tools Command Prompt for VS 2022" -> powershell, from the unpacked bundle:
#     powershell -ExecutionPolicy Bypass -File build-windows.ps1
# Needs: Rust (https://rustup.rs, MSVC toolchain) and the Visual Studio Build Tools with
# "Desktop development with C++". The app also needs WebView2 (part of Windows 11).
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$llmms = Join-Path $root 'node'
$out = Join-Path $root 'dist'
foreach ($tool in 'cargo', 'cl', 'lib', 'dumpbin', 'tar') {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { throw "'$tool' not found. Use the x64 Native Tools Command Prompt and install Rust." }
}
function Check($what) { if ($LASTEXITCODE -ne 0) { throw "$what failed" } }

# 1. The engine, as published for Skippy v0.80.0 (the same version as on Linux).
$engine = Join-Path $root 'engine'
$archive = Join-Path $root 'engine.tar.gz'
$url = 'https://github.com/Mesh-LLM/mesh-llm/releases/download/v0.80.0/meshllm-native-runtime-windows-x86_64-cpu.tar.gz'
$sha = '3661f6540232266b2fd091376c5c18ec27d442b4ba10bfb9fa49c786f8f4418d'
if (-not (Test-Path (Join-Path $engine 'done'))) {
    if (-not (Test-Path $archive)) { Invoke-WebRequest -Uri $url -OutFile $archive }
    if ((Get-FileHash $archive -Algorithm SHA256).Hash.ToLower() -ne $sha) { throw 'the engine download has the wrong checksum' }
    New-Item -ItemType Directory -Force $engine | Out-Null
    tar -xzf $archive -C $engine; Check 'unpacking the engine'
    New-Item -ItemType File (Join-Path $engine 'done') | Out-Null
}
$dlls = Get-ChildItem -Recurse $engine -Filter llama.dll | Select-Object -First 1
if (-not $dlls) { throw 'llama.dll is not in the engine download' }
$dlls = $dlls.DirectoryName

# 2. Select's bridge. Windows needs an import library to link against each engine DLL.
$work = Join-Path $root 'work'
New-Item -ItemType Directory -Force $work, "$out\lib", "$out\select" | Out-Null
foreach ($name in 'llama', 'ggml', 'ggml-base') {
    $exports = dumpbin /nologo /exports (Join-Path $dlls "$name.dll"); Check "reading $name.dll"
    $names = $exports | ForEach-Object { if ($_ -match '^\s+\d+\s+[0-9A-F]+\s+[0-9A-F]{8}\s+(\S+)') { $Matches[1] } }
    @('EXPORTS') + $names | Set-Content -Encoding ascii (Join-Path $work "$name.def")
    lib /nologo /machine:x64 "/def:$work\$name.def" "/out:$work\$name.lib" | Out-Null; Check "making $name.lib"
}
cl /nologo /O2 /LD /MD "/I$llmms\embed\llama.cpp\include" "/I$llmms\embed\llama.cpp\ggml\include" `
    "$llmms\rust\node\select\embed.c" "/Fo$work\\" "/Fe$out\select\llmms_embed.dll" `
    /link "$work\llama.lib" "$work\ggml.lib" "$work\ggml-base.lib"; Check 'building llmms_embed.dll'

# 3. The node (command line) and the app.
$env:CARGO_TARGET_DIR = Join-Path $root 'target'
Push-Location "$llmms\rust\node"; cargo build --release; Check 'building the node'; Pop-Location
Push-Location "$root\desktop\src-tauri"; cargo build --release --features tauri/custom-protocol; Check 'building the app'; Pop-Location

# 4. A folder that runs.
Copy-Item "$dlls\*.dll" "$out\lib\"
Copy-Item "$llmms\select\select.bin", "$llmms\select\minilm.gguf" "$out\select\"
Copy-Item "$env:CARGO_TARGET_DIR\release\llmms-node.exe", "$env:CARGO_TARGET_DIR\release\chatucy-desktop.exe" $out
if (Test-Path "$root\bootstrap.txt") { Copy-Item "$root\bootstrap.txt" $out }
@'
@echo off
rem The command-line node with the engine that came with it:  llmms serve ...
set "LLMMS_ENGINE=%~dp0lib"
set "PATH=%~dp0lib;%PATH%"
"%~dp0llmms-node.exe" %*
'@ | Set-Content -Encoding ascii "$out\llmms.cmd"
@'
@echo off
set "LLMMS_ENGINE=%~dp0lib"
set "PATH=%~dp0lib;%PATH%"
start "" "%~dp0chatucy-desktop.exe"
'@ | Set-Content -Encoding ascii "$out\ChatUCY.cmd"
Write-Host "`nDone. Start $out\ChatUCY.cmd (the app) or $out\llmms.cmd (the command line)."
