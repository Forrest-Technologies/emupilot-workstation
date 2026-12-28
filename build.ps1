# Builds everything that ships into dist\: the app and EmuPilot Tools for both kinds of Windows guests.
$ErrorActionPreference = 'Stop'
$installer = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer'
$vswhere = Join-Path $installer 'vswhere.exe'
if (-not (Test-Path -LiteralPath $vswhere)) { throw 'Install Visual Studio C++ Build Tools first.' }
$installations = & $vswhere -products '*' -property installationPath

$hostArch = switch ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()) {
    'Arm64' { 'arm64' }
    'X64' { 'x64' }
    default { throw 'A Windows ARM64 or x64 host is required' }
}
$guests = [ordered]@{ arm64 = 'aarch64-pc-windows-msvc'; x64 = 'x86_64-pc-windows-msvc' }

# The newest Visual Studio is not always the one with libraries for every architecture, and the compiler only
# looks at the newest. Inside a developer environment it uses what the environment says.
function Build-Package([string]$Package, [string]$Architecture) {
    $toolset = $installations | ForEach-Object {
        Get-ChildItem "$_\VC\Tools\MSVC\*\lib\$Architecture\libcmt.lib" -ErrorAction SilentlyContinue
    } |
        Sort-Object { [version]$_.Directory.Parent.Parent.Name } | Select-Object -Last 1
    if (-not $toolset) { throw "No Visual Studio with C++ libraries for $Architecture was found" }
    # VC/Tools/MSVC/<version>/lib/<architecture>
    $vc = $toolset.Directory.Parent.Parent.Parent.Parent.Parent.FullName
    $setup = Join-Path $vc 'Auxiliary\Build\vcvarsall.bat'
    $environment = if ($Architecture -eq $hostArch) { $hostArch } else { "$($hostArch)_$Architecture" }
    $diagnostic = $false
    cmd /d /c "`"$setup`" $environment >nul && cargo build --color never --locked --release --package $Package --target $($guests[$Architecture])" 2>&1 | ForEach-Object {
        if ("$_" -match '^\s*(warning|error|note|help|advice|info)(\[[^]]+\])?:') { $diagnostic = $true }
        Write-Host $_
    }
    if ($diagnostic) { throw 'Cargo emitted a diagnostic.' }
    if ($LASTEXITCODE -ne 0) { throw "Building $Package for $Architecture failed" }
}

function Test-PackageMachine([string]$File, [string]$Architecture) {
    $expected = @{ arm64 = 0xAA64; x64 = 0x8664 }
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead((Resolve-Path -LiteralPath $File).Path))
    try {
        $reader.BaseStream.Position = 0x3c
        $reader.BaseStream.Position = $reader.ReadUInt32()
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne $expected[$Architecture]) {
            throw "$File is not a valid $Architecture PE image"
        }
    } finally {
        $reader.Dispose()
    }
}

$originalPath = $env:Path
Push-Location -LiteralPath $PSScriptRoot
try {
    $env:Path = "$installer;$originalPath"
    rustup target add $guests.Values
    if ($LASTEXITCODE -ne 0) { throw 'The compiler targets could not be installed' }

    New-Item -ItemType Directory -Force dist | Out-Null
    foreach ($architecture in $guests.Keys) {
        Build-Package 'emupilot-workstation' $architecture
        $app = "target\$($guests[$architecture])\release\emupilot-workstation.exe"
        Copy-Item $app "dist\emupilot-workstation-$architecture.exe"
        Test-PackageMachine "dist\emupilot-workstation-$architecture.exe" $architecture
        if ($architecture -eq $hostArch) { Copy-Item $app dist\ }
        Build-Package 'emupilot-tools' $architecture
        Copy-Item "target\$($guests[$architecture])\release\emupilot-tools.exe" "dist\emupilot-tools-$architecture.exe"
        Test-PackageMachine "dist\emupilot-tools-$architecture.exe" $architecture
    }
    Get-ChildItem dist | Select-Object Name, Length

} finally {
    $env:Path = $originalPath
    Pop-Location
}
