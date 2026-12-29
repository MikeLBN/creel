# Opens the built program on sample files and takes its picture, light and dark.
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class W {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out R r, int n);
  public struct R { public int L, T, Rt, B; }
}
'@
[void][W]::SetProcessDPIAware()
$ErrorActionPreference = 'Stop'
$root = "C:\Holiday"
New-Item -ItemType Directory -Force "$root\Photos", "$root\Maps" | Out-Null
$i = 0
foreach ($n in 'Lake', 'Meadow', 'Sunset', 'Harbor') {
  $b = New-Object Drawing.Bitmap 1200, 800
  $g = [Drawing.Graphics]::FromImage($b); $g.SmoothingMode = 'AntiAlias'
  $a = New-Object Drawing.Rectangle 0, 0, 1200, 800
  $sky = @('#8EC5FC', '#A1D8FF', '#FF9A5A', '#6A85B6')[$i]; $low = @('#E0F0FF', '#F4FBFF', '#FFD9A0', '#BAC8E0')[$i]
  $g.FillRectangle((New-Object Drawing.Drawing2D.LinearGradientBrush $a, ([Drawing.ColorTranslator]::FromHtml($sky)), ([Drawing.ColorTranslator]::FromHtml($low)), 90), $a)
  $g.FillEllipse([Drawing.Brushes]::LightYellow, 860, 110, 120, 120)
  $far = New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(255, 88, 120, 130)); $near = New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(255, 48, 84, 84))
  $g.FillPolygon($far, [Drawing.Point[]]@('0,520', '220,300', '420,470', '640,260', '900,500', '1200,340', '1200,800', '0,800' | % { $x, $y = $_ -split ','; New-Object Drawing.Point $x, $y }))
  $g.FillPolygon($near, [Drawing.Point[]]@('0,620', '300,520', '620,610', '900,540', '1200,600', '1200,800', '0,800' | % { $x, $y = $_ -split ','; New-Object Drawing.Point $x, $y }))
  $b.Save("$root\Photos\$n.jpg", [Drawing.Imaging.ImageFormat]::Jpeg); $i++
}
"Packing list`r`n`r`n- tent`r`n- lamp`r`n- rain jacket" | Set-Content "$root\Packing list.txt"
1..3000 | % { "$_,$($_ * 3)" } | Set-Content "$root\Maps\route.csv"
Push-Location $root; 7z a -bso0 C:\Holiday.7z *; Pop-Location
New-Item -ItemType Directory -Force C:\Creel | Out-Null
Copy-Item target\release\Creel.exe C:\Creel
foreach ($m in @(@(1, 'light'), @(2, 'dark'))) {
  "[Creel]`r`ntheme=$($m[0])" | Set-Content C:\Creel\Creel.ini
  $p = Start-Process C:\Creel\Creel.exe C:\Holiday.7z -PassThru
  Start-Sleep 6
  $p.Refresh()
  if ($p.HasExited -or $p.MainWindowHandle -eq 0) { throw "The window did not open" }
  [void][W]::SetForegroundWindow($p.MainWindowHandle); [void][W]::SetCursorPos(2, 2); Start-Sleep 1
  foreach ($k in '{DOWN}', '{ENTER}', '{DOWN}', '{DOWN}') { [Windows.Forms.SendKeys]::SendWait($k); Start-Sleep 1 }
  Start-Sleep 1
  $r = New-Object W+R
  [void][W]::DwmGetWindowAttribute($p.MainWindowHandle, 9, [ref]$r, 16)
  $s = New-Object Drawing.Bitmap ($r.Rt - $r.L), ($r.B - $r.T)
  [Drawing.Graphics]::FromImage($s).CopyFromScreen($r.L, $r.T, 0, 0, $s.Size)
  $s.Save("$PWD\window-$($m[1]).png")
  "$($m[1]): $($s.Width) x $($s.Height), title: $($p.MainWindowTitle)"
  [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(5000)) { throw "The window did not close" }
}
