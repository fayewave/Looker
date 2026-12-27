<#
.SYNOPSIS
    Draws the logo tile, the white mark on black: brand/slices/looker_icon.png (the README's, 300 px, continuous
    corners), and with -StoreDir the Store's pictures too (the same 300 px one, and 1080 and 2160 px full squares).

        pwsh scripts/New-LogoTile.ps1

.DESCRIPTION
    The mark is native/assets/Brand/looker_mark.svg. The corners are the app's own (native/src/squircle.rs).
#>
[CmdletBinding()]
param(
    [string]$Out = (Join-Path $PSScriptRoot '..\brand\slices\looker_icon.png'),
    [string]$StoreDir = '',
    # The mark's width as a share of the tile's.
    [double]$Mark = 0.70,
    # The corner radius as a share of the tile's side.
    [double]$Radius = 42 / 300
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationCore, WindowsBase

# --- The mark: every <path> through its own chain of matrix() transforms -----------------------------
$markGeometry = [Windows.Media.GeometryGroup]::new()
function Add-MarkPaths($node, [Windows.Media.Matrix]$ctm) {
    foreach ($child in $node.ChildNodes) {
        if ($child.NodeType -ne [Xml.XmlNodeType]::Element) { continue }
        $m = $ctm
        if ($child.GetAttribute('transform') -match 'matrix\(([^)]+)\)') {
            $m = [Windows.Media.Matrix]::Multiply([Windows.Media.Matrix]::Parse($Matches[1]), $ctm)
        }
        if ($child.LocalName -eq 'path') {
            $g = [Windows.Media.Geometry]::Parse($child.GetAttribute('d')).Clone()
            $g.Transform = [Windows.Media.MatrixTransform]::new($m)
            $markGeometry.Children.Add($g)
        } else {
            Add-MarkPaths $child $m
        }
    }
}
$svg = [xml](Get-Content -Raw (Join-Path $PSScriptRoot '..\native\assets\Brand\looker_mark.svg'))
Add-MarkPaths $svg.DocumentElement ([Windows.Media.Matrix]::Identity)
$bounds = $markGeometry.Bounds

# --- The tile: a square of side $s with squircle.rs's APPLE corner, in radii back along the edge and in from it
$corner = @(
    @(1.5286648, 0), @(1.088493, 0), @(0.8684069, 0), @(0.6699343, 0.065496), @(0.3728283, 0.187617),
    @(0.187617, 0.3728283), @(0.065496, 0.6699343), @(0, 0.8684069), @(0, 1.088493), @(0, 1.5286648)
)
function New-Tile([double]$s) {
    $r = $s * $Radius
    $places = @(
        { param($a, $b) [Windows.Point]::new($s - $a, $b) },
        { param($a, $b) [Windows.Point]::new($s - $b, $s - $a) },
        { param($a, $b) [Windows.Point]::new($a, $s - $b) },
        { param($a, $b) [Windows.Point]::new($b, $a) }
    )
    $geo = [Windows.Media.StreamGeometry]::new()
    $c = $geo.Open()
    $c.BeginFigure((& $places[0] ($corner[0][0] * $r) 0), $true, $true)
    foreach ($place in $places) {
        $p = foreach ($q in $corner) { & $place ($q[0] * $r) ($q[1] * $r) }
        $c.LineTo($p[0], $false, $false)
        foreach ($i in 1, 4, 7) { $c.BezierTo($p[$i], $p[$i + 1], $p[$i + 2], $false, $false) }
    }
    $c.Close()
    $geo
}

function Save-Tile([int]$size, [string]$path, [bool]$rounded) {
    # Drawn larger, then scaled down: smoother edges than one pass.
    $ss = if ($size -gt 1080) { 2 } else { 4 }
    $s = [double]($size * $ss)
    $visual = [Windows.Media.DrawingVisual]::new()
    $dc = $visual.RenderOpen()
    $tile = if ($rounded) { New-Tile $s } else { [Windows.Media.RectangleGeometry]::new([Windows.Rect]::new(0, 0, $s, $s)) }
    $dc.DrawGeometry([Windows.Media.Brushes]::Black, $null, $tile)
    $k = $s * $Mark / $bounds.Width
    $dc.PushTransform([Windows.Media.MatrixTransform]::new($k, 0, 0, $k,
        ($s - $bounds.Width * $k) / 2 - $bounds.X * $k, ($s - $bounds.Height * $k) / 2 - $bounds.Y * $k))
    $dc.DrawGeometry([Windows.Media.Brushes]::White, $null, $markGeometry)
    $dc.Pop()
    $dc.Close()
    $big = [Windows.Media.Imaging.RenderTargetBitmap]::new($s, $s, 96, 96, [Windows.Media.PixelFormats]::Pbgra32)
    $big.Render($visual)

    $small = [Windows.Media.Imaging.TransformedBitmap]::new($big, [Windows.Media.ScaleTransform]::new(1 / $ss, 1 / $ss))
    $format = if ($rounded) { [Windows.Media.PixelFormats]::Bgra32 } else { [Windows.Media.PixelFormats]::Bgr24 }
    $final = [Windows.Media.Imaging.FormatConvertedBitmap]::new($small, $format, $null, 0)
    $encoder = [Windows.Media.Imaging.PngBitmapEncoder]::new()
    $encoder.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create($final))
    $file = [IO.File]::Create([IO.Path]::GetFullPath($path))
    try { $encoder.Save($file) } finally { $file.Dispose() }
    Write-Host ("  {0} {1}x{2}" -f (Split-Path -Leaf $path), $final.PixelWidth, $final.PixelHeight)
}

Save-Tile 300 $Out $true
if ($StoreDir) {
    Save-Tile 300 (Join-Path $StoreDir 'Looker logo 300x300.png') $true
    Save-Tile 1080 (Join-Path $StoreDir 'Looker logo 1080x1080.png') $false
    Save-Tile 2160 (Join-Path $StoreDir 'Looker logo 2160x2160.png') $false
}
