# PDFium (Google's PDF engine, Chrome's; BSD-3-Clause), the prebuilt Windows x64 build from
# github.com/bblanchon/pdfium-binaries, pinned to a release and checked against its SHA-256. Looker uses it to read
# where the text is on a PDF's pages (selecting and copying text); pages still render through Windows' own PDF
# renderer. Kept in %LOCALAPPDATA%\Looker\pdfium and downloaded once.
#
# Copies pdfium.dll and its licence into each -OutDir (Build-Codecs.ps1 calls it for the package's codecs folder).
# Run alone: pwsh scripts/Get-Pdfium.ps1   (the package's codecs and the dev builds' codecs folders)
param([string[]]$OutDir)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent

$tag = 'chromium/8179'
$sha = '836A77C9053F624839C66010CDDEA7B675628A36B8831D2330178BB169D241B6'
$cache = Join-Path $env:LOCALAPPDATA "Looker\pdfium\$($tag -replace '/', '-')"
$tgz = Join-Path $cache 'pdfium-win-x64.tgz'
New-Item -ItemType Directory $cache -Force | Out-Null
if (-not (Test-Path $tgz) -or (Get-FileHash $tgz -Algorithm SHA256).Hash -ne $sha) {
    Invoke-WebRequest "https://github.com/bblanchon/pdfium-binaries/releases/download/$tag/pdfium-win-x64.tgz" -OutFile $tgz
    if ((Get-FileHash $tgz -Algorithm SHA256).Hash -ne $sha) { Remove-Item $tgz; throw "pdfium-win-x64.tgz doesn't match its hash" }
}
$x = Join-Path $cache 'x'
if (-not (Test-Path (Join-Path $x 'bin\pdfium.dll'))) {
    New-Item -ItemType Directory $x -Force | Out-Null
    tar -xzf $tgz -C $x
    if ($LASTEXITCODE -ne 0) { throw "couldn't unpack $tgz" }
}

if (-not $OutDir) {
    $OutDir = @(Join-Path $env:LOCALAPPDATA 'Looker\codecs')
    foreach ($p in 'release', 'fast', 'debug') {
        $d = Join-Path $(if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'native\target' }) "$p\codecs"
        if (Test-Path $d) { $OutDir += $d }
    }
}
foreach ($o in $OutDir) {
    New-Item -ItemType Directory (Join-Path $o 'licenses') -Force | Out-Null
    Copy-Item (Join-Path $x 'bin\pdfium.dll') $o -Force
    Copy-Item (Join-Path $x 'LICENSE') (Join-Path $o 'licenses\pdfium.txt') -Force
    "pdfium.dll -> $o"
}
