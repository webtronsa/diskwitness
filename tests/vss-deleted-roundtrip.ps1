# Shadow copies made by Windows and deleted by Windows, as ransomware does it,
# found again on the virtual disk without Windows.
$ErrorActionPreference = 'Stop'
$bin = (Resolve-Path target\debug\diskwitness.exe).Path
$work = Join-Path $env:RUNNER_TEMP 'vssdel'; New-Item -ItemType Directory -Force $work | Out-Null
$script:fail = 0
function Test-That($name, $ok) { if ($ok) { "PASS $name" } else { "FAIL $name"; $script:fail = 1 } }
$rng = [Random]::new(11)
function New-Data($path, $size) { $b = [byte[]]::new($size); $rng.NextBytes($b); [IO.File]::WriteAllBytes($path, $b) }
function Invoke-DiskPart($lines) { $lines | Set-Content "$work\d.txt"; diskpart /s "$work\d.txt" | Out-Null; if ($LASTEXITCODE) { throw "diskpart: $lines" }; Start-Sleep 3 }
function Mount-Test { Invoke-DiskPart "select vdisk file=$v", 'attach vdisk'; if (-not (Test-Path V:\)) { Invoke-DiskPart "select vdisk file=$v", 'select partition 1', 'assign letter=V' } }
function Dismount-Test { Write-VolumeCache V; Invoke-DiskPart "select vdisk file=$v", 'detach vdisk' }
function Get-State($root) { $h = @{}; Get-ChildItem $root -Recurse -File | ForEach-Object { $h[$_.FullName.Substring(3)] = (Get-FileHash -LiteralPath $_.FullName).Hash }; $h }
function New-Shadow { vssadmin create shadow /for=V: | Select-String 'Successfully|Error|ID'; if ($LASTEXITCODE) { throw 'no shadow copy' } }
function Invoke-Encryption($files) { $files | ForEach-Object { New-Data $_.FullName $_.Length; Rename-Item -LiteralPath $_.FullName "$($_.Name).locked" } }
# Get everything out of one copy. What the program calls recovered must be the
# old contents; what it cannot vouch for must be named as failed.
function Get-Copy($n, $want, $out) {
  & $bin --snapshot $n undelete $v --all --out $out 2>"$out.err" | Out-Null
  Get-Content "$out.err" | Where-Object { $_ -match 'CAUTION|showing|is left' } | Write-Host
  $ok = @{}
  if (Test-Path "$out\diskwitness-report.json") { (Get-Content -Raw "$out\diskwitness-report.json" | ConvertFrom-Json).items | ForEach-Object { $ok[$_.output_path.Substring($out.Length + 1)] = $_.hashes.sha256.ToUpper() } }
  $r = @{ good = 0; wrong = @(); failed = 0; absent = 0 }
  $err = Get-Content -Raw "$out.err"
  foreach ($k in $want.Keys) {
    if ($ok.ContainsKey($k)) { if ($ok[$k] -eq $want[$k]) { $r.good++ } else { $r.wrong += $k } }
    elseif ($err.Contains("failed /$($k.Replace('\', '/')):")) { $r.failed++ } else { $r.absent++ }
  }
  $r
}
$v = "$work\v.vhd"
Invoke-DiskPart "create vdisk file=$v maximum=1500 type=fixed", "select vdisk file=$v", 'attach vdisk', 'create partition primary', 'format fs=ntfs quick label=DWDEL', 'assign letter=V'
New-Item -ItemType Directory V:\Docs\Work, V:\Photos | Out-Null
foreach ($i in 1..120) { New-Data "V:\Docs\Work\letter $i.docx" (3000 + $i * 500) }
foreach ($i in 1..40) { New-Data "V:\Docs\note $i.txt" (100 + $i) }
foreach ($i in 1..12) { New-Data "V:\Photos\img$i.jpg" (2000000 + $i) }
New-Data V:\ledger.db 30000000
$states = @(); $states += Get-State V:\
New-Shadow
$f = [IO.File]::OpenWrite('V:\ledger.db'); foreach ($i in 1..40) { $f.Position = $i * 700000; $b = [byte[]]::new(5000); $rng.NextBytes($b); $f.Write($b, 0, 5000) }; $f.Close()
Remove-Item V:\Docs\Work\*7.docx; foreach ($i in 1..30) { New-Data "V:\Docs\Work\new $i.docx" 40000 }; Rename-Item V:\Photos\img3.jpg beach.jpg
Write-VolumeCache V; $states += Get-State V:\
New-Shadow
# Every file is encrypted in place and renamed, then the copies are deleted.
Invoke-Encryption (Get-ChildItem V:\ -Recurse -File)
Write-VolumeCache V
vssadmin delete shadows /for=V: /all /quiet | Out-Null
Test-That 'Windows has no shadow copies left' ((vssadmin list shadows /for=V: | Out-String) -notmatch 'Shadow Copy ID')
Dismount-Test
$before = (Get-FileHash $v).Hash
$list = & $bin snapshots $v 2>$null; $list
Test-That 'both deleted copies found' (($list -join ' ') -match '2 shadow copies, 2 of them deleted')
foreach ($n in 1, 2) {
  $want = $states[$n - 1]; $r = Get-Copy $n $want "$work\a$n"
  Test-That "deleted copy ${n}: all $($want.Count) files as they were" ($r.good -eq $want.Count -and $want.Count -gt 150); $r | Out-String
}
Test-That 'quick list leaves them out' (((& $bin snapshots --quick $v) -join ' ') -match '0 shadow copies')
Test-That 'image unchanged' ((Get-FileHash $v).Hash -eq $before)

# The attack goes on after the copies are gone: a third of the files change
# again, new ones fill much of the drive, some of those are deleted.
Mount-Test
Get-ChildItem V:\Photos -File | Select-Object -First 4 | ForEach-Object { New-Data $_.FullName $_.Length }
$free = (Get-PSDrive V).Free; $i = 0
while ((Get-PSDrive V).Free -gt $free * 0.35) { New-Data "V:\fill$i.bin" 20000000; $i++ }
Remove-Item V:\fill*5.bin
Write-VolumeCache V; $states += Get-State V:\
# A new copy after that is a live one and comes first in the list.
New-Shadow
Remove-Item V:\fill1*.bin; Invoke-Encryption (Get-ChildItem V:\Docs\Work -File | Select-Object -First 20)
Dismount-Test
$list = & $bin snapshots $v 2>$null; $list
Test-That 'live copy first, then the deleted ones' (($list -join ' ') -match '3 shadow copies, 2 of them deleted' -and $list[0] -notmatch 'DELETED')
$left = [regex]::Matches(($list -join ' '), 'DELETED, (\d+)% left') | ForEach-Object { [int]$_.Groups[1].Value }
Test-That 'the damage is reported' ($left.Count -eq 2 -and ($left | Measure-Object -Maximum).Maximum -lt 100)
$want = $states[2]; $r = Get-Copy 1 $want "$work\b1"
Test-That "live copy: all $($want.Count) files as they were" ($r.good -eq $want.Count)
foreach ($n in 2, 3) {
  $want = $states[$n - 2]; $r = Get-Copy $n $want "$work\b$n"; $r | Out-String
  Test-That "damaged copy ${n}: nothing wrong passed off as good" ($r.wrong.Count -eq 0); $r.wrong | Select-Object -First 6
  Test-That "damaged copy ${n}: damaged files are named" ($r.failed -gt 0)
}
exit $script:fail
