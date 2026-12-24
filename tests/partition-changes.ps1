# Changes the partitions of a real (virtual) Windows drive with NTFS and exFAT
# volumes: Windows must accept each one at once, with chkdsk and every file fine.
$ErrorActionPreference = 'Stop'
$bin = (Resolve-Path target\debug\diskwitness.exe).Path
$work = Join-Path $env:RUNNER_TEMP 'partitions'; New-Item -ItemType Directory -Force $work | Out-Null
$rng = [Random]::new(5)
$vhd = "$work\disk.vhdx"
"create vdisk file=$vhd maximum=600 type=expandable", "select vdisk file=$vhd", 'attach vdisk' | Set-Content "$work\d.txt"
diskpart /s "$work\d.txt" | Out-Null; if ($LASTEXITCODE) { throw 'diskpart' }
Start-Sleep 3
$num = (Get-DiskImage $vhd).Number
$disk = "\\.\PhysicalDrive$num"
Initialize-Disk -Number $num -PartitionStyle MBR

# Partitions are told apart by size.
$volumes = @(@{ fs = 'NTFS'; size = 150MB; at = 64MB; sums = @{} }, @{ fs = 'exFAT'; size = 60MB; at = 400MB; sums = @{} })
foreach ($v in $volumes) {
  $p = New-Partition -DiskNumber $num -Offset $v.at -Size $v.size -AssignDriveLetter
  Format-Volume -Partition $p -FileSystem $v.fs -NewFileSystemLabel "$($v.fs)DATA" -Confirm:$false | Out-Null
  $root = "$($p.DriveLetter):\"
  New-Item -ItemType Directory "$($root)Documents\deep", "$($root)many" | Out-Null
  $names = @('Documents\large.bin', 'Documents\deep\small.bin') + (1..50 | ForEach-Object { "many\file $_" })
  foreach ($n in $names) {
    $b = [byte[]]::new($(if ($n -like '*large*') { 40000000 } else { 5000 + $rng.Next(90000) })); $rng.NextBytes($b)
    [IO.File]::WriteAllBytes("$root$n", $b); $v.sums[$n] = (Get-FileHash -LiteralPath "$root$n").Hash
  }
  Write-VolumeCache $p.DriveLetter
}

function Test-Drive($what, $style) {
  Update-Disk -Number $num; Start-Sleep 3
  if ((Get-Disk -Number $num).PartitionStyle -ne $style) { throw "${what}: Windows sees $((Get-Disk -Number $num).PartitionStyle)" }
  foreach ($v in $volumes) {
    $p = Get-Partition -DiskNumber $num | Where-Object { $_.Size -ge $v.size -and $_.Size -lt $v.size + 25MB }
    if (-not $p -or $p.Offset -ne $v.at) { Get-Partition -DiskNumber $num | Out-String | Write-Host; throw "${what}: $($v.fs) is not at $($v.at)" }
    if (-not [char]::IsLetter($p.DriveLetter)) { $p | Add-PartitionAccessPath -AssignDriveLetter; Start-Sleep 2; $p = Get-Partition -DiskNumber $num | Where-Object Offset -eq $v.at }
    $root = "$($p.DriveLetter):\"
    foreach ($n in $v.sums.Keys) { if ((Get-FileHash -LiteralPath "$root$n").Hash -ne $v.sums[$n]) { throw "${what}: $($v.fs) $n changed" } }
    $log = chkdsk "$($p.DriveLetter):"
    if ($LASTEXITCODE) { $log | Write-Host; throw "${what}: chkdsk on $($v.fs): $LASTEXITCODE" }
  }
  "PASS $what"
}
# Other programs (a virus scanner, say) may hold a new volume for a moment.
# Messages are taken as plain text: PowerShell would break their lines.
function Invoke-Repair {
  foreach ($try in 1..10) {
    $ErrorActionPreference = 'Continue'
    $out = & $bin repair @args 2>&1 | ForEach-Object { "$_" } | Out-String -Width 4096; $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($out -notmatch 'could not (lock|open) volume') { break }
    Start-Sleep 5
  }
  $script:out = $out
  if ($out -match 'still uses the old') { throw "Windows did not take the new table: $out" }
  $code
}
function Invoke-Change { $c = Invoke-Repair @args; if ($c) { throw "repair $args`: $script:out" } }
function Get-Number($at) { (Get-Partition -DiskNumber $num | Where-Object Offset -eq $at).PartitionNumber }

try {
  Test-Drive 'start' 'MBR'
  $letter = (Get-Partition -DiskNumber $num | Where-Object Offset -eq 64MB).DriveLetter
  $open = [IO.File]::OpenRead("${letter}:\Documents\large.bin")
  $ErrorActionPreference = 'Continue'
  & $bin info $disk 2>&1 | Out-String | Write-Host
  $out = & $bin repair convert $disk --to gpt --journal "$work\j" --yes 2>&1 | ForEach-Object { "$_" } | Out-String -Width 4096
  $ErrorActionPreference = 'Stop'
  if ($out -notmatch 'could not lock') { throw "a drive with an open file: $out" }
  $open.Close()
  'PASS a drive with an open file is refused'

  Invoke-Change convert $disk --to gpt --journal "$work\j1" --yes
  Test-Drive 'converted to GPT' 'GPT'
  Invoke-Change undo (Get-Item "$work\j1\*.journal").FullName --yes
  Test-Drive 'conversion undone' 'MBR'
  Invoke-Change convert $disk --to gpt --journal "$work\j2" --yes
  Test-Drive 'converted again' 'GPT'
  foreach ($to in 71MB, 64MB, 230MB, 64MB) {
    Invoke-Change move $disk --partition (Get-Number $volumes[0].at) --to $to --journal "$work\j3" --yes
    $volumes[0].at = $to
    Test-Drive "NTFS moved to $($to / 1MB) MB" 'GPT'
  }
  foreach ($to in 405MB, 300MB) {
    Invoke-Change move $disk --partition (Get-Number $volumes[1].at) --to $to --journal "$work\j3" --yes
    $volumes[1].at = $to
    Test-Drive "exFAT moved to $($to / 1MB) MB" 'GPT'
  }
  Invoke-Change resize $disk --partition (Get-Number 64MB) --size 170MB --journal "$work\j4" --yes
  Test-Drive 'NTFS partition grown' 'GPT'
  Invoke-Change convert $disk --to mbr --journal "$work\j5" --yes
  Test-Drive 'converted back to MBR' 'MBR'
} finally {
  "select vdisk file=$vhd", 'detach vdisk' | Set-Content "$work\d.txt"; diskpart /s "$work\d.txt" | Out-Null
}
