Add-Type -AssemblyName System.Drawing, System.Windows.Forms
$src = Get-Content tools\window.ps1 -Raw
# Helpers of the window test, up to where it opens the program.
Invoke-Expression ($src.Substring(0, $src.IndexOf('foreach ($m in @(@(1,')))
$at = $src.IndexOf('function Shoot('); Invoke-Expression $src.Substring($at, $src.IndexOf('"[Creel]', $at) - $at)
function Send($name) {
  $b = [Convert]::ToBase64String([IO.File]::ReadAllBytes("$PWD\window-$name.png"))
  for ($i = 0; $i -lt $b.Length; $i += 8000) { "PART $name " + $b.Substring($i, [Math]::Min(8000, $b.Length - $i)) }
}
function Keys($k) { [Windows.Forms.SendKeys]::SendWait($k); Start-Sleep -Milliseconds 900 }
function Shut($p) { [void]$p.CloseMainWindow(); [void]$p.WaitForExit(5000) }
Copy-Item target\release\creelc.exe C:\Creel
function Ini($t, $more) { "[Creel]`r`ntheme=$t`r`nx=8`r`ny=8`r`nw=1000`r`nh=690`r`nupdate.auto=0`r`nfavorites=C:\Holiday|C:\Holiday\Photos`r`n$more" | Set-Content C:\Creel\Creel.ini }
$x = New-Object Random 5
New-Item -ItemType Directory -Force C:\Work\Footage | Out-Null
foreach ($i in 1..20) {
  $f = [IO.File]::Create(("C:\Work\Footage\Clip {0:000}.mov" -f $i))
  foreach ($j in 1..$x.Next(4, 12)) {
    $b = New-Object byte[] 700000
    if ($x.Next(100) -lt 35) { $b = [Text.Encoding]::ASCII.GetBytes([Convert]::ToBase64String($b[0..99999]) + (-join (1..20000 | % { [char]$x.Next(97, 123) }))) } else { $x.NextBytes($b) }
    $f.Write($b, 0, $b.Length)
  }
  $f.Close()
}

1..3 | % { $k = $_; 1..20 | % { Copy-Item ('C:\Work\Footage\Clip {0:000}.mov' -f $_) ('C:\Work\Footage\Clip {0:000}.mov' -f ($_ + 20 * $k)) } }

foreach ($t in 3..6) {
  Ini $t ''
  $p = Start-Process C:\Creel\Creel.exe C:\Holiday.7z -PassThru; Start-Sleep 4; $p.Refresh(); $h = $p.MainWindowHandle
  [void][W]::SetForegroundWindow($h); [void][W]::SetCursorPos(2, 740)
  foreach ($k in '{DOWN}', '{ENTER}', '{DOWN}', '{DOWN}') { Keys $k }
  Start-Sleep 1; Shoot $h "gray$t"; Send "gray$t"; Shut $p
  Remove-Item C:\Work\Film.7z* -ErrorAction SilentlyContinue
  $p = Start-Process C:\Creel\Creel.exe 'a --window -mx=9 C:\Work\Film.7z C:\Work\Footage' -PassThru
  Start-Sleep 8; $p.Refresh(); if (!$p.HasExited) { Shoot $p.MainWindowHandle "job$t"; Send "job$t"; Stop-Process -Id $p.Id }; Start-Sleep 1
  Ini $t "split=1`r`nthumbs=1`r`nfolder=C:\Holiday\Photos`r`nfolder2=C:\Holiday"
  $p = Start-Process C:\Creel\Creel.exe -PassThru; Start-Sleep 5; $p.Refresh(); [void][W]::SetCursorPos(2, 740); Shoot $p.MainWindowHandle "two$t"; Send "two$t"; Shut $p
}
