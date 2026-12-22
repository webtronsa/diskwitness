# Registry hives and a shortcut saved by the Windows this runs on, compared
# with what Windows itself reports. Needs administrator rights (reg save).
$ErrorActionPreference = 'Stop'
$bin = Resolve-Path target/debug/diskwitness.exe
$w = Join-Path $env:RUNNER_TEMP 'activity'; $me = "$w/Users/Tester"
New-Item -ItemType Directory -Force "$w/Windows/System32/config", "$me/Recent" | Out-Null
$cv = 'HKCU:\Software\Microsoft\Windows\CurrentVersion'
New-Item -Force "$cv\Explorer\TypedPaths" | Out-Null
Set-ItemProperty "$cv\Explorer\TypedPaths" url1 'E:\Secret plans'
New-Item -Force "$cv\Run" | Out-Null
Set-ItemProperty "$cv\Run" WitnessTest 'C:\Tools\witness.exe'
# UserAssist: ROT13 name, 72 bytes, run count at 4, FILETIME at 60.
$ua = "$cv\Explorer\UserAssist\{CEBFF5CD-ACE2-4F4F-9178-9926F41749EA}\Count"
New-Item -Force $ua | Out-Null
$d = New-Object byte[] 72; $d[4] = 3
[BitConverter]::GetBytes([DateTimeOffset]::FromUnixTimeSeconds(1720000000).ToFileTime()).CopyTo($d, 60)
Set-ItemProperty $ua 'P:\Gbbyf\jvgarff.rkr' ([byte[]]$d)
reg save HKCU "$me/NTUSER.DAT" /y | Out-Null
reg save HKLM\SYSTEM "$w/Windows/System32/config/SYSTEM" /y | Out-Null
reg save HKLM\SOFTWARE "$w/Windows/System32/config/SOFTWARE" /y | Out-Null
Set-Content "$w/target file.txt" hello
$l = (New-Object -ComObject WScript.Shell).CreateShortcut("$me\Recent\x.lnk".Replace('/', '\')); $l.TargetPath = "$w\target file.txt".Replace('/', '\'); $l.Save()
& $bin activity $w --csv "$w.csv" | Out-Null
if ($LASTEXITCODE) { throw 'activity failed' }
$rows = Import-Csv "$w.csv"
$rows | Where-Object kind -in system, usb | Format-Table time, kind, item, detail -AutoSize
$build = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion').CurrentBuild
$fail = 0
function Check($name, $ok) { if ($ok) { "PASS $name" } else { "FAIL $name"; $script:fail = 1 } }
Check 'computer name' ($rows | Where-Object { $_.item -eq $env:COMPUTERNAME -and $_.detail -eq 'computer name' })
Check 'Windows version' ($rows | Where-Object { $_.kind -eq 'system' -and $_.item -like "*build $build" })
Check 'typed path, with its user' ($rows | Where-Object { $_.item -eq 'E:\Secret plans' -and $_.user -eq 'Tester' -and $_.time })
Check 'autostart program' ($rows | Where-Object { $_.item -eq 'C:\Tools\witness.exe' })
Check 'program run count and time' ($rows | Where-Object { $_.item -eq 'C:\Tools\witness.exe' -and $_.time -eq '2024-07-03T09:46:40Z' -and $_.detail -like '*3 time*' })
Check 'shortcut target' ($rows | Where-Object { $_.kind -eq 'file' -and $_.item -like '*target file.txt' })
exit $fail
