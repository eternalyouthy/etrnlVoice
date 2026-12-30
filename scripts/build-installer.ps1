# Builds the setup exe: the program, llama-server and the VC++ runtime. The setup downloads the models
# (models.json) itself. Needs bin/ filled by download-models.ps1 -Scope runtime.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

function Invoke-Step([scriptblock]$Step) {
    & $Step
    if ($LASTEXITCODE -ne 0) { throw "Failed ($LASTEXITCODE): $Step" }
}

if (-not (Test-Path 'bin\llama-server.exe')) {
    throw 'Missing bin\llama-server.exe. Run scripts\download-models.ps1 -Scope runtime first.'
}

# llama-server needs the VC++ runtime, which a clean Windows does not have.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -property installationPath
$crt = Get-ChildItem "$vs\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT" -Directory | Sort-Object FullName | Select-Object -Last 1
if (-not $crt) { throw 'VC++ redistributable files not found in Visual Studio.' }

Invoke-Step { npm --prefix ui ci }
Invoke-Step { npm --prefix ui run build }
Invoke-Step { cargo build --release -p typeless -p typeless-setup }

$stage = Join-Path $root 'target\installer\files'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
foreach ($dir in 'bin', 'licenses') { New-Item -ItemType Directory -Force "$stage\$dir" | Out-Null }
Copy-Item 'target\release\typeless-voice.exe' $stage
Copy-Item 'bin\*' "$stage\bin"
foreach ($dll in 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') {
    Copy-Item (Join-Path $crt.FullName $dll) "$stage\bin"
}
Copy-Item 'LICENSE' "$stage\licenses\typeless-LICENSE.txt"
Copy-Item 'vendor\tinyasr\LICENSE' "$stage\licenses\tinyasr-LICENSE.txt"
Copy-Item 'THIRD_PARTY_LICENSES\*' "$stage\licenses"

$version = (Get-Content 'setup\tauri.conf.json' -Raw | ConvertFrom-Json).version
$out = Join-Path $root "target\installer\typeless-$version-setup.exe"
Invoke-Step { & .\target\release\typeless-pack.exe target\release\typeless-setup.exe $stage $out }
Remove-Item -Recurse -Force $stage
Write-Output $out
