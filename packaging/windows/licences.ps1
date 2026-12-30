# SPDX-License-Identifier: GPL-3.0-or-later
#
# Writes the licences of every library in the Windows programs to one page.
# Uses only cargo and the sources that it has downloaded for the build.
param([Parameter(Mandatory)] [string] $Out)
$ErrorActionPreference = 'Stop'

$root = Resolve-Path "$PSScriptRoot\..\.."
$meta = cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc `
    --manifest-path "$root\Cargo.toml" | ConvertFrom-Json -Depth 100
if ($LASTEXITCODE) { exit $LASTEXITCODE }
$packages = @{}
$meta.packages | ForEach-Object { $packages[$_.id] = $_ }
$nodes = @{}
$meta.resolve.nodes | ForEach-Object { $nodes[$_.id] = $_ }

# Everything the three programs need, but not what only builds or tests them.
$used = [System.Collections.Generic.HashSet[string]]::new()
$next = [System.Collections.Generic.Stack[string]]::new()
foreach ($name in 'oxihaul-app', 'oxihaul-bridge', 'oxihaul-cli') {
    $next.Push(($meta.packages | Where-Object name -eq $name).id)
}
while ($next.Count) {
    $id = $next.Pop()
    if (-not $used.Add($id)) { continue }
    foreach ($dependency in $nodes[$id].deps) {
        if ($dependency.dep_kinds | Where-Object { $null -eq $_.kind }) { $next.Push($dependency.pkg) }
    }
}

$html = { param($text) [System.Net.WebUtility]::HtmlEncode($text) }
$own = $meta.workspace_members
$texts = [ordered]@{}
$without = @()
$libraries = $used | Where-Object { $_ -notin $own } | ForEach-Object { $packages[$_] } | Sort-Object name, version
foreach ($library in $libraries) {
    $folder = Split-Path $library.manifest_path
    $files = @(Get-ChildItem $folder -File | Where-Object Name -Match '^(licen[cs]e|copying|copyright|notice|unlicense)')
    foreach ($sub in Get-ChildItem $folder -Directory | Where-Object Name -Match '^licen[cs]es?$') {
        $files += @(Get-ChildItem $sub.FullName -File)
    }
    if (-not $files) { $without += $library; continue }
    foreach ($file in $files) {
        $text = (Get-Content $file.FullName -Raw) -replace "`r`n", "`n"
        if (-not "$text".Trim()) { continue }
        if (-not $texts.Contains($text)) { $texts[$text] = @() }
        $texts[$text] += "$($library.name) $($library.version)"
    }
}
if ($libraries.Count -lt 50) { throw "only $($libraries.Count) libraries were found" }

$page = [System.Text.StringBuilder]::new()
[void]$page.Append(@'
<!DOCTYPE html>
<html lang="en">
<meta charset="utf-8">
<title>Licences of the libraries in Oxihaul</title>
<style>
:root { color-scheme: light dark; }
body { font: 15px/1.5 system-ui, sans-serif; max-width: 48rem; margin: 2rem auto; padding: 0 1rem; }
pre { white-space: pre-wrap; font-size: 12px; border: 1px solid #8886; border-radius: 6px; padding: 1rem; }
</style>
<h1>Licences of the libraries in Oxihaul</h1>
<p>Oxihaul itself is under the GNU General Public License, version 3 or later: see LICENSE.txt.</p>
<ul>

'@)
foreach ($library in $libraries) {
    $link = if ("$($library.repository)" -match '^https?://') { $library.repository } else { "https://crates.io/crates/$($library.name)" }
    $licence = if ($library.license) { $library.license } else { 'see its text below' }
    [void]$page.AppendLine("<li><a href=""$(& $html $link)"">$(& $html $library.name) $(& $html $library.version)</a>: $(& $html $licence)</li>")
}
[void]$page.AppendLine('</ul>')
if ($without) {
    [void]$page.AppendLine('<h2>Libraries that come without the text of their licence</h2><ul>')
    foreach ($library in $without) {
        $by = if ($library.authors) { ' by ' + ($library.authors -join ', ') } else { '' }
        [void]$page.AppendLine("<li>$(& $html "$($library.name) $($library.version)$by"): $(& $html $library.license), as below</li>")
    }
    [void]$page.AppendLine('</ul>')
}
[void]$page.AppendLine("<h2>Inter, the font</h2><pre>$(& $html (Get-Content "$root\crates\app\fonts\OFL.txt" -Raw))</pre>")
foreach ($text in $texts.Keys) {
    $names = ($texts[$text] | Sort-Object -Unique) -join ', '
    [void]$page.AppendLine("<h2>$(& $html $names)</h2><pre>$(& $html $text.Trim())</pre>")
}
[System.IO.File]::WriteAllText($Out, $page.ToString())
Write-Host "$($libraries.Count) libraries, $($texts.Count) texts, $($without.Count) without a text of their own"
