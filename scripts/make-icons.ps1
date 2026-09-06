# 生成应用图标：蓝底圆角 + 白色云朵，输出 PNG（256/128/32）与 ICO
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

$outDir = Join-Path $PSScriptRoot "..\src-tauri\icons"
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

function New-IconPng([int]$size) {
    $bmp = [System.Drawing.Bitmap]::new($size, $size)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.Clear([System.Drawing.Color]::Transparent)

    $s = $size / 256.0

    # 蓝色圆角底
    $bg = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $r = 56 * $s
    $bg.AddArc(0, 0, 2*$r, 2*$r, 180, 90)
    $bg.AddArc($size - 2*$r, 0, 2*$r, 2*$r, 270, 90)
    $bg.AddArc($size - 2*$r, $size - 2*$r, 2*$r, 2*$r, 0, 90)
    $bg.AddArc(0, $size - 2*$r, 2*$r, 2*$r, 90, 90)
    $bg.CloseFigure()
    $c1 = [System.Drawing.Color]::FromArgb(255, 47, 138, 248)
    $c2 = [System.Drawing.Color]::FromArgb(255, 22, 100, 220)
    $brush = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        [System.Drawing.Point]::new(0, 0), [System.Drawing.Point]::new(0, $size), $c1, $c2)
    $g.FillPath($brush, $bg)

    # 白色云朵：三个圆 + 底部圆角条
    $white = [System.Drawing.Brushes]::White
    $g.FillEllipse($white, (76*$s), (58*$s), (104*$s), (104*$s))
    $g.FillEllipse($white, (46*$s), (92*$s), (78*$s), (78*$s))
    $g.FillEllipse($white, (136*$s), (92*$s), (76*$s), (76*$s))
    $bar = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $br = 19 * $s
    $x0 = 56 * $s; $x1 = 200 * $s; $y0 = 118 * $s; $h = 38 * $s
    $bar.AddArc($x0, $y0, 2*$br, 2*$br, 90, 180)
    $bar.AddArc($x1 - 2*$br, $y0, 2*$br, 2*$br, 270, 90)
    $bar.AddArc($x1 - 2*$br, $y0 + $h - 2*$br, 2*$br, 2*$br, 0, 90)
    $bar.AddArc($x0, $y0 + $h - 2*$br, 2*$br, 2*$br, 180, 90)
    $bar.CloseFigure()
    $g.FillPath($white, $bar)

    $ms = [System.IO.MemoryStream]::new()
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $brush.Dispose(); $bg.Dispose(); $bar.Dispose(); $bmp.Dispose()
    return ,$ms.ToArray()
}

$png256 = New-IconPng 256
$png128 = New-IconPng 128
$png32  = New-IconPng 32

[System.IO.File]::WriteAllBytes((Join-Path $outDir "icon.png"), $png256)
[System.IO.File]::WriteAllBytes((Join-Path $outDir "128x128.png"), $png128)
[System.IO.File]::WriteAllBytes((Join-Path $outDir "32x32.png"), $png32)

# ICO 容器：单条目 PNG（Vista+ 标准）
function Write-Ico([byte[]]$png, [string]$path) {
    $ms = [System.IO.MemoryStream]::new()
    $w = [System.IO.BinaryWriter]::new($ms)
    $w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]1)
    $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]$png.Length); $w.Write([uint32]22)
    $w.Write($png)
    $w.Flush()
    [System.IO.File]::WriteAllBytes($path, $ms.ToArray())
    $w.Dispose(); $ms.Dispose()
}

Write-Ico $png256 (Join-Path $outDir "icon.ico")
Get-ChildItem $outDir | ForEach-Object { "{0}  {1} B" -f $_.Name, $_.Length }
