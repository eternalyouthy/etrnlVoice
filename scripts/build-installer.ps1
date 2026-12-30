# Builds one self-contained setup exe: the program, all models, llama-server and the VC++ runtime.
# Needs models/ and bin/ filled by download-models.ps1 -Scope all.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

function Invoke-Step([scriptblock]$Step) {
    & $Step
    if ($LASTEXITCODE -ne 0) { throw "Failed ($LASTEXITCODE): $Step" }
}

$models = 'en-ru-uk.tzf', 'en-es-it-pt.tzf', 'fr-de.tzf', 'pl-cs-sk.tzf', 'silero_vad.onnx', 'tinylid.bin', 'cleanup-1-q8_0.gguf'
foreach ($file in @($models | ForEach-Object { "models\$_" }) + 'bin\llama-server.exe') {
    if (-not (Test-Path $file)) { throw "Missing $file. Run scripts\download-models.ps1 -Scope all first." }
}

# llama-server needs the VC++ runtime, which a clean Windows does not have.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -property installationPath
$crt = Get-ChildItem "$vs\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT" -Directory | Sort-Object FullName | Select-Object -Last 1
if (-not $crt) { throw 'VC++ redistributable files not found in Visual Studio.' }

Invoke-Step { npm --prefix ui ci }
Invoke-Step { npm --prefix ui run build }
Invoke-Step { cargo build --release -p saytype -p saytype-setup }

$stage = Join-Path $root 'target\installer\files'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
foreach ($dir in 'bin', 'models', 'licenses') { New-Item -ItemType Directory -Force "$stage\$dir" | Out-Null }
Copy-Item 'target\release\saytype.exe' $stage
Copy-Item 'bin\*' "$stage\bin"
foreach ($dll in 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') {
    Copy-Item (Join-Path $crt.FullName $dll) "$stage\bin"
}
foreach ($file in $models) { Copy-Item "models\$file" "$stage\models" }
Copy-Item 'LICENSE' "$stage\licenses\sayType-LICENSE.txt"
Copy-Item 'vendor\tinyasr\LICENSE' "$stage\licenses\tinyasr-LICENSE.txt"
Copy-Item 'THIRD_PARTY_LICENSES\*' "$stage\licenses"

$version = (Get-Content 'setup\tauri.conf.json' -Raw | ConvertFrom-Json).version
$out = Join-Path $root "target\installer\sayType-$version-setup.exe"
Invoke-Step { & .\target\release\saytype-pack.exe target\release\saytype-setup.exe $stage $out }
Remove-Item -Recurse -Force $stage
Write-Output $out
