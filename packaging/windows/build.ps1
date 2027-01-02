# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds everything for a Windows release, into target\package\out: the
# installer, the portable zip and their checksums. The Firefox extension goes
# next to that folder: Mozilla has to sign it before Firefox takes it.
# Needs PowerShell 7 and Inno Setup 7.
param(
    # Inno Setup's compiler.
    [string] $Iscc = $env:ISCC,
    # Programs that are built already, to try the installer without waiting.
    [string] $Programs,
    # Another version, to try an update.
    [string] $Version
)
$ErrorActionPreference = 'Stop'

$root = (Resolve-Path "$PSScriptRoot\..\..").Path
$work = "$root\target\package"
if (-not $Iscc) {
    $places = 'ISCC.exe', "$env:ProgramFiles\Inno Setup 7\ISCC.exe", "$env:LOCALAPPDATA\Programs\Inno Setup 7\ISCC.exe"
    $Iscc = Get-Command $places -ErrorAction Ignore | Select-Object -First 1 -ExpandProperty Source
}
if (-not $Iscc -or -not (Test-Path $Iscc)) { throw 'Inno Setup 7 is needed. Pass -Iscc <path to ISCC.exe>.' }

$meta = cargo metadata --no-deps --format-version 1 --locked --manifest-path "$root\Cargo.toml" | ConvertFrom-Json
if (-not $Version) { $Version = ($meta.packages | Where-Object name -eq 'oxihaul-app').version }
$extension = (Get-Content "$root\extension\manifest.json" -Raw | ConvertFrom-Json).version

if (-not $Programs) {
    # The C runtime becomes part of the programs, so they start on a PC without
    # Microsoft's redistributable package.
    $before = $env:RUSTFLAGS
    $env:RUSTFLAGS = "$before -C target-feature=+crt-static".Trim()
    try {
        cargo build --release --locked --manifest-path "$root\Cargo.toml" -p oxihaul-app -p oxihaul-bridge -p oxihaul-cli
        if ($LASTEXITCODE) { exit $LASTEXITCODE }
    } finally {
        $env:RUSTFLAGS = $before
    }
    $Programs = "$root\target\release"
}

if (Test-Path $work) { Remove-Item $work -Recurse -Force }
$stage = (New-Item -ItemType Directory "$work\Oxihaul").FullName
$out = (New-Item -ItemType Directory "$work\out").FullName
foreach ($name in 'oxihaul', 'oxihaul-bridge', 'oxihaul-cli') { Copy-Item "$Programs\$name.exe" $stage }
Copy-Item "$root\LICENSE" "$stage\LICENSE.txt"
& "$PSScriptRoot\licences.ps1" -Out "$stage\THIRD-PARTY-LICENSES.html"

& $Iscc /Q "-dAppVersion=$Version" "-dSourceDir=$stage" "-o$out" "$PSScriptRoot\oxihaul.iss"
if ($LASTEXITCODE) { exit $LASTEXITCODE }

# The name is the one in crates/platform.
Set-Content "$stage\portable.txt" 'This file makes Oxihaul keep its data in this folder.'
Copy-Item "$PSScriptRoot\README.txt" $stage
Compress-Archive $stage "$out\oxihaul-$Version-portable.zip"
Compress-Archive ("manifest.json", "background.js", "formats.js", "links.js", "popup.html", "popup.js", "scan.js", "streams.js", "video.js", "icon.svg", "icon-off.svg", "_locales" | ForEach-Object { "$root\extension\$_" }) "$work\oxihaul-firefox-$extension.zip"

$sums = Get-ChildItem $out -File | Sort-Object Name | ForEach-Object {
    '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant(), $_.Name
}
[System.IO.File]::WriteAllText("$out\SHA256SUMS.txt", ($sums -join "`n") + "`n")
Get-ChildItem $out, $work -File | Format-Table Name, Length
