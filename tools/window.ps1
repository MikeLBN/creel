# Opens the built program on sample files and takes its picture, light and dark.
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type @'
using System; using System.Drawing; using System.Runtime.InteropServices;
public static class W {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out R r, int n);
  public struct R { public int L, T, Rt, B; }
  [DllImport("user32.dll")] static extern void mouse_event(int f, int x, int y, int d, IntPtr e);
  [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr h, ref Point p);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] static extern IntPtr GetDlgItem(IntPtr h, int id);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindowEx(IntPtr h, IntPtr after, string c, string t);
  public static Point At(IntPtr h, int x, int y) { var p = new Point(x, y); ClientToScreen(h, ref p); return p; }
  // The middle of a row in the left (0) or right (1) list.
  public static Point Row(IntPtr h, int half, int row) {
    IntPtr l = GetDlgItem(h, half == 0 ? 1000 : 1003); R a, b;
    GetWindowRect(l, out a); GetWindowRect(FindWindowEx(l, IntPtr.Zero, "SysHeader32", null), out b);
    return new Point(a.L + 90, b.B + 28 * row + 14);
  }
  static void Go(Point a, Point b) {
    for (int i = 1; i <= 15; i++) { SetCursorPos(a.X + (b.X - a.X) * i / 15, a.Y + (b.Y - a.Y) * i / 15); mouse_event(1, 0, 0, 0, IntPtr.Zero); System.Threading.Thread.Sleep(25); }
  }
  public static void Click(Point p, int times) {
    SetCursorPos(p.X, p.Y); System.Threading.Thread.Sleep(300);
    for (int i = 0; i < times; i++) { mouse_event(2, 0, 0, 0, IntPtr.Zero); mouse_event(4, 0, 0, 0, IntPtr.Zero); System.Threading.Thread.Sleep(60); }
    System.Threading.Thread.Sleep(1200);
  }
  // Drags with the real mouse, resting a second at each stop.
  public static void Drag(params Point[] p) {
    SetCursorPos(p[0].X, p[0].Y); System.Threading.Thread.Sleep(300);
    mouse_event(2, 0, 0, 0, IntPtr.Zero); System.Threading.Thread.Sleep(200);
    for (int i = 1; i < p.Length; i++) { Go(p[i - 1], p[i]); System.Threading.Thread.Sleep(1100); }
    mouse_event(4, 0, 0, 0, IntPtr.Zero);
  }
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
  foreach ($x in 200..560) { $c = $s.GetPixel($x, 480); $seen["$c"] = 1 }
  $lines = $seen.Count -gt 1
  [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(5000)) { throw "The window did not close" }
  if ($lines) { throw "There are lines in the empty part of the list" }
}

# Drags files with the mouse to a folder shared by this PC, in a split window
# and from tab to tab.
New-Item -ItemType Directory -Force C:\From, C:\To | Out-Null
"Dear reader" | Set-Content C:\From\Letter.txt
net share CreelTo=C:\To /GRANT:Everyone,FULL
function Arrived($f) {
  for ($n = 0; $n -lt 40 -and -not (Test-Path $f); $n++) { Start-Sleep -Milliseconds 250 }
  if (-not (Test-Path $f)) { $p.Refresh(); throw "$f didn't arrive; there: $(Get-ChildItem C:\To -Recurse), title: $($p.MainWindowTitle)" }
  "Dragged to $f"; Start-Sleep 1
}
function Shoot($h, $name) {
  $r = New-Object W+R
  [void][W]::DwmGetWindowAttribute($h, 9, [ref]$r, 16)
  $s = New-Object Drawing.Bitmap ($r.Rt - $r.L), ($r.B - $r.T)
  [Drawing.Graphics]::FromImage($s).CopyFromScreen($r.L, $r.T, 0, 0, $s.Size)
  $s.Save("$PWD\window-$name.png")
}
# The same picture as text, to be seen in the log.
function Tell($name) {
  $m = New-Object IO.MemoryStream
  [Drawing.Image]::FromFile("$PWD\window-$name.png").Save($m, [Drawing.Imaging.ImageFormat]::Jpeg)
  "PICTURE $name " + [Convert]::ToBase64String($m.ToArray())
}
function Open($what) {
  [void][W]::SetCursorPos(2, 740)
  $p = if ($what) { Start-Process C:\Creel\Creel.exe $what -PassThru } else { Start-Process C:\Creel\Creel.exe -PassThru }
  Start-Sleep 4; $p.Refresh(); [void][W]::SetForegroundWindow($p.MainWindowHandle); $p
}
"[Creel]`r`ntheme=1`r`nx=8`r`ny=8`r`nw=1000`r`nh=690`r`npreview=0`r`nsplit=1`r`nfolder=C:\From`r`nfolder2=\\localhost\CreelTo`r`nfavorites=C:\Holiday|\\localhost\CreelTo" | Set-Content C:\Creel\Creel.ini
$p = Open
[W]::Drag([W]::Row($p.MainWindowHandle, 0, 0), [W]::Row($p.MainWindowHandle, 1, 8))
Arrived C:\To\Letter.txt
[void]$p.CloseMainWindow(); if (-not $p.WaitForExit(5000)) { throw "The window did not close" }
$p = Open C:\Holiday.7z
$h = $p.MainWindowHandle
[W]::Drag([W]::Row($h, 0, 2), [W]::Row($h, 1, 8))
Arrived "C:\To\Packing list.txt"
Shoot $h split
[Windows.Forms.SendKeys]::SendWait('{F9}'); Start-Sleep 2
[W]::Drag([W]::Row($h, 0, 0), [W]::At($h, 338, 22), [W]::Row($h, 0, 8))
Arrived C:\To\Maps\route.csv
[void]$p.CloseMainWindow(); if (-not $p.WaitForExit(5000)) { throw "The window did not close" }
net share CreelTo /delete /y

# Thumbnails on disk and in an archive, and the buttons in the status bar.
"[Creel]`r`ntheme=1`r`nx=8`r`ny=8`r`nw=1000`r`nh=690`r`nthumbs=1`r`nfolder=C:\Holiday\Photos" | Set-Content C:\Creel\Creel.ini
$p = Open
$h = $p.MainWindowHandle
$a = [W]::At($h, 0, 0)
function Spot($x, $y) { New-Object Drawing.Point ($a.X + $x), ($a.Y + $y) }
[W]::Click((Spot 380 200), 1)
Start-Sleep 2; Shoot $h thumbs; Tell thumbs
[Windows.Forms.SendKeys]::SendWait('{F2}'); Start-Sleep 1; Shoot $h rename; Tell rename
[Windows.Forms.SendKeys]::SendWait('Pond{ENTER}'); Start-Sleep 3
if (-not (Test-Path C:\Holiday\Photos\Pond.jpg) -or (Test-Path C:\Holiday\Photos\Lake.jpg)) { throw "Not renamed: $(Get-ChildItem C:\Holiday\Photos)" }
"Renamed a thumbnail"
[void]$p.CloseMainWindow(); if (-not $p.WaitForExit(5000)) { throw "The window did not close" }
"[Creel]`r`ntheme=2`r`nx=8`r`ny=8`r`nw=1000`r`nh=690`r`nthumbs=1" | Set-Content C:\Creel\Creel.ini
$p = Open C:\Holiday.7z
$h = $p.MainWindowHandle
[W]::Click((Spot 380 200), 2)
Start-Sleep 2; Shoot $h thumbs-archive; Tell thumbs-archive
$c = New-Object W+R; [void][W]::GetClientRect($h, [ref]$c)
[W]::Click((Spot 21 ($c.B - 14)), 1)
[W]::Click((Spot ($c.Rt - 53) ($c.B - 14)), 1)
Start-Sleep 1; Shoot $h buttons; Tell buttons
[void]$p.CloseMainWindow(); if (-not $p.WaitForExit(5000)) { throw "The window did not close" }
$ini = Get-Content C:\Creel\Creel.ini
if ($ini -notcontains 'sidebar=0' -or $ini -contains 'thumbs=1') { throw "The buttons did nothing: $ini" }
"The buttons in the status bar work"

# The progress window while packing and unpacking.
New-Item -ItemType Directory -Force C:\Big\Footage | Out-Null
$x = New-Object Random 3
foreach ($i in 1..60) {
  $f = [IO.File]::Create(("C:\Big\Footage\Clip {0:000}.mov" -f $i))
  foreach ($j in 1..$x.Next(4, 14)) {
    $b = New-Object byte[] 700000
    if ($x.Next(100) -lt 45) { $b = [Text.Encoding]::ASCII.GetBytes([Convert]::ToBase64String($b[0..99999]) + (-join (1..60000 | % { [char]$x.Next(97, 123) }))) } else { $x.NextBytes($b) }
    $f.Write($b, 0, $b.Length)
  }
  $f.Close()
}
foreach ($t in @(@(1, 'packing', @('--add-7z', 'C:\Big\Footage'), 7), @(2, 'unpacking', @('--extract-folder', 'C:\Big\Footage.7z', 'C:\Big\More.7z', 'C:\Big\Last.7z'), 2))) {
  "[Creel]`r`ntheme=$($t[0])" | Set-Content C:\Creel\Creel.ini
  $p = Start-Process C:\Creel\Creel.exe $t[2] -PassThru
  Start-Sleep $t[3]; $p.Refresh()
  "$($t[1]): $($p.MainWindowTitle)"
  if ($p.MainWindowTitle -notmatch '^\d+% ') { throw "No progress in the title: $($p.MainWindowTitle)" }
  Shoot $p.MainWindowHandle $t[1]; Tell $t[1]
  if (-not $p.WaitForExit(120000)) { throw "$($t[1]) didn't end" }
  if ($t[1] -eq 'packing') { Copy-Item C:\Big\Footage.7z C:\Big\More.7z; Copy-Item C:\Big\Footage.7z C:\Big\Last.7z }
}
if ((Get-ChildItem C:\Big -Recurse -Filter *.mov).Count -ne 240) { throw "Not all files came out" }
