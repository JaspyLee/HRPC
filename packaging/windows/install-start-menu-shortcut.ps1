param(
    [string]$ExePath = "",
    [string]$ShortcutName = "HRPC Liquid Glass",
    [string]$IconPath = "$env:APPDATA\HRPC\assets\hrpc-glass.ico"
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($ExePath)) {
    $candidate = Join-Path $PSScriptRoot "..\..\target\release\hrpc-ui-glass.exe"
    $ExePath = (Resolve-Path $candidate).Path
}
if (-not (Test-Path $ExePath)) {
    throw "hrpc-ui-glass.exe not found at: $ExePath"
}

$iconDir = Split-Path -Parent $IconPath
if (-not (Test-Path $iconDir)) {
    New-Item -ItemType Directory -Force -Path $iconDir | Out-Null
}

Add-Type -AssemblyName System.Drawing

function New-RoundedRectPath([float]$x, [float]$y, [float]$w, [float]$h, [float]$r) {
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $d = $r * 2.0
    $path.AddArc($x, $y, $d, $d, 180, 90)
    $path.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $path.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $path.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $path.CloseFigure()
    return $path
}

function Render-LiquidGlassIconPng([int]$sz) {
    $bmp = New-Object System.Drawing.Bitmap($sz, $sz, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)

    $s = [float]$sz
    $pad = $s * 0.06
    $w = $s - ($pad * 2.0)
    $rad = $w * 0.27

    # Soft drop shadow
    if ($sz -ge 24) {
        $shPath = New-RoundedRectPath $pad ($pad + $s * 0.03) $w $w $rad
        $shBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(80, 4, 8, 20))
        $g.FillPath($shBrush, $shPath)
        $shBrush.Dispose()
        $shPath.Dispose()
    }

    # Base dark-glass body
    $tilePath = New-RoundedRectPath $pad $pad $w $w $rad
    $baseBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
        ([System.Drawing.PointF]::new($pad, $pad)),
        ([System.Drawing.PointF]::new(($pad + $w), ($pad + $w))),
        [System.Drawing.Color]::FromArgb(248, 12, 20, 42),
        [System.Drawing.Color]::FromArgb(250, 22, 16, 46)
    )
    $g.FillPath($baseBrush, $tilePath)
    $baseBrush.Dispose()

    # Clipped inner refractive aurora + specular liquid sheen
    $state = $g.Save()
    $g.SetClip($tilePath)

    $glowCyan = New-Object System.Drawing.Drawing2D.PathGradientBrush((New-RoundedRectPath ($pad - $w * 0.2) ($pad - $w * 0.2) ($w * 0.95) ($w * 0.95) ($w * 0.45)))
    $glowCyan.CenterColor = [System.Drawing.Color]::FromArgb(215, 56, 189, 248)
    $glowCyan.SurroundColors = @([System.Drawing.Color]::FromArgb(0, 56, 189, 248))
    $g.FillRectangle($glowCyan, 0, 0, $sz, $sz)
    $glowCyan.Dispose()

    $glowViolet = New-Object System.Drawing.Drawing2D.PathGradientBrush((New-RoundedRectPath ($pad + $w * 0.25) ($pad + $w * 0.25) ($w * 0.95) ($w * 0.95) ($w * 0.45)))
    $glowViolet.CenterColor = [System.Drawing.Color]::FromArgb(210, 139, 92, 246)
    $glowViolet.SurroundColors = @([System.Drawing.Color]::FromArgb(0, 139, 92, 246))
    $g.FillRectangle($glowViolet, 0, 0, $sz, $sz)
    $glowViolet.Dispose()

    $glowEmerald = New-Object System.Drawing.Drawing2D.PathGradientBrush((New-RoundedRectPath ($pad + $w * 0.15) ($pad + $w * 0.45) ($w * 0.7) ($w * 0.7) ($w * 0.35)))
    $glowEmerald.CenterColor = [System.Drawing.Color]::FromArgb(115, 52, 211, 153)
    $glowEmerald.SurroundColors = @([System.Drawing.Color]::FromArgb(0, 52, 211, 153))
    $g.FillRectangle($glowEmerald, 0, 0, $sz, $sz)
    $glowEmerald.Dispose()

    # Top-left liquid glass specular highlight band
    $sheenRect = [System.Drawing.RectangleF]::new(($pad + $w * 0.04), ($pad + $w * 0.03), ($w * 0.92), ($w * 0.44))
    $sheenPath = New-RoundedRectPath $sheenRect.X $sheenRect.Y $sheenRect.Width $sheenRect.Height ($rad * 0.78)
    $sheenBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
        ([System.Drawing.PointF]::new($sheenRect.X, $sheenRect.Y)),
        ([System.Drawing.PointF]::new($sheenRect.X, $sheenRect.Bottom)),
        [System.Drawing.Color]::FromArgb(115, 255, 255, 255),
        [System.Drawing.Color]::FromArgb(0, 255, 255, 255)
    )
    $g.FillPath($sheenBrush, $sheenPath)
    $sheenBrush.Dispose()
    $sheenPath.Dispose()

    $g.Restore($state)

    # Frosted glass rim border
    $rimPenWidth = [Math]::Max(1.0, $s * 0.032)
    $rimBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
        ([System.Drawing.PointF]::new($pad, $pad)),
        ([System.Drawing.PointF]::new(($pad + $w), ($pad + $w))),
        [System.Drawing.Color]::FromArgb(210, 224, 244, 255),
        [System.Drawing.Color]::FromArgb(95, 167, 139, 250)
    )
    $rimPen = New-Object System.Drawing.Pen($rimBrush, $rimPenWidth)
    $g.DrawPath($rimPen, $tilePath)
    $rimPen.Dispose()
    $rimBrush.Dispose()
    $tilePath.Dispose()

    # Modular HRPC 'H' glyph with peer-mesh node junctions
    $barW = $w * 0.135
    $barH = $w * 0.50
    $leftX = $pad + $w * 0.275
    $rightX = $pad + $w * 0.59
    $topY = $pad + $w * 0.25
    $midY = $pad + $w * 0.445
    $midH = $w * 0.11
    $barRad = $barW * 0.42

    $hBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(248, 248, 252, 255))
    $pLeft = New-RoundedRectPath $leftX $topY $barW $barH $barRad
    $pRight = New-RoundedRectPath $rightX $topY $barW $barH $barRad
    $pMid = New-RoundedRectPath ($leftX + $barW * 0.5) $midY ($rightX - $leftX) $midH ($midH * 0.45)

    $g.FillPath($hBrush, $pLeft)
    $g.FillPath($hBrush, $pRight)
    $g.FillPath($hBrush, $pMid)
    $hBrush.Dispose()
    $pLeft.Dispose()
    $pRight.Dispose()
    $pMid.Dispose()

    # Luminous cyan/emerald mesh dots at top-right & bottom-left of H
    if ($sz -ge 24) {
        $dotR = [Math]::Max(1.6, $w * 0.045)
        $dotBrush1 = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(240, 56, 189, 248))
        $dotBrush2 = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(240, 52, 211, 153))
        $g.FillEllipse($dotBrush1, ($rightX + $barW * 0.5 - $dotR), ($topY - $dotR * 0.35), ($dotR * 2.0), ($dotR * 2.0))
        $g.FillEllipse($dotBrush2, ($leftX + $barW * 0.5 - $dotR), ($topY + $barH - $dotR * 1.65), ($dotR * 2.0), ($dotR * 2.0))
        $dotBrush1.Dispose()
        $dotBrush2.Dispose()
    }

    $g.Dispose()
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    return ,$ms.ToArray()
}

$sizes = @(16, 24, 32, 48, 64, 128, 256)
$frames = New-Object System.Collections.Generic.List[byte[]]
foreach ($sz in $sizes) {
    $frames.Add((Render-LiquidGlassIconPng $sz))
}

# Write standard multi-resolution PNG-packed .ico
$fs = [System.IO.File]::Open($IconPath, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write)
$bw = New-Object System.IO.BinaryWriter($fs)
$bw.Write([uint16]0)             # Reserved
$bw.Write([uint16]1)             # Type = Icon
$bw.Write([uint16]$sizes.Count)  # Image count

$offset = 6 + (16 * $sizes.Count)
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $sz = $sizes[$i]
    $png = $frames[$i]
    $dimByte = if ($sz -ge 256) { [byte]0 } else { [byte]$sz }
    $bw.Write($dimByte)          # Width
    $bw.Write($dimByte)          # Height
    $bw.Write([byte]0)           # ColorCount
    $bw.Write([byte]0)           # Reserved
    $bw.Write([uint16]1)         # Planes
    $bw.Write([uint16]32)        # BitCount
    $bw.Write([uint32]$png.Length)
    $bw.Write([uint32]$offset)
    $offset += $png.Length
}
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $bw.Write($frames[$i])
}
$bw.Flush()
$bw.Close()
$fs.Close()

# Create Start Menu shortcut
$startMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$lnkPath = Join-Path $startMenuDir "$ShortcutName.lnk"
$shell = New-Object -ComObject WScript.Shell
$sc = $shell.CreateShortcut($lnkPath)
$sc.TargetPath = $ExePath
$sc.WorkingDirectory = Split-Path -Parent $ExePath
$sc.IconLocation = "$IconPath,0"
$sc.Description = "HRPC — Modular Liquid Glass Control"
$sc.Save()

# Notify Explorer to refresh icon cache
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class HrpcShellNotify {
    [DllImport("shell32.dll")]
    public static extern void SHChangeNotify(int wEventId, uint uFlags, IntPtr dwItem1, IntPtr dwItem2);
}
"@
[HrpcShellNotify]::SHChangeNotify(0x08000000, 0x0000, [IntPtr]::Zero, [IntPtr]::Zero)

Write-Host "Icon generated: $IconPath ($((Get-Item $IconPath).Length) bytes, $($sizes.Count) sizes)"
Write-Host "Shortcut created: $lnkPath -> $ExePath"
