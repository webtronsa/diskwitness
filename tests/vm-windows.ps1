# A drive in use by Windows, copied to a virtual disk that Windows itself then
# opens. Where Hyper-V runs, the disk is attached to real virtual machines,
# one of which is started, empty of any system.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$bin = (Resolve-Path target\debug\diskwitness.exe).Path
$work = Join-Path $env:RUNNER_TEMP 'vm'; New-Item -ItemType Directory -Force $work | Out-Null
$script:fail = 0
function Test-That($name, $ok) { if ($ok) { "PASS $name" } else { "FAIL $name"; $script:fail = 1 } }
$rng = [Random]::new(5)
function New-Data($path, $size) { $b = [byte[]]::new($size); $rng.NextBytes($b); [IO.File]::WriteAllBytes($path, $b) }
function Invoke-DiskPart($lines) { $lines | Set-Content "$work\d.txt"; $o = diskpart /s "$work\d.txt"; if ($LASTEXITCODE -and "$lines" -match '^select vdisk .+ detach vdisk$') { for ($try = 0; $LASTEXITCODE -and $try -lt 9; $try++) { Start-Sleep 10; $o = diskpart /s "$work\d.txt" } }; if ($LASTEXITCODE) { throw "diskpart: $lines $o" }; Start-Sleep 3 }
# Not Get-ChildItem: the question mark in \\?\Volume{...} is a wildcard to it.
function Get-State($root) {
  $h = @{}; $o = [IO.EnumerationOptions]::new(); $o.RecurseSubdirectories = $true; $o.AttributesToSkip = 'System'
  foreach ($f in [IO.Directory]::EnumerateFiles($root, '*', $o)) { $h[$f.Substring($root.Length)] = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([IO.File]::ReadAllBytes($f))) }
  $h
}
# Open a virtual disk read-only with Windows and compare its files.
function Test-Copy($name, $file, $want) {
  if (-not (Test-Path $file)) { Test-That "$name`: no file" $false; return }
  $before = (Get-FileHash $file).Hash
  $n = (Mount-DiskImage $file -Access ReadOnly -PassThru | Get-DiskImage).Number
  try {
    Start-Sleep 3
    $d = Get-Disk -Number $n; "  Windows sees: $($d.PartitionStyle), $($d.Size) bytes, sectors of $($d.LogicalSectorSize), $($d.OperationalStatus)"
    $v = Get-Partition -DiskNumber $n | Get-Volume | Where-Object FileSystem -eq 'NTFS' | Select-Object -First 1
    $have = Get-State $v.Path
    $bad = @($want.Keys | Where-Object { $have[$_] -ne $want[$_] })
    Test-That "$name`: all $($want.Count) files the same" ($bad.Count -eq 0 -and $want.Count -gt 20); if ($bad) { "  $($have.Count) files found in $($v.Path)"; $bad | Select-Object -First 5 }
  } finally { Dismount-DiskImage $file | Out-Null }
  Test-That "$name`: file not changed by looking" ((Get-FileHash $file).Hash -eq $before)
}

$v = "$work\source.vhd"
Invoke-DiskPart "create vdisk file=$v maximum=700 type=expandable", "select vdisk file=$v", 'attach vdisk', 'convert gpt', 'create partition primary', 'format fs=ntfs quick label=DWVM', 'assign letter=V'
New-Item -ItemType Directory V:\Docs | Out-Null
foreach ($i in 1..40) { New-Data "V:\Docs\letter $i.docx" (3000 + $i * 5000) }
New-Data V:\ledger.db 40000000
Write-VolumeCache V
$now = Get-State 'V:\'
$number = (Get-Partition -DriveLetter V).DiskNumber; $drive = "\\.\PhysicalDrive$number"
"source is $drive"
& $bin info $drive

& $bin to-vm $drive "$work\whole.vhdx" --verify 2>&1 | Tee-Object -Variable said
Test-That 'drive in use: converted' ($LASTEXITCODE -eq 0 -and ($said -join ' ') -match 'VERIFIED')
Test-That 'drive in use: said so' (($said -join ' ') -match 'in use \(V:')
& $bin to-vm $drive "V:\x.vhdx" 2>&1 | Tee-Object -Variable said
Test-That 'onto itself: refused' ($LASTEXITCODE -ne 0 -and ($said -join ' ') -match 'on the drive that is being copied' -and -not (Test-Path V:\x.vhdx))
& $bin to-vm '\\.\V:' "$work\volume.vhdx" --verify 2>&1 | Tee-Object -Variable said
Test-That 'one volume: read to its last byte' (-not (($said -join ' ') -match 'unreadable'))
Test-That 'one volume: converted' ($LASTEXITCODE -eq 0 -and ($said -join ' ') -match 'data disk')
$part = (Get-Partition -DriveLetter V).PartitionNumber
& $bin to-vm $drive "$work\part.vhd" --partition $part --verify 2>&1 | Out-Host
Test-That 'one partition: converted' ($LASTEXITCODE -eq 0)

# A shadow copy, read while other programs go on writing to the drive.
vssadmin create shadow /for=V: | Select-String 'Successfully|Error|ID'
Remove-Item "V:\Docs\*5.docx"; New-Data V:\ledger.db 40000000
$job = Start-Job { $r = [Random]::new(1); $b = [byte[]]::new(3000000); while ($true) { foreach ($i in 1..40) { $r.NextBytes($b); [IO.File]::WriteAllBytes("V:\Docs\letter $i.docx", $b) } } }
Start-Sleep 5
& $bin --snapshot 1 to-vm $drive "$work\shadow.vhdx" --verify 2>&1 | Tee-Object -Variable said
Test-That 'shadow copy: converted' ($LASTEXITCODE -eq 0 -and ($said -join ' ') -match 'shadow copy 1')
Test-That 'shadow copy: read to its last byte' (-not (($said -join ' ') -match 'unreadable'))
Test-That 'shadow copy: still writing meanwhile' ($job.State -eq 'Running')
Stop-Job $job; Remove-Job $job -Force
Invoke-DiskPart "select vdisk file=$v", 'detach vdisk'

Test-Copy 'whole drive' "$work\whole.vhdx" $now
Test-Copy 'volume' "$work\volume.vhdx" $now
Test-Copy 'partition as VHD' "$work\part.vhd" $now
Test-Copy 'shadow copy' "$work\shadow.vhdx" $now

$s = Get-Service vmms -ErrorAction SilentlyContinue
"Hyper-V service: $(if ($s) { $s.Status } else { 'not installed' }); module: $([bool](Get-Module -ListAvailable Hyper-V))"
if (-not $s -or $s.Status -ne 'Running') { 'SKIP Hyper-V: it does not run on this computer'; exit $script:fail }

# Sectors of 4096 bytes.
$k = "$work\large.vhdx"
New-VHD $k -Dynamic -SizeBytes 300MB -LogicalSectorSizeBytes 4096 | Out-Null
$n = (Mount-VHD $k -Passthru).DiskNumber
Initialize-Disk $n -PartitionStyle GPT; $p = New-Partition -DiskNumber $n -UseMaximumSize -AssignDriveLetter
$p | Format-Volume -FileSystem NTFS | Out-Null; $r = "$($p.DriveLetter):\"
foreach ($i in 1..30) { New-Data "$r\file $i.bin" (100000 + $i) }
Write-VolumeCache $p.DriveLetter; $want = Get-State $r
& $bin to-vm "\\.\PhysicalDrive$n" "$work\large-copy.vhdx" --verify 2>&1 | Out-Host
& $bin to-vm "\\.\$($p.DriveLetter):" "$work\large-part.vhdx" --verify 2>&1 | Out-Host
& $bin to-vm "\\.\PhysicalDrive$n" "$work\large-copy.vdi" 2>&1 | Tee-Object -Variable said
Test-That '4096-byte sectors: other formats refused' (($said -join ' ') -match '4096')
Dismount-VHD $k
Test-Copy '4096-byte sectors, drive' "$work\large-copy.vhdx" $want
Test-Copy '4096-byte sectors, partition' "$work\large-part.vhdx" $want

foreach ($f in 'whole.vhdx', 'part.vhd') { Test-That "Test-VHD $f" (Test-VHD "$work\$f"); Get-VHD "$work\$f" | Format-List VhdFormat, VhdType, Size, BlockSize, LogicalSectorSize }
$odd = "Old PC [1]; `$(throw 'x') & 'Co'"
New-VM -Name $odd -Generation 2 -MemoryStartupBytes 512MB -NoVHD | Out-Null
New-VHD "$work\own.vhdx" -Dynamic -SizeBytes 50MB | Out-Null; Get-VM | Where-Object Name -eq $odd | Add-VMHardDiskDrive -Path "$work\own.vhdx"
& $bin vm list
& $bin vm attach "$work\whole.vhdx" --app hyperv --vm $odd 2>&1 | Tee-Object -Variable said
$vm = Get-VM | Where-Object Name -eq $odd
$disks = @($vm | Get-VMHardDiskDrive).Path
Test-That 'Hyper-V: attached beside its own disk' ($LASTEXITCODE -eq 0 -and $disks -contains "$work\whole.vhdx" -and $disks -contains "$work\own.vhdx")
& $bin vm attach "$work\whole.vhdx" --app hyperv --vm $odd 2>&1 | Tee-Object -Variable again
Test-That 'Hyper-V: twice refused' (($again -join ' ') -match 'already attached')
$undo = @($said | Where-Object { "$_" -match '^\s+Get-VM -Id' })[0]; Invoke-Expression "$undo"
Test-That 'Hyper-V: undo works and keeps the file' (@($vm | Get-VMHardDiskDrive).Path -notcontains "$work\whole.vhdx" -and (Test-Path "$work\whole.vhdx"))
foreach ($x in @('whole.vhdx', 'New UEFI', 2), @('volume.vhdx', 'New BIOS', 1)) {
  & $bin vm attach "$work\$($x[0])" --app hyperv --new $x[1] --memory 1024 --folder $work 2>&1 | Out-Host
  $m = Get-VM -Name $x[1]
  Test-That "Hyper-V: $($x[1]) machine" ($m.Generation -eq $x[2] -and $m.MemoryStartup -eq 1GB -and @($m | Get-VMHardDiskDrive).Path -eq "$work\$($x[0])")
}
try {
  Start-VM 'New UEFI'; Start-Sleep 3
  & $bin vm attach "$work\volume.vhdx" --app hyperv --vm 'New UEFI' 2>&1 | Tee-Object -Variable said
  Test-That 'Hyper-V: running machine refused and left on' (($said -join ' ') -match 'is running' -and (Get-VM 'New UEFI').State -eq 'Running')
  Stop-VM 'New UEFI' -TurnOff -Force
} catch { "SKIP running machine: Hyper-V cannot start one here: $_" }
exit $script:fail
