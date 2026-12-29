# Opens the built program on sample files and takes its picture, light and dark.
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type @'
using System; using System.Drawing; using System.Runtime.InteropServices;
public static class W {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out R r, int n);
  public struct R { public int L, T, Rt, B; }
}
// Pictures of a part of the screen, as fast as they come.
public class Film {
  public System.Collections.Generic.List<Bitmap> F = new System.Collections.Generic.List<Bitmap>();
  public System.Collections.Generic.List<long> At = new System.Collections.Generic.List<long>();
  Rectangle a; volatile bool stop; System.Threading.Thread th;
  public Film(int x, int y, int w, int h) {
    a = new Rectangle(x, y, w, h);
    th = new System.Threading.Thread(() => {
      var c = System.Diagnostics.Stopwatch.StartNew();
      while (!stop && F.Count < 220) {
        var b = new Bitmap(a.Width, a.Height);
        using (var g = Graphics.FromImage(b)) g.CopyFromScreen(a.Location, Point.Empty, a.Size);
        F.Add(b); At.Add(c.ElapsedMilliseconds); System.Threading.Thread.Sleep(8);
      }
    });
    th.Start();
  }
  public void Stop() { stop = true; th.Join(); }
  // How much of picture i is the same as picture k, in percent.
  public int Same(int i, int k) {
    int n = 0, s = 0;
    for (int y = 3; y < a.Height; y += 7) for (int x = 3; x < a.Width; x += 7) {
      Color p = F[i].GetPixel(x, y), q = F[k].GetPixel(x, y); n++;
      if (Math.Abs(p.R - q.R) + Math.Abs(p.G - q.G) + Math.Abs(p.B - q.B) < 24) s++;
    }
    return 100 * s / n;
  }
}
'@ -ReferencedAssemblies System.Drawing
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
  "[Creel]`r`ntheme=$($m[0])`r`nx=8`r`ny=8`r`nw=1000`r`nh=690" | Set-Content C:\Creel\Creel.ini
  [void][W]::SetCursorPos(2, 740)
  $film = New-Object Film 40, 14, 900, 660
  Start-Sleep -Milliseconds 300
  $p = Start-Process C:\Creel\Creel.exe C:\Holiday.7z -PassThru
  Start-Sleep -Milliseconds 3200
  $film.Stop()
  $end = $film.F.Count - 1; $was = -1; $new = @()
  for ($n = 1; $n -le $end; $n++) {
    $like = $film.Same($n, $end); $old = $film.Same($n, 0)
    if ($like -ne $was) { "$($m[1]) opening, $($film.At[$n]) ms: $like% finished, $old% desktop" }
    if ($like -lt 97 -and $old -lt 97) { $new += $n }
    $was = $like
  }
  if ($new.Count) { $film.F[$new[0]].Save("$PWD\window-$($m[1])-half-open.png"); "$($m[1]): $($new.Count) of $end pictures show it half open" }
  Start-Sleep 2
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
  $seen = @{}
  foreach ($x in 20..560) { $c = $s.GetPixel($x, 480); $seen["$c"] = 1 }
  $lines = $seen.Count -gt 1
  [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(5000)) { throw "The window did not close" }
  if ($lines) { throw "There are lines in the empty part of the list" }
}
