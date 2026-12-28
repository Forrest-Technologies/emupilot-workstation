# Private device build only. The staging directory contains third-party Android binaries and media.
param(
    [switch]$UpdateOnly,
    [Parameter(Mandatory)][string]$Stage,
    [Parameter(Mandatory)][string]$Iso,
    [Parameter(Mandatory)][string]$Sdk,
    [string]$Ndk = "$env:LOCALAPPDATA\Android\Sdk\ndk\28.2.13676358",
    [string]$BuildTools = '37.0.0'
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$tools = "$Sdk\build-tools\$BuildTools"
$Stage = (Resolve-Path $Stage).Path
$Iso = (Resolve-Path $Iso).Path
if ((Get-FileHash $Iso).Hash -ne '81f50cab6bf7737a24e5fcac660d70fac1109f713d00856997177f8d3e37cd45') { throw 'Expected Alpine Standard 3.25.1 aarch64 ISO' }
$dest = "$repo\dist"
New-Item -ItemType Directory -Force $dest | Out-Null
$suffix = if ($UpdateOnly) { '-update' } else { '' }
$out = "$dest\EmuPilot-ARM64-preview-3$suffix.apk"
$temp = Join-Path ([IO.Path]::GetTempPath()) ("emupilot-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $temp | Out-Null
$unsigned = "$temp\unsigned.apk"
$aligned = "$temp\aligned.apk"
$keystore = "$env:USERPROFILE\.android\emupilot-preview.p12"
$platform = "$Sdk\platforms\android-36\android.jar"
function Test-ExitCode { if ($LASTEXITCODE -ne 0) { throw "External tool exited with $LASTEXITCODE" } }
Push-Location $repo
try {
    $clang = "$Ndk\toolchains\llvm\prebuilt\windows-x86_64\bin"
    $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = "$clang\aarch64-linux-android28-clang.cmd"
    $env:CC_aarch64_linux_android = $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER
    $env:AR_aarch64_linux_android = "$clang\llvm-ar.exe"
    $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS = '-C link-arg=-Wl,-z,max-page-size=16384'
    $diagnostic = $false
    cargo build --color never --locked --target aarch64-linux-android -p emupilot-android -p emupilot-space --release 2>&1 | ForEach-Object {
        if ("$_" -match '^\s*(warning|error|note|help|advice|info)(\[[^]]+\])?:') { $diagnostic = $true }
        Write-Host $_
    }
    if ($diagnostic) { throw 'Cargo emitted a diagnostic.' }
    Test-ExitCode
    & "$tools\aapt2.exe" compile --dir "$PSScriptRoot\res" -o "$temp\res.zip"
    Test-ExitCode
    & "$tools\aapt2.exe" link -I $platform --manifest "$PSScriptRoot\AndroidManifest.xml" -o $unsigned "$temp\res.zip"
    Test-ExitCode
    $java = (Get-ChildItem "$PSScriptRoot\java\com\forresttechnologies\emupilot\*.java").FullName
    javac -encoding UTF-8 '-Xlint:all,-options' -Werror -source 11 -target 11 -classpath $platform -d "$temp\classes" $java
    Test-ExitCode
    $classes = (Get-ChildItem "$temp\classes" -Recurse -Filter *.class).FullName
    & "$tools\d8.bat" --release --min-api 28 --lib $platform --output $temp $classes
    Test-ExitCode
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::Open($unsigned, 'Update')
    try {
        $files = Get-ChildItem -LiteralPath $Stage -Recurse -File
        foreach ($f in $files) {
            $name = $f.FullName.Substring($Stage.Length+1).Replace('\','/')
            if ($name -notmatch '^(assets/|lib/arm64-v8a/lib[^/]+\.so$)') { throw "Unexpected staged file $name" }
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,$f.FullName,$name,'Optimal') | Out-Null
        }
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,"$temp\classes.dex",'classes.dex','Optimal') | Out-Null
        $built = "$repo\target\aarch64-linux-android\release"
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,"$built\libemupilot_android.so",'lib/arm64-v8a/libemupilot_android.so','Optimal') | Out-Null
        # Android only lets apps start programs that came as libraries.
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,"$built\emupilot-space",'lib/arm64-v8a/libemupilot_space.so','Optimal') | Out-Null
        & tar.exe -xf $Iso -C $temp boot/vmlinuz-lts boot/initramfs-lts
        Test-ExitCode
        foreach ($name in 'vmlinuz-lts','initramfs-lts') {
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,"$temp\boot\$name","assets/$name",'Optimal') | Out-Null
            Remove-Item -LiteralPath "$temp\boot\$name"
        }
        Remove-Item -LiteralPath "$temp\boot"
        if (!$UpdateOnly) {
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,$Iso,'assets/alpine.iso','NoCompression') | Out-Null
        }
    } finally { $zip.Dispose() }
    & "$tools\zipalign.exe" -P 16 -f 4 $unsigned $aligned
    Test-ExitCode
    if (!(Test-Path $keystore)) {
        New-Item -Force -ItemType Directory "$env:USERPROFILE\.android" | Out-Null
        keytool -genkeypair -keystore $keystore -storetype PKCS12 -storepass android -alias preview -keyalg RSA -keysize 3072 -validity 3650 -dname 'CN=EmuPilot local testing only'
        Test-ExitCode
    }
    & "$tools\apksigner.bat" sign --ks $keystore --ks-pass pass:android --ks-key-alias preview --v4-signing-enabled false --out $out $aligned
    Test-ExitCode
    & "$tools\apksigner.bat" verify --verbose $out
    Test-ExitCode
    & "$tools\zipalign.exe" -c -P 16 4 $out
    Test-ExitCode
    Get-FileHash $out
} finally {
    Pop-Location
    foreach ($path in $unsigned,$aligned,"$temp\res.zip","$temp\classes.dex") { if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path } }
    if (Test-Path -LiteralPath "$temp\classes") { Remove-Item -LiteralPath "$temp\classes" -Recurse }
    if (!(Get-ChildItem -LiteralPath $temp -Force)) { Remove-Item -LiteralPath $temp }
}
