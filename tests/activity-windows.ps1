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
# The test computer has had no USB drives, so a second SYSTEM hive, written by
# Windows but with made-up contents in the layout Windows uses, stands in.
$u = 'HKCU:\Software\WitnessHive'
New-Item -Force "$u\Select" | Out-Null
Set-ItemProperty "$u\Select" Current 1 -Type DWord
$dev = "$u\ControlSet001\Enum\USBSTOR\Disk&Ven_SanDisk&Prod_Ultra&Rev_1.00\4C530001&0"
foreach ($p in @(@('0064', 1700000000), @('0066', 1720000000), @('0067', 1720003600))) {
    $k = "$dev\Properties\{83da6326-97a6-4088-9453-a1923f573b29}\$($p[0])"
    New-Item -Force $k | Out-Null
    Set-ItemProperty $k '(default)' ([byte[]][BitConverter]::GetBytes([DateTimeOffset]::FromUnixTimeSeconds($p[1]).ToFileTime()))
}
Set-ItemProperty $dev FriendlyName 'SanDisk Ultra USB Device'
New-Item -Force "$u\ControlSet001\Enum\USBSTOR\Disk&Ven_NoName&Prod_Stick&Rev_1\7&1a2b3c&0" | Out-Null
New-Item -ItemType Directory -Force "$w/usb/config" | Out-Null
reg save HKCU\Software\WitnessHive "$w/usb/config/SYSTEM" /y
if ($LASTEXITCODE) { throw "saving the USB test hive failed" }
"USB test hive: $((Get-Item "$w/usb/config/SYSTEM").Length) bytes"
& $bin activity $w --csv "$w.csv" | Select-String "^not read|^usb:"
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
function Usb($time, $detail) { $rows | Where-Object { $_.kind -eq 'usb' -and $_.item -eq 'SanDisk Ultra USB Device' -and $_.time -eq $time -and $_.detail -eq "$detail, serial 4C530001" } }
Check 'USB drive first connected' (Usb '2023-11-14T22:13:20Z' 'first connected')
Check 'USB drive last connected' (Usb '2024-07-03T09:46:40Z' 'last connected')
Check 'USB drive last removed' (Usb '2024-07-03T10:46:40Z' 'last removed')
Check 'USB drive without a serial number' ($rows | Where-Object { $_.item -like '*NoName*' -and $_.detail -like '*no serial number of its own' })
exit $fail
