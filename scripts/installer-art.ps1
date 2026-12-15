# Renders the NSIS installer's bitmaps from the brand assets.
#
#   pwsh scripts/installer-art.ps1 [-Scale 1]
#
# Writes src-tauri/windows/installer-sidebar.bmp (164x314, the welcome and
# finish pages) and src-tauri/windows/installer-header.bmp (150x57, every
# other page), both 24-bit: NSIS's Modern UI only loads plain BMPs. The output
# is committed; run this again only when brand/ or the palette changes.
#
# The palette is the default "HuginnDB" theme's (src/lib/themes.ts): the dark
# background behind the sticker-style mark and the brand blue for the halftone
# lattice the app draws behind its own surfaces (src/index.css).
param([double]$Scale = 1)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'src-tauri/windows'

$navy = [System.Drawing.ColorTranslator]::FromHtml('#020617')
$brand = [System.Drawing.ColorTranslator]::FromHtml('#2563eb')

function New-Canvas([int]$w, [int]$h) {
    $bmp = New-Object System.Drawing.Bitmap ([int]($w * $Scale)), ([int]($h * $Scale)), ([System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
    $g.ScaleTransform($Scale, $Scale)
    return @($bmp, $g)
}

# Draws $img fitted inside the box (x, y, w, h), centred, aspect kept.
function Add-Fitted($g, $img, [double]$x, [double]$y, [double]$w, [double]$h) {
    $k = [Math]::Min($w / $img.Width, $h / $img.Height)
    $dw = $img.Width * $k; $dh = $img.Height * $k
    $g.DrawImage($img, [single]($x + ($w - $dw) / 2), [single]($y + ($h - $dh) / 2), [single]$dw, [single]$dh)
}

# --- Sidebar: navy, a halftone lattice that fades upward, the mark on top. ---
$canvas = New-Canvas 164 314
$bmp = $canvas[0]; $g = $canvas[1]
$g.Clear($navy)

$step = 9.0
for ($row = 0; $row * $step -lt 314 + $step; $row++) {
    $y = $row * $step
    $offset = if ($row % 2) { $step / 2 } else { 0 }
    # Dots grow toward the bottom edge, like the app's comic lattice.
    $t = [Math]::Max(0, ($y - 200) / 114)
    if ($t -le 0) { continue }
    $r = 0.5 + 2.0 * $t
    $alpha = [int](30 + 90 * $t)
    $brush = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb($alpha, $brand))
    for ($x = $offset; $x -lt 164 + $step; $x += $step) {
        $g.FillEllipse($brush, [single]($x - $r), [single]($y - $r), [single](2 * $r), [single](2 * $r))
    }
    $brush.Dispose()
}

$mark = [System.Drawing.Image]::FromFile((Join-Path $root 'brand/huginn-mark.png'))
Add-Fitted $g $mark 27 36 110 110
$mark.Dispose()

$lockup = [System.Drawing.Image]::FromFile((Join-Path $root 'brand/huginn-lockup.png'))
# The lockup's canvas has wide transparent margins; crop to the wordmark.
# (Its opaque bounds, measured once: 12,136 to 1656,742.)
$crop = New-Object System.Drawing.RectangleF 8, 132, 1652, 614
$ratio = $crop.Height / $crop.Width
$dest = New-Object System.Drawing.RectangleF 14, 166, 136, ([single](136 * $ratio))
$g.DrawImage($lockup, $dest, $crop, [System.Drawing.GraphicsUnit]::Pixel)

$g.Dispose()
$bmp.Save((Join-Path $out 'installer-sidebar.bmp'), [System.Drawing.Imaging.ImageFormat]::Bmp)
$bmp.Dispose()

# --- Header: the page's own white, the wordmark on the right. ---
$canvas = New-Canvas 150 57
$bmp = $canvas[0]; $g = $canvas[1]
$g.Clear([System.Drawing.Color]::White)
$w = 138; $h = $w * $ratio
$dest = New-Object System.Drawing.RectangleF 6, ([single]((57 - $h) / 2)), $w, ([single]$h)
$g.DrawImage($lockup, $dest, $crop, [System.Drawing.GraphicsUnit]::Pixel)
$lockup.Dispose()

$g.Dispose()
$bmp.Save((Join-Path $out 'installer-header.bmp'), [System.Drawing.Imaging.ImageFormat]::Bmp)
$bmp.Dispose()

Write-Host "Wrote installer-sidebar.bmp and installer-header.bmp to $out"
