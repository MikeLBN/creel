# Runs the command line: from a terminal, from a batch file, and with no
# console at all, where none may show up.
$ErrorActionPreference = 'Stop'
$c = "$PWD\target\release\creelc.exe"; $g = "$PWD\target\release\Creel.exe"
$d = 'C:\Switches'; New-Item -ItemType Directory -Force $d\In | Out-Null; Set-Location $d
$name = "Za$([char]0x17C)$([char]0xF3)$([char]0x142)$([char]0x107).txt"
'Polish' | Set-Content "In\$name"; 1..40000 | Set-Content In\Numbers.txt
function Is($what, $a, $b) { if ("$a" -ne "$b") { throw "${what}: $a instead of $b" }; "${what}: $a" }

& $c a -mx=1 All.7z In; Is 'creelc a' $LASTEXITCODE 0
& $c t All.7z; Is 'creelc t' $LASTEXITCODE 0
& $c x -oOut All.7z; Is 'creelc x' $LASTEXITCODE 0
Is 'Unpacked' (Get-FileHash Out\In\Numbers.txt).Hash (Get-FileHash In\Numbers.txt).Hash
[Console]::OutputEncoding = [Text.Encoding]::GetEncoding(852)
Is 'Polish letters through a pipe' ((& $c l -ba All.7z) -join '|').Contains("In\$name") $true
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Is 'The same as UTF-8' ((& $c l -ba -sccUTF-8 All.7z) -join '|').Contains("In\$name") $true
'mine' | Set-Content Out\In\Numbers.txt
'' | & $c x -oOut All.7z; Is 'creelc x over files' $LASTEXITCODE 1
Is 'Kept' (Get-Content Out\In\Numbers.txt) 'mine'
Is 'Quiet' "$(& $c x --quiet -y -oOut All.7z)" ''
$ErrorActionPreference = 'Continue'
& $c x None.7z 2>$null; Is 'creelc with a wrong name' $LASTEXITCODE 7
$ErrorActionPreference = 'Stop'

# A batch file waits for Creel.exe itself.
"@`"$g`" l All.7z > List.txt`r`n@echo %errorlevel%`r`n@`"$g`" x Damaged.7z -oBad > nul`r`n@echo %errorlevel%" | Set-Content Do.cmd
$b = [IO.File]::ReadAllBytes("$d\All.7z"); $b[60] = $b[60] -bxor 255; [IO.File]::WriteAllBytes("$d\Damaged.7z", $b)
$ErrorActionPreference = 'Continue'
Is 'Exit codes in a batch file' ((cmd /c Do.cmd 2>$null) -join ' ') '0 2'
$ErrorActionPreference = 'Stop'
Is 'List in a file' ([bool](Select-String -Quiet 'Numbers.txt' List.txt)) $true

# Started by Windows, without a console.
$x = New-Object Random 5; $n = New-Object byte[] 60000000; $x.NextBytes($n); [IO.File]::WriteAllBytes("$d\In\Noise.bin", $n)
$w = ([wmiclass]'Win32_Process').Create("`"$g`" a -mx=9 Silent.7z In", $d)
$seen = 0
while (Get-Process -Id $w.ProcessId -ErrorAction SilentlyContinue) { $seen++; if (Get-CimInstance Win32_Process -Filter "ParentProcessId=$($w.ProcessId)") { throw 'It started something' }; Start-Sleep -Milliseconds 100 }
Is 'No console, watched it work' ($seen -gt 3) $true
& $c t Silent.7z; Is 'And its archive is fine' $LASTEXITCODE 0
