$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$env:Path = "$HOME\.cargo\bin;C:\TDM-GCC-64\bin;$env:Path"
$env:CARGO_NET_OFFLINE = "true"
# TDM-GCC packages its exception handling code inside libgcc.
if ((gcc '-print-file-name=libgcc_eh.a') -eq 'libgcc_eh.a') {
    New-Item -ItemType Directory -Force .\tdm | Out-Null
    'INPUT(-lgcc)' | Set-Content -Encoding Ascii .\tdm\libgcc_eh.a
    $env:RUSTFLAGS = "-Lnative=$PSScriptRoot\tdm"
}
windres -i assets/clipbridge.rc -O coff -o clipbridge.res
if ($LASTEXITCODE -ne 0) { throw "Resource build failed" }
cmd.exe /c "cargo +stable-gnu rustc --offline --locked --release -- -C link-arg=clipbridge.res > build.log 2>&1"
$result = $LASTEXITCODE
Get-Content build.log -Tail 16
if ($result -ne 0) { throw "Rust build failed" }

$release = (Resolve-Path .\target\release\clipbridge.exe).Path
$hash = (Get-FileHash $release).Hash
& "$env:ProgramFiles\Windows Defender\MpCmdRun.exe" -Scan -ScanType 3 -File $release
if ($LASTEXITCODE -ne 0 -or !(Test-Path $release) -or (Get-FileHash $release).Hash -ne $hash) {
    throw 'Release scan failed'
}
$app = Join-Path $env:LOCALAPPDATA 'ClipBridge'
$exe = Join-Path $app 'ClipBridge.exe'
New-Item -Type Directory -Force $app | Out-Null
Copy-Item $release $exe
if ((Get-FileHash $exe).Hash -ne $hash) { throw 'Installed file mismatch' }
$programs = [Environment]::GetFolderPath('Programs')
$path = Join-Path $programs 'ClipBridge.lnk'
$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut($path)
$link.TargetPath = $exe
$link.WorkingDirectory = $app
$link.IconLocation = "$exe,0"
$link.Description = 'Share copied text with your Mac over Thunderbolt'
$link.Save()
if ($shell.CreateShortcut($path).TargetPath -ne $exe) { throw 'Shortcut check failed' }
Get-Item $path, $exe | Select-Object FullName, Length
