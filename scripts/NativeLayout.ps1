# Shared by Publish-Native.ps1 (dev registration) and Build-NativePackage.ps1 (Store / sideload package):
# builds the native exe and lays out a package folder (Looker.exe, logo PNGs, AppxManifest.xml, resources.pri).
# Dot-source it, then call New-NativeLayout.

function Find-SdkTool([string]$name) {
    $tool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\$name" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $tool) { throw "$name not found (Windows SDK)." }
    return $tool.FullName
}

# -Revision: the Identity Version's fourth field. Dev registration stamps a unique one (registering the same
# version from another folder is a silent no-op); a Store package keeps 0 (the Store requires it).
# -RequireCodecs: fail when the codec DLLs (scripts/Build-Codecs.ps1) are missing, rather than warn; a Store package
# without them can't open HEIC on machines without the paid HEVC Video Extension.
# -Publisher: replaces the manifest's Publisher, which must equal the signing certificate's subject (the GitHub
# release, signed with Trusted Signing, is its own package family beside the Store's).
# -CargoProfile: `release` (whole-program LTO, ~2 min a build: Store and GitHub packages) or `fast` (Cargo.toml's:
# no LTO, incremental, ~20 s after a change: the installs between releases).
#
# Throws when any file under $Dir holds the Windows user name (or the user folder's name), as 8-bit or UTF-16 text,
# any case: build paths such as C:\Users\<name>\.cargo\registry\... written into a binary.
function Assert-NoUserName([string]$Dir) {
    $names = @($env:USERNAME, (Split-Path $env:USERPROFILE -Leaf)) | Where-Object { $_ -and $_.Length -ge 3 } | Select-Object -Unique
    $latin1 = [Text.Encoding]::Latin1
    $found = foreach ($f in Get-ChildItem $Dir -Recurse -File) {
        $s = $latin1.GetString([IO.File]::ReadAllBytes($f.FullName))
        foreach ($n in $names) {
            $wide = $latin1.GetString([Text.Encoding]::Unicode.GetBytes($n))
            $at = $s.IndexOf($n, [StringComparison]::OrdinalIgnoreCase)
            if ($at -lt 0) { $at = $s.IndexOf($wide, [StringComparison]::OrdinalIgnoreCase) }
            if ($at -ge 0) {
                $from = [Math]::Max(0, $at - 30)
                $near = ($s.Substring($from, [Math]::Min(90, $s.Length - $from)) -replace '[^ -~]', '.')
                "$($f.FullName.Substring($Dir.Length + 1)): ...$near..."
                break
            }
        }
    }
    if ($found) {
        throw "These files hold the Windows user name (a build path); refusing to package them:`n$($found -join "`n")"
    }
}

function New-NativeLayout([string]$Root, [string]$OutDir, [int]$Revision = -1, [switch]$RequireCodecs, [string]$Publisher, [string]$CargoProfile = 'release') {
    $native = Join-Path $Root 'native'
    $target = $(if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Root 'native\target' })
    $exe = Join-Path $target "$CargoProfile\looker.exe"

    # This machine's build paths rewritten in the exe (the user folder holds the Windows user name).
    & (Join-Path $PSScriptRoot 'Update-PathRemap.ps1')

    Push-Location $native
    try {
        & cargo build --profile $CargoProfile 2>&1 | Out-Host   # not into the function's output (the version)
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
        # "Open in Looker" in File Explorer's menu: a small DLL of its own, always built for release.
        Push-Location shellext
        try { & cargo build --release 2>&1 | Out-Host }
        finally { Pop-Location }
        if ($LASTEXITCODE -ne 0) { throw "cargo build of shellext failed ($LASTEXITCODE)" }
    }
    finally {
        Pop-Location
    }

    # A fresh layout every time, so nothing stale (an old exe, a removed asset) lingers in the package.
    if (Test-Path $OutDir) { Remove-Item $OutDir -Recurse -Force }
    New-Item -ItemType Directory $OutDir | Out-Null
    New-Item -ItemType Directory (Join-Path $OutDir 'Assets') | Out-Null
    Copy-Item $exe (Join-Path $OutDir 'Looker.exe')
    # "Open folders in Looker"'s helper (folderhandler.rs copies it out of the package, so it outlives an uninstall).
    $helper = Join-Path (Split-Path $exe) 'looker-folder.exe'
    if (-not (Test-Path $helper)) { throw "looker-folder.exe missing: run cargo build --profile $CargoProfile" }
    Copy-Item $helper (Join-Path $OutDir 'looker-folder.exe')
    Copy-Item (Join-Path $target 'release\looker_shell.dll') (Join-Path $OutDir 'looker-shell.dll')
    Copy-Item (Join-Path $Root 'native\assets\*.png') (Join-Path $OutDir 'Assets')
    # Per-extension file type icons (scripts/New-FileIcons.ps1).
    Copy-Item (Join-Path $Root 'native\assets\FileIcons') (Join-Path $OutDir 'Assets\FileIcons') -Recurse

    # HEIC/AVIF fallback decoders and their licences (loaded only when WIC can't decode a file).
    $codecs = Join-Path $env:LOCALAPPDATA 'Looker\codecs'
    if (Test-Path (Join-Path $codecs 'heif.dll')) {
        Copy-Item $codecs (Join-Path $OutDir 'codecs') -Recurse
        Copy-Item (Join-Path $Root 'LICENSE') (Join-Path $OutDir 'codecs\licenses\Looker.txt')
        Copy-Item (Join-Path $Root 'native\assets\Fonts\Inter-LICENSE.txt') (Join-Path $OutDir 'codecs\licenses\Inter.txt')
        # The icons (LookerIcons*.ttf, built into the exe) are Lucide's (ISC and MIT).
        Copy-Item (Join-Path $Root 'native\assets\Fonts\Lucide-LICENSE.txt') (Join-Path $OutDir 'codecs\licenses\Lucide.txt')
        Copy-Item (Join-Path $Root 'native\assets\Fonts\Tabler-LICENSE.txt') (Join-Path $OutDir 'codecs\licenses\Tabler.txt')
        # The border beam and the distortion wave are ports of libraries.dev's (MIT): its notice ships with them.
        Copy-Item (Join-Path $Root 'native\assets\Licences\libraries-dev-LICENSE.txt') (Join-Path $OutDir 'codecs\licenses\libraries.dev.txt')
    }
    elseif ($RequireCodecs) { throw "Codec DLLs missing ($codecs): run scripts/Build-Codecs.ps1 first." }
    else { Write-Warning "Codec DLLs missing ($codecs): HEIC/AVIF need the Windows extensions in this build. Run scripts/Build-Codecs.ps1." }

    $manifest = Get-Content (Join-Path $native 'Package.appxmanifest') -Raw
    if ($Revision -ge 0) {
        $manifest = [regex]::Replace($manifest, '(<Identity[^>]*\sVersion=")(\d+)\.(\d+)\.(\d+)\.\d+(")', { param($m) "$($m.Groups[1].Value)$($m.Groups[2].Value).$($m.Groups[3].Value).$($m.Groups[4].Value).$Revision$($m.Groups[5].Value)" })
    }
    if ($Publisher) {
        $escaped = [Security.SecurityElement]::Escape($Publisher)
        $manifest = [regex]::Replace($manifest, '(<Identity[^>]*\sPublisher=")[^"]*(")', { param($m) "$($m.Groups[1].Value)$escaped$($m.Groups[2].Value)" })
    }
    $manifestPath = Join-Path $OutDir 'AppxManifest.xml'
    Set-Content $manifestPath $manifest -NoNewline

    # resources.pri: without it the shell can't pick Square44x44Logo.targetsize-24.png for "Square44x44Logo.png".
    $makepri = Find-SdkTool 'makepri.exe'
    $work = Join-Path ([IO.Path]::GetTempPath()) 'looker-pri'
    New-Item -ItemType Directory $work -Force | Out-Null
    $config = Join-Path $work 'priconfig.xml'
    & $makepri createconfig /cf $config /dq en-US /pv 10.0.0 /o | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "makepri createconfig failed ($LASTEXITCODE)" }
    # One resources.pri with every scale: the default config splits scales into resources.scale-*.pri for
    # resource packages, which a single (unbundled) package never installs.
    $cfg = [xml](Get-Content $config -Raw)
    foreach ($p in @($cfg.SelectNodes('//packaging'))) { [void]$p.ParentNode.RemoveChild($p) }
    $cfg.Save($config)
    & $makepri new /pr $OutDir /cf $config /mn $manifestPath /of (Join-Path $OutDir 'resources.pri') /o | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "makepri new failed ($LASTEXITCODE)" }

    # Nothing shipped may name the person who built it: build paths hold the Windows user name.
    # Update-PathRemap.ps1 keeps it out of the exes, the codec triplets out of the DLLs; this refuses what slips by.
    Assert-NoUserName $OutDir

    return ([xml]$manifest).Package.Identity.Version
}
