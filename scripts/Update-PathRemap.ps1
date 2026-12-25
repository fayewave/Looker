<#
.SYNOPSIS
    Writes .cargo/config.toml at the repo's root: rustc flags that rewrite this machine's build paths, so no user
    folder (and with it the Windows user name) is written into Looker's exes.

.DESCRIPTION
    rustc puts source paths in the exe (panic messages name the file): crates from the Cargo folder
    (%USERPROFILE%\.cargo\registry\...), files generated in the target folder, the repo itself. --remap-path-prefix
    rewrites each to a short neutral name. The flags hold this machine's paths, so the file is gitignored and made
    here from the environment; Cargo joins its rustflags with native/.cargo/config.toml's. NativeLayout.ps1 runs this
    before each build and refuses any packaged file that still holds the user name.

    A change to the file makes Cargo rebuild everything once (the flags are part of every crate's fingerprint), so
    the file is only rewritten when its text would change.
#>
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))

function Real([string]$path) {
    # The path as given and, when it runs through a junction (%LOCALAPPDATA%\Looker), where it really is.
    $full = [IO.Path]::GetFullPath($path)
    $out = @($full)
    $item = Get-Item -LiteralPath $full -ErrorAction SilentlyContinue
    while ($item) {
        if ($item.LinkType -eq 'Junction' -or $item.LinkType -eq 'SymbolicLink') {
            $target = $item.Target | Select-Object -First 1
            $out += Join-Path $target $full.Substring($item.FullName.TrimEnd('\').Length)
            break
        }
        $item = $item.Parent
    }
    $out
}

$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
# rustc applies the last matching flag: the user folder as a catch-all first, the more exact ones after it.
$maps = [ordered]@{}
$maps[$env:USERPROFILE] = 'user'
foreach ($p in Real $cargoHome) { $maps[$p] = 'cargo' }
foreach ($p in Real $rustupHome) { $maps[$p] = 'rustup' }
foreach ($p in Real $(if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'native\target' })) { $maps[$p] = 'target' }
$maps[$root] = 'looker'

$flags = foreach ($k in $maps.Keys) {
    foreach ($form in @($k, ($k -replace '\\', '/')) | Select-Object -Unique) {
        $f = "--remap-path-prefix=$form=$($maps[$k])"
        '"' + ($f -replace '\\', '\\') + '"'
    }
}
$text = @"
# Made by scripts/Update-PathRemap.ps1 from this machine's paths: not committed. Keeps the user folder out of the
# paths rustc writes into Looker's exes.
[target.x86_64-pc-windows-msvc]
rustflags = [
    $($flags -join ",`n    "),
]
"@
$file = Join-Path $root '.cargo\config.toml'
$old = if (Test-Path $file) { Get-Content $file -Raw } else { '' }
if ($old.TrimEnd() -ne $text.TrimEnd()) {
    New-Item -ItemType Directory -Force (Split-Path $file) | Out-Null
    Set-Content $file $text -Encoding utf8NoBOM
    Write-Host "Wrote $file (Cargo rebuilds everything once)."
}
