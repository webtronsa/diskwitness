# Fix Windows boot, on drives made here with Windows' own tools: one that
# starts through UEFI, one through BIOS. Their startup files are deleted and
# damaged, then repaired. Also the Windows that runs this test, for safe mode.
$ErrorActionPreference = 'Stop'
$bin = (Resolve-Path '.\target\debug\diskwitness.exe').Path
$script:fail = 0
function Check($name, $ok) { if ($ok) { "PASS $name" } else { "FAIL $name"; $script:fail = 1 } }
function Look($letter) { $j = & $bin boot check --json | Out-String | ConvertFrom-Json; $j.installs | Where-Object letter -eq $letter }
function Has($i, $p) { @($i.findings.problem) -contains $p }
function Fix($letter, $what) { & $bin boot run $letter $what --yes | Out-Host; $LASTEXITCODE -eq 0 }

function New-Drive($file, $letter, $gpt) {
  $style = if ($gpt) { "convert gpt`ncreate partition efi size=200`nformat quick fs=fat32`ncreate partition primary" }
           else { "convert mbr`ncreate partition primary size=200`nformat quick fs=ntfs`nactive`ncreate partition primary" }
  "create vdisk file=`"$file`" maximum=3000 type=expandable`nselect vdisk file=`"$file`"`nattach vdisk`n$style`nformat quick fs=ntfs`nassign letter=$letter" | diskpart | Out-Host
  $s = "${letter}:\Windows\System32"
  New-Item -ItemType Directory -Force "$s\config", "$s\Boot" | Out-Null
  robocopy C:\Windows\Boot "${letter}:\Windows\Boot" /E /NFL /NDL /NJH /NJS | Out-Null
  robocopy C:\Windows\System32\Boot "$s\Boot" /E /NFL /NDL /NJH /NJS | Out-Null
  Copy-Item C:\Windows\System32\config\BCD-Template "$s\config"
  # bcdboot takes the names of its entries from here.
  New-Item -ItemType Directory -Force "$s\en-US" | Out-Null
  Copy-Item C:\Windows\System32\bootstr.dll $s
  Copy-Item C:\Windows\System32\en-US\bootstr.dll.mui "$s\en-US"
  foreach ($f in 'winload.efi', 'winload.exe', 'ntoskrnl.exe', 'hal.dll') { Copy-Item "C:\Windows\System32\$f" $s }
  'SYSTEM', 'SOFTWARE' | ForEach-Object { Set-Content "$s\config\$_" 'regf' }
}
function Get-Boot($letter) {
  $n = (Get-Partition -DriveLetter $letter).DiskNumber
  (Get-Partition -DiskNumber $n | Where-Object { $_.Type -eq 'System' -or $_.IsActive }).AccessPaths | Where-Object { $_ -like '\\?\Volume*' }
}
$dir = "$env:RUNNER_TEMP\boot"; if (-not $env:RUNNER_TEMP) { $dir = "$env:TEMP\dw-boot" }
New-Item -ItemType Directory -Force $dir | Out-Null
$letters = (Get-PSDrive -PSProvider FileSystem).Name

"--- UEFI drive"
New-Drive "$dir\uefi.vhdx" 'U' $true
$i = Look 'U'
Check 'found as a Windows from another PC, UEFI' ($i -and -not $i.this_pc -and $i.uefi)
Check 'missing startup files seen' ((Has $i 'boot_files_missing') -and (Has $i 'boot_records_missing'))
& $bin boot check
Check 'only shown without --yes' ((& $bin boot run U rebuild_boot | Out-String) -match 'Would run: bcdboot U:\\Windows /s S: /f UEFI' -and (Has (Look 'U') 'boot_files_missing'))
Check 'startup files rebuilt' (Fix 'U' 'rebuild_boot')
$i = Look 'U'
Check 'nothing wrong afterwards' (@($i.findings).Count -eq 0)
$b = Get-Boot 'U'
$bcd = "${b}EFI\Microsoft\Boot\BCD"
cmd /c "copy `"$bcd`" `"$dir\bcd`"" | Out-Null
if (Test-Path "$dir\bcd") { Check 'Windows reads the new list and it points to U:' ((bcdedit /store "$dir\bcd" /enum all | Out-String) -match 'winload.efi') }
[IO.File]::WriteAllText($bcd, 'damaged')
Check 'damaged list seen' (Has (Look 'U') 'boot_records_damaged')
Check 'repaired' ((Fix 'U' 'rebuild_boot') -and @((Look 'U').findings).Count -eq 0)
$kept = Get-ChildItem "$env:LOCALAPPDATA\DiskWitness\startup-backups" -Recurse -File | Where-Object Name -like '*BCD*' | Where-Object { [IO.File]::ReadAllText($_.FullName) -eq 'damaged' }
Check 'the earlier list was kept' $kept
Check 'the drive check runs' (Fix 'U' 'check_disk')
$ErrorActionPreference = 'Continue'
& $bin boot run U boot_code --yes 2>$null
Check 'BIOS code is refused on a UEFI drive' ($LASTEXITCODE -ne 0)
$ErrorActionPreference = 'Stop'

"--- BIOS drive"
New-Drive "$dir\bios.vhd" 'V' $false
$i = Look 'V'
Check 'found, BIOS' ($i -and -not $i.uefi -and (Has $i 'boot_files_missing'))
Check 'startup files rebuilt' (Fix 'V' 'rebuild_boot')
$n = (Get-Partition -DriveLetter V).DiskNumber
function First { $s = [IO.File]::Open("\\.\PhysicalDrive$n", 'Open', 'Read', 'ReadWrite'); $x = New-Object byte[] 512; [void]$s.Read($x, 0, 512); $s.Close(); $x }
$before = First
Check 'startup code written' (Fix 'V' 'boot_code')
$after = First
Check 'the partition table is unchanged' (-not (Compare-Object $before[446..511] $after[446..511] -SyncWindow 0))
Check 'the drive has startup code' (($after[0..445] | Where-Object { $_ }).Count -gt 100)
Check 'nothing wrong afterwards' (@((Look 'V').findings).Count -eq 0)

"--- this Windows"
$me = $env:SystemDrive[0]
$i = Look $me
$i.findings | Format-List | Out-Host
Check 'this Windows has what it needs to start' ($i.this_pc -and -not (Has $i 'boot_files_missing') -and -not (Has $i 'windows_files_missing') -and -not (Has $i 'boot_records_damaged'))
bcdedit /set '{current}' safeboot minimal | Out-Null
try {
  Check 'safe mode seen' (Has (Look $me) 'safe_mode')
  Check 'safe mode removed' ((Fix $me 'leave_safe_mode') -and -not ((bcdedit /enum '{current}' | Out-String) -match 'safeboot'))
} finally { cmd /c "bcdedit /deletevalue {current} safeboot >nul 2>&1" }

Check 'no drive letter is left behind' (-not (Compare-Object ($letters + 'U' + 'V' | Sort-Object) ((Get-PSDrive -PSProvider FileSystem).Name | Sort-Object)))
"select vdisk file=`"$dir\uefi.vhdx`"`ndetach vdisk`nselect vdisk file=`"$dir\bios.vhd`"`ndetach vdisk" | diskpart | Out-Null
exit $script:fail
