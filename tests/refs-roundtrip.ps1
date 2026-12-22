# ReFS volumes made by Windows on virtual disks: deleted files must come back
# byte for byte with their folders, and live files must not be listed.
$ErrorActionPreference = 'Stop'
$bin = (Resolve-Path target\debug\diskwitness.exe).Path
$work = Join-Path $env:RUNNER_TEMP 'refs'; New-Item -ItemType Directory -Force $work | Out-Null
$script:fail = 0
function Test-That($name, $ok) { if ($ok) { "PASS $name" } else { "FAIL $name"; $script:fail = 1 } }
$rng = [Random]::new(5)
function New-Data($path, $size) { $b = [byte[]]::new($size); $rng.NextBytes($b); [IO.File]::WriteAllBytes($path, $b) }
function Invoke-DiskPart($lines) { $lines | Set-Content "$work\d.txt"; diskpart /s "$work\d.txt" | Out-Null; if ($LASTEXITCODE) { throw "diskpart: $lines" }; Start-Sleep 3 }

foreach ($case in @(@{ name = '4K'; cluster = 4096; sums = $false }, @{ name = '64K'; cluster = 65536; sums = $false }, @{ name = 'integrity'; cluster = 4096; sums = $true })) {
  $n = "refs $($case.name)"; "== $n"
  $v = "$work\$($case.name).vhdx"
  Invoke-DiskPart "create vdisk file=$v maximum=6000 type=expandable", "select vdisk file=$v", 'attach vdisk'
  $num = (Get-DiskImage $v).Number
  Initialize-Disk -Number $num -PartitionStyle GPT
  New-Partition -DiskNumber $num -UseMaximumSize -DriveLetter R | Out-Null
  Format-Volume -DriveLetter R -FileSystem ReFS -AllocationUnitSize $case.cluster -SetIntegrityStreams $case.sums -NewFileSystemLabel DWTEST -Confirm:$false | Out-Null
  (fsutil fsinfo refsinfo R: | Select-String 'Version|Per Cluster') -join '; '
  New-Item -ItemType Directory R:\Docs\Reports, R:\Photos\2024, R:\Many, R:\Stay | Out-Null
  New-Data 'R:\tiny.txt' 300; New-Data 'R:\Photos\2024\Holiday picture.jpg' 350000; New-Data 'R:\Docs\Reports\Q3 report.pdf' 5242881
  New-Item -ItemType File R:\Docs\empty.txt | Out-Null
  # Written in turns, so that they end up in many pieces.
  foreach ($i in 1..60) { foreach ($f in 'R:\Docs\Reports\pieces.bin', 'R:\Stay\other.bin') {
    $b = [byte[]]::new(100000); $rng.NextBytes($b); $s = [IO.File]::Open($f, 'Append'); $s.Write($b, 0, $b.Length); $s.Flush($true); $s.Close() } }
  foreach ($i in 1..300) { New-Data "R:\Many\document number $i.txt" (200 + $i * 7) }
  foreach ($i in 1..20) { New-Data "R:\Stay\keep$i.bin" 9000 }
  New-Data 'R:\Stay\before.bin' 70000
  Rename-Item R:\Stay\before.bin after.bin
  Write-VolumeCache R; Start-Sleep 5
  $gone = @{}; $stay = @{}
  Get-ChildItem R:\ -Recurse -File | ForEach-Object {
    $rel = $_.FullName.Substring(3); $h = (Get-FileHash $_.FullName -Algorithm SHA256).Hash
    if ($rel -match '^(tiny|Photos|Docs\\Reports|Many\\.*5\.txt)') {
      $gone[$rel] = $h; New-Item -ItemType Directory -Force (Split-Path "$work\orig\$rel") | Out-Null; Copy-Item -LiteralPath $_.FullName "$work\orig\$rel"
    } else { $stay[$rel] = $h }
  }
  Remove-Item R:\tiny.txt; Remove-Item 'R:\Many\*5.txt'
  cmd /c rd /s /q R:\Photos; cmd /c rd /s /q R:\Docs\Reports
  Write-VolumeCache R; Start-Sleep 5
  Invoke-DiskPart "select vdisk file=$v", 'detach vdisk'

  $before = (Get-FileHash $v).Hash
  & $bin undelete $v --out "$work\out" 2>"$work\err.txt" | Select-Object -Last 4
  if ($LASTEXITCODE) { Get-Content "$work\err.txt" }
  $bad = @($gone.Keys | Where-Object { -not (Test-Path -LiteralPath "$work\out\$_") -or (Get-FileHash -LiteralPath "$work\out\$_").Hash -ne $gone[$_] })
  # Windows sometimes reuses the space of a deleted file, or of its record, at
  # once. At most two files are excused, and only when that is what happened.
  # Known limit: without a record, contents left in the log are not found.
  $excused = 0
  foreach ($f in $bad) {
    $o = Get-Item -LiteralPath "$work\out\$f" -ErrorAction SilentlyContinue
    if ($o) { "  ${f}: came back with $($o.Length) bytes and other contents" } else { "  ${f}: not listed" }
    python tests\refs-missing.py $v "$work\orig\$f" $(if ($o) { $o.FullName } else { '-' })
    if ($LASTEXITCODE -eq 3) { "  ${f}: its contents were overwritten by Windows"; $excused++ }
    if ($LASTEXITCODE -eq 4 -and -not $o) { "  ${f}: its record was overwritten by Windows; the contents are left but not found"; $excused++ }
  }
  Test-That "${n}: all $($gone.Count) deleted files recovered intact, except $excused whose contents or record were overwritten" ($bad.Count -eq $excused -and $excused -le 2 -and $gone.Count -gt 30)
  $extra = @(Get-ChildItem "$work\out" -Recurse -File | ForEach-Object { $_.FullName.Substring("$work\out\".Length) } | Where-Object { -not $gone.ContainsKey($_) -and $_ -notmatch 'diskwitness-report|System Volume|\$Orphan' })
  Test-That "${n}: live and renamed files not listed" ($extra.Count -eq 0); $extra | Select-Object -First 8
  & $bin undelete $v --all --out "$work\all" 2>"$work\err.txt" | Out-Null
  $bad = @($stay.Keys | Where-Object { -not (Test-Path -LiteralPath "$work\all\$_") -or (Get-FileHash -LiteralPath "$work\all\$_").Hash -ne $stay[$_] })
  Test-That "${n}: all $($stay.Count) live files read back" ($bad.Count -eq 0 -and $stay.Count -gt 250); $bad | Select-Object -First 8
  Test-That "${n}: volume unchanged" ((Get-FileHash $v).Hash -eq $before)
  Remove-Item $v, "$work\out", "$work\all", "$work\orig" -Recurse -Force
}
exit $script:fail
