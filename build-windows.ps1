# Builds the LLM-MS+ node and the ChatUCY app on Windows. From the unpacked folder, in a normal
# PowerShell:
#     powershell -ExecutionPolicy Bypass -File build-windows.ps1
# What is missing is installed with winget (part of Windows 10/11): Rust, and the Visual Studio
# Build Tools with "Desktop development with C++" (several GB; Windows asks for permission).
# The app also needs WebView2, which Windows 11 has.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$llmms = Join-Path $root 'node'
$out = Join-Path $root 'dist'
function Check($what) { if ($LASTEXITCODE -ne 0) { throw "$what failed" } }

# 0. The tools. Nothing is installed that is already there.
function Install($id, $extra) {
    if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {
        throw "winget is not available. Install '$id' by hand (see README.md), then run this again."
    }
    Write-Host "installing $id ..."
    $arguments = @('install', '--id', $id, '-e', '--source', 'winget', '--accept-package-agreements', '--accept-source-agreements')
    if ($extra) { $arguments += @('--override', $extra) }
    & winget @arguments
    Check "installing $id"
}
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
$env:Path = "$cargoBin;$env:Path"
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { Install 'Rustlang.Rustup' }
if (Get-Command rustup -ErrorAction SilentlyContinue) { rustup default stable-msvc; Check 'setting up Rust' }

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
function FindCpp {
    if (Test-Path $vswhere) {
        & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    }
}
$vs = FindCpp
if (-not $vs) {
    Install 'Microsoft.VisualStudio.2022.BuildTools' '--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
    $vs = FindCpp
}
if (-not $vs) {
    throw 'The C++ tools are not there. Open "Visual Studio Installer", add "Desktop development with C++", run this again.'
}
# Take the compiler's settings into this window, so that any PowerShell will do.
function LoadVs {
    $vcvars = Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'
    cmd /c "`"$vcvars`" > nul && set" | ForEach-Object {
        if ($_ -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($Matches[1])" -Value $Matches[2] }
    }
}
# The Windows SDK brings the basic headers (stdlib.h). The compiler can be there without it.
function HasSdk { @($env:INCLUDE -split ';' | Where-Object { $_ -and (Test-Path (Join-Path $_ 'stdlib.h')) }).Count -gt 0 }
if (-not (Get-Command cl -ErrorAction SilentlyContinue) -or -not (HasSdk)) { LoadVs }
if (-not (HasSdk)) {
    Write-Host 'adding the Windows SDK (Windows asks for permission) ...'
    $setup = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\setup.exe'
    $arguments = "modify --installPath `"$vs`" --add Microsoft.VisualStudio.Component.Windows11SDK.22621 --passive --norestart"
    Start-Process -FilePath $setup -ArgumentList $arguments -Verb RunAs -Wait
    LoadVs
}
if (-not (HasSdk)) {
    throw 'The Windows SDK is still missing. Open "Visual Studio Installer", press Modify, tick "Desktop development with C++" (with a Windows 11 SDK), then run this again.'
}
foreach ($tool in 'cargo', 'cl', 'lib', 'dumpbin', 'tar') {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { throw "'$tool' was not found. Restart the computer and run this again." }
}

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
