<#
.SYNOPSIS
    Regenerates every MSIX logo asset (all scales + targetsizes), the file-type icon, and AppIcon.ico
    from the brand mark SVG, and copies cleaned brand SVGs (mark, wordmark, full logo) into Assets/Brand for
    in-app vector use (SvgImageSource). Run from the repo root:

        pwsh scripts/Generate-Logos.ps1

    Assets land in native/assets; the package layout copies every PNG there, so new files need no other edit.

.DESCRIPTION
    The mark is exported from Affinity (brand/slices/looker_v4_mark.svg). Every <path> is parsed with its own
    chain of ancestor matrix() transforms into one GDI+ GraphicsPath in the SVG's viewBox space, fitted to each
    square by its bounds (centred) and filled with -Fill, 4x supersampled. Supported path commands:
    M L H V C Z (absolute and relative) — everything Affinity emits for flattened shapes.

    To adopt a new mark: export it from Affinity as a plain SVG with its text converted to curves, drop it in
    brand/slices, and point -MarkSvg at it (or update the default below).
#>
[CmdletBinding()]
param(
    [string]$OutDir = (Join-Path $PSScriptRoot '..\native\assets'),
    # v4: two mirrored shapes, no plate. The wordmark is Basteleur Bold as outlines: Affinity
    # exported live text (looker_v4_wordmark2.svg, which Direct2D can't draw) or a raster (looker_v4_wordmark.svg),
    # so looker_v4_wordmark_vector.svg is the font's glyphs laid out as the live-text export, checked against the
    # raster (99.5 % of pixels, the rest edge anti-aliasing). v3 (rounded plate with eyes): -MarkSvg
    # looker_v3_icon.svg -Fill 2B44FF -Plate 000000 -LightFill ''.
    [string]$MarkSvg = (Join-Path $PSScriptRoot '..\brand\slices\looker_v4_mark.svg'),
    [string]$WordmarkSvg = (Join-Path $PSScriptRoot '..\brand\slices\looker_v4_wordmark_vector.svg'),
    # No v4 full logo yet (nothing in the app uses one): empty skips it.
    [string]$FullSvg = '',
    # The mark's colour (hex): white, black on light themes (-LightFill) (2026-11-17, v4; Looker's blue
    # 2B44FF for v3 from 2026-11-16, the SVG's own red before). Empty: the mark SVG's fill.
    [string]$Fill = 'FFFFFF',
    # The plate under the mark, which shows through its eye cut-outs (hex; v3's mark only): empty for none.
    [string]$Plate = '',
    # Room left round the mark in each square, as a share of its side (0: the mark's longer side fills it).
    [double]$Pad = 0,
    # The light-theme taskbar/Start variant's colour (`_altform-lightunplated`, hex); empty: as the others.
    [string]$LightFill = '000000'
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$OutDir = [IO.Path]::GetFullPath($OutDir)
New-Item -ItemType Directory -Force $OutDir | Out-Null
New-Item -ItemType Directory -Force (Join-Path $OutDir 'Brand') | Out-Null

# --- Parse the mark SVG ------------------------------------------------------------------------------
$svgText = Get-Content -Raw $MarkSvg
if ($svgText -notmatch 'viewBox="([\d.\-]+)\s+([\d.\-]+)\s+([\d.\-]+)\s+([\d.\-]+)"') { throw "No viewBox in $MarkSvg" }
$vbX = [double]$Matches[1]; $vbY = [double]$Matches[2]; $vbW = [double]$Matches[3]; $vbH = [double]$Matches[4]

$fillColor = $null

function ConvertTo-GraphicsPath([string]$d) {
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $path.FillMode = [System.Drawing.Drawing2D.FillMode]::Alternate  # SVG default / Affinity evenodd
    $tokens = [regex]::Matches($d, '[MLHVCZmlhvcz]|-?\d*\.?\d+(?:e-?\d+)?') | ForEach-Object { $_.Value }
    $i = 0; $cmd = ''
    $cx = 0.0; $cy = 0.0; $sx = 0.0; $sy = 0.0
    function IsCmd($t) { $t -match '^[A-Za-z]$' }
    while ($i -lt $tokens.Count) {
        if (IsCmd $tokens[$i]) { $cmd = $tokens[$i]; $i++ }
        $rel = $cmd -cmatch '[a-z]'
        switch ($cmd.ToUpper()) {
            'M' {
                $x = [double]$tokens[$i]; $y = [double]$tokens[$i + 1]; $i += 2
                if ($rel) { $x += $cx; $y += $cy }
                $path.StartFigure()
                $cx = $x; $cy = $y; $sx = $x; $sy = $y
                $cmd = if ($rel) { 'l' } else { 'L' }  # implicit lineto after moveto
            }
            'L' {
                $x = [double]$tokens[$i]; $y = [double]$tokens[$i + 1]; $i += 2
                if ($rel) { $x += $cx; $y += $cy }
                $path.AddLine([float]$cx, [float]$cy, [float]$x, [float]$y)
                $cx = $x; $cy = $y
            }
            'H' {
                $x = [double]$tokens[$i]; $i++
                if ($rel) { $x += $cx }
                $path.AddLine([float]$cx, [float]$cy, [float]$x, [float]$cy)
                $cx = $x
            }
            'V' {
                $y = [double]$tokens[$i]; $i++
                if ($rel) { $y += $cy }
                $path.AddLine([float]$cx, [float]$cy, [float]$cx, [float]$y)
                $cy = $y
            }
            'C' {
                $x1 = [double]$tokens[$i]; $y1 = [double]$tokens[$i + 1]
                $x2 = [double]$tokens[$i + 2]; $y2 = [double]$tokens[$i + 3]
                $x = [double]$tokens[$i + 4]; $y = [double]$tokens[$i + 5]; $i += 6
                if ($rel) { $x1 += $cx; $y1 += $cy; $x2 += $cx; $y2 += $cy; $x += $cx; $y += $cy }
                $path.AddBezier([float]$cx, [float]$cy, [float]$x1, [float]$y1, [float]$x2, [float]$y2, [float]$x, [float]$y)
                $cx = $x; $cy = $y
            }
            'Z' {
                $path.CloseFigure()
                $cx = $sx; $cy = $sy
            }
            default { throw "Unsupported SVG path command '$cmd'" }
        }
    }
    return $path
}

# Every <path>, each through its own chain of ancestor matrix() transforms (v4's mark is two mirrored shapes, each
# nested in its own groups), into one GraphicsPath in the viewBox's space.
$xml = New-Object System.Xml.XmlDocument
$xml.XmlResolver = $null
$xml.LoadXml([regex]::Replace($svgText, '<!DOCTYPE[^>]*>', ''))
$markPath = New-Object System.Drawing.Drawing2D.GraphicsPath
$markPath.FillMode = [System.Drawing.Drawing2D.FillMode]::Alternate
function Add-Paths($node, [System.Drawing.Drawing2D.Matrix]$ctm) {
    foreach ($child in $node.ChildNodes) {
        if ($child.NodeType -ne [System.Xml.XmlNodeType]::Element) { continue }
        $m = $ctm.Clone()
        if ($child.GetAttribute('transform') -match 'matrix\(([^)]+)\)') {
            $v = $Matches[1] -split '[,\s]+' | ForEach-Object { [float]$_ }
            $m.Multiply((New-Object System.Drawing.Drawing2D.Matrix($v[0], $v[1], $v[2], $v[3], $v[4], $v[5])), [System.Drawing.Drawing2D.MatrixOrder]::Prepend)
        }
        if ($child.LocalName -eq 'path') {
            $p = ConvertTo-GraphicsPath $child.GetAttribute('d')
            $p.Transform($m)
            $script:markPath.AddPath($p, $false)
            if (-not $script:fillColor -and $child.GetAttribute('style') -match 'fill:\s*rgb\((\d+),\s*(\d+),\s*(\d+)\)') {
                $script:fillColor = [System.Drawing.Color]::FromArgb(255, [int]$Matches[1], [int]$Matches[2], [int]$Matches[3])
            }
        } elseif ($child.LocalName -eq 'g') {
            Add-Paths $child $m
        }
    }
}
Add-Paths $xml.DocumentElement (New-Object System.Drawing.Drawing2D.Matrix)
if ($markPath.PointCount -eq 0) { throw "No <path> in $MarkSvg" }
if (-not $fillColor) { $fillColor = [System.Drawing.Color]::FromArgb(255, 255, 2, 0) }
if ($Fill) {
    $fillColor = [System.Drawing.Color]::FromArgb(255, [Convert]::ToInt32($Fill.Substring(0, 2), 16), [Convert]::ToInt32($Fill.Substring(2, 2), 16), [Convert]::ToInt32($Fill.Substring(4, 2), 16))
}
$markBounds = $markPath.GetBounds()
# The light taskbar's and Start's (light theme) variant: -LightFill, else the same colour.
$lightColor = $null
if ($LightFill) {
    $lightColor = [System.Drawing.Color]::FromArgb(255, [Convert]::ToInt32($LightFill.Substring(0, 2), 16), [Convert]::ToInt32($LightFill.Substring(2, 2), 16), [Convert]::ToInt32($LightFill.Substring(4, 2), 16))
}

# The plate (v3's mark only: -Plate ''): the mark's largest figure (its rounded square, without the eye cut-outs),
# filled black under the mark so the eyes are black wherever the icon shows, not whatever is behind it.
#  Pulled in a hair so no black fringe shows round the plate's anti-aliased edge.
$platePath = $null
if ($Plate) {
    $plateArea = 0.0
    $iter = New-Object System.Drawing.Drawing2D.GraphicsPathIterator($markPath)
    for ($k = 0; $k -lt $iter.SubpathCount; $k++) {
        $sub = New-Object System.Drawing.Drawing2D.GraphicsPath
        $closed = $false
        [void]$iter.NextSubpath($sub, [ref]$closed)
        $b = $sub.GetBounds()
        if ($b.Width * $b.Height -gt $plateArea) { $plateArea = $b.Width * $b.Height; $platePath = $sub } else { $sub.Dispose() }
    }
    $iter.Dispose()
    $pb = $platePath.GetBounds()
    $inset = New-Object System.Drawing.Drawing2D.Matrix
    $inset.Translate([float]($pb.X + $pb.Width / 2), [float]($pb.Y + $pb.Height / 2))
    $inset.Scale(0.985, 0.985)
    $inset.Translate([float](-($pb.X + $pb.Width / 2)), [float](-($pb.Y + $pb.Height / 2)))
    $platePath.Transform($inset)
}
Write-Host ("Mark: {0}  viewBox {1}x{2}  path bounds {3:0.#},{4:0.#} {5:0.#}x{6:0.#}  fill #{7:X2}{8:X2}{9:X2}" -f `
    (Split-Path -Leaf $MarkSvg), $vbW, $vbH, $markBounds.X, $markBounds.Y, $markBounds.Width, $markBounds.Height, $fillColor.R, $fillColor.G, $fillColor.B)

# --- Draw the mark into a square of $size px at ($x,$y) ----------------------------------------------
function Draw-Icon([System.Drawing.Graphics]$g, [double]$x, [double]$y, [double]$size, $color) {
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic

    # The mark's own bounds fitted to the square, centred (v4's is wider than tall), `$Pad` of it left round it.
    $state = $g.Save()
    $b = $markBounds
    $s = $size * (1 - 2 * $Pad) / [Math]::Max($b.Width, $b.Height)
    $g.TranslateTransform([float]($x + ($size - $b.Width * $s) / 2), [float]($y + ($size - $b.Height * $s) / 2))
    $g.ScaleTransform([float]$s, [float]$s)
    $g.TranslateTransform([float](-$b.X), [float](-$b.Y))
    if ($platePath) {
        $plate = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, [Convert]::ToInt32($Plate.Substring(0, 2), 16), [Convert]::ToInt32($Plate.Substring(2, 2), 16), [Convert]::ToInt32($Plate.Substring(4, 2), 16)))
        $g.FillPath($plate, $platePath)
        $plate.Dispose()
    }
    $brush = New-Object System.Drawing.SolidBrush($(if ($color) { $color } else { $fillColor }))
    $g.FillPath($brush, $markPath)
    $brush.Dispose()
    $g.Restore($state)
}

function New-Canvas([int]$w, [int]$h) {
    $bmp = New-Object System.Drawing.Bitmap($w, $h, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.Clear([System.Drawing.Color]::Transparent)
    return @($bmp, $g)
}

# Supersample 4x then downscale: GDI+ AA alone is coarse at 16-32 px.
function Render-Icon([int]$w, [int]$h, [double]$iconSize, [string]$path, $color = $null) {
    $ss = 4
    $bmp, $g = New-Canvas ($w * $ss) ($h * $ss)
    Draw-Icon $g (($w - $iconSize) / 2 * $ss) (($h - $iconSize) / 2 * $ss) ($iconSize * $ss) $color
    $g.Dispose()

    $out, $go = New-Canvas $w $h
    $go.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $go.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $go.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
    $go.DrawImage($bmp, 0, 0, $w, $h)
    $go.Dispose(); $bmp.Dispose()
    $out.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $out.Dispose()
    Write-Host ("  {0,-56} {1}x{2}" -f (Split-Path -Leaf $path), $w, $h)
}

$scales = @(100, 125, 150, 200, 400)
function S([int]$base, [int]$scale) { [int][Math]::Round($base * $scale / 100.0) }

Write-Host "Tiles / logos:"
foreach ($sc in $scales) {
    # The mark is a full-bleed rounded plate, so it fills the small square tiles; the larger tiles and the
    # splash get breathing room around it.
    Render-Icon (S 44 $sc)  (S 44 $sc)  (S 44 $sc)              (Join-Path $OutDir "Square44x44Logo.scale-$sc.png")
    Render-Icon (S 150 $sc) (S 150 $sc) (S 150 $sc * 0.66)      (Join-Path $OutDir "Square150x150Logo.scale-$sc.png")
    Render-Icon (S 310 $sc) (S 150 $sc) (S 150 $sc * 0.66)      (Join-Path $OutDir "Wide310x150Logo.scale-$sc.png")
    Render-Icon (S 50 $sc)  (S 50 $sc)  (S 50 $sc)              (Join-Path $OutDir "StoreLogo.scale-$sc.png")
    Render-Icon (S 620 $sc) (S 300 $sc) (S 300 $sc * 0.5)       (Join-Path $OutDir "SplashScreen.scale-$sc.png")
    Render-Icon (S 24 $sc)  (S 24 $sc)  (S 24 $sc)              (Join-Path $OutDir "LockScreenLogo.scale-$sc.png")
}
# The manifest's <Logo> file itself (makepri picks the scales; this is the unqualified fallback).
Copy-Item (Join-Path $OutDir 'StoreLogo.scale-100.png') (Join-Path $OutDir 'StoreLogo.png') -Force

Write-Host "Taskbar / shell targetsizes:"
$targets = @(16, 20, 24, 32, 40, 48, 64, 256)
foreach ($t in $targets) {
    # Plated (Start/taskbar composes on the accent plate), unplated (taskbar), light-unplated (light taskbar and
    # Start): the last in -LightFill (black: a white mark vanishes on them).
    Render-Icon $t $t $t (Join-Path $OutDir "Square44x44Logo.targetsize-$t.png")
    Render-Icon $t $t $t (Join-Path $OutDir "Square44x44Logo.targetsize-${t}_altform-unplated.png")
    Render-Icon $t $t $t (Join-Path $OutDir "Square44x44Logo.targetsize-${t}_altform-lightunplated.png") $lightColor
    # (File-type icons are per extension: scripts/New-FileIcons.ps1.)
}

# --- AppIcon.ico (window/taskbar icon via AppWindow.SetIcon): PNG-compressed frames ------------------
Write-Host "AppIcon.ico:"
$frames = @(16, 24, 32, 48, 64, 128, 256)
$blobs = foreach ($f in $frames) {
    $tmp = Join-Path ([IO.Path]::GetTempPath()) "looker-ico-$f.png"
    Render-Icon $f $f $f $tmp
    , [IO.File]::ReadAllBytes($tmp)
    Remove-Item $tmp
}
$ms = New-Object IO.MemoryStream
$bw = New-Object IO.BinaryWriter($ms)
$bw.Write([uint16]0); $bw.Write([uint16]1); $bw.Write([uint16]$frames.Count)
$offset = 6 + 16 * $frames.Count
for ($i = 0; $i -lt $frames.Count; $i++) {
    $f = $frames[$i]; $blob = $blobs[$i]
    $bw.Write([byte]$(if ($f -ge 256) { 0 } else { $f }))
    $bw.Write([byte]$(if ($f -ge 256) { 0 } else { $f }))
    $bw.Write([byte]0); $bw.Write([byte]0)           # palette, reserved
    $bw.Write([uint16]1); $bw.Write([uint16]32)      # planes, bpp
    $bw.Write([uint32]$blob.Length); $bw.Write([uint32]$offset)
    $offset += $blob.Length
}
foreach ($blob in $blobs) { $bw.Write($blob) }
$bw.Flush()
[IO.File]::WriteAllBytes((Join-Path $OutDir 'AppIcon.ico'), $ms.ToArray())
$bw.Dispose()
Write-Host "  AppIcon.ico ($($frames -join ','))"

# --- Cleaned brand SVGs for in-app SvgImageSource ---------------------------------------------------
# Direct2D's SVG parser wants plain SVG: drop the DOCTYPE and Affinity's serif: namespace, and turn the
# style="fill:...;fill-rule:..." declarations into presentation attributes it definitely understands.
Write-Host "Brand SVGs:"
function Clean-Svg([string]$src, [string]$dst) {
    $t = Get-Content -Raw $src
    $t = [regex]::Replace($t, '<!DOCTYPE[^>]*>\s*', '')
    $t = [regex]::Replace($t, '\s+xmlns:serif="[^"]*"', '')
    $t = [regex]::Replace($t, '\s+xml:space="preserve"', '')
    # Percent sizes confuse SvgImageSource's intrinsic-size logic; use the viewBox size in user units.
    if ($t -match 'viewBox="[\d.\-]+\s+[\d.\-]+\s+([\d.]+)\s+([\d.]+)"') {
        $t = $t -replace 'width="100%"', ('width="{0}"' -f $Matches[1]) -replace 'height="100%"', ('height="{0}"' -f $Matches[2])
    }
    $t = [regex]::Replace($t, 'style="([^"]*)"', {
        param($m)
        $attrs = foreach ($decl in ($m.Groups[1].Value -split ';')) {
            if ($decl.Trim() -eq '') { continue }
            $k, $v = $decl.Split(':', 2) | ForEach-Object { $_.Trim() }
            if ($v -match '^rgb\((\d+),\s*(\d+),\s*(\d+)\)$') { $v = '#{0:X2}{1:X2}{2:X2}' -f [int]$Matches[1], [int]$Matches[2], [int]$Matches[3] }
            '{0}="{1}"' -f $k, $v
        }
        $attrs -join ' '
    })
    [IO.File]::WriteAllText($dst, $t, [Text.UTF8Encoding]::new($false))
    Write-Host ("  {0,-56} from {1}" -f (Split-Path -Leaf $dst), (Split-Path -Leaf $src))
}
Clean-Svg $MarkSvg     (Join-Path $OutDir 'Brand\looker_mark.svg')
Clean-Svg $WordmarkSvg (Join-Path $OutDir 'Brand\looker_wordmark.svg')
if ($FullSvg) { Clean-Svg $FullSvg (Join-Path $OutDir 'Brand\looker_full.svg') }

$markPath.Dispose()
