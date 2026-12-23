# Shadow copies made by Windows, read from the virtual disk without Windows.
$ErrorActionPreference = 'Stop'
$bin = (Resolve-Path target\debug\diskwitness.exe).Path
$work = Join-Path $env:RUNNER_TEMP 'vss'; New-Item -ItemType Directory -Force $work | Out-Null
$script:fail = 0
function Test-That($name, $ok) { if ($ok) { "PASS $name" } else { "FAIL $name"; $script:fail = 1 } }
$rng = [Random]::new(7)
function New-Data($path, $size) { $b = [byte[]]::new($size); $rng.NextBytes($b); [IO.File]::WriteAllBytes($path, $b) }
function Invoke-DiskPart($lines) { $lines | Set-Content "$work\d.txt"; diskpart /s "$work\d.txt" | Out-Null; if ($LASTEXITCODE -and "$lines" -match '^select vdisk .+ detach vdisk$') { for ($try = 0; $LASTEXITCODE -and $try -lt 9; $try++) { Start-Sleep 10; diskpart /s "$work\d.txt" | Out-Null } }; if ($LASTEXITCODE) { throw "diskpart: $lines" }; Start-Sleep 3 }
function Get-State($root) { $h = @{}; Get-ChildItem $root -Recurse -File | ForEach-Object { $h[$_.FullName.Substring(3)] = (Get-FileHash -LiteralPath $_.FullName).Hash }; $h }
$v = "$work\v.vhd"
Invoke-DiskPart "create vdisk file=$v maximum=1500 type=fixed", "select vdisk file=$v", 'attach vdisk', 'create partition primary', 'format fs=ntfs quick label=DWVSS', 'assign letter=V'
New-Item -ItemType Directory V:\Docs\Work, V:\Photos | Out-Null
foreach ($i in 1..150) { New-Data "V:\Docs\Work\letter $i.docx" (3000 + $i * 500) }
foreach ($i in 1..12) { New-Data "V:\Photos\img$i.jpg" (2000000 + $i) }
New-Data V:\ledger.db 30000000
$states = @()
$states += Get-State V:\
vssadmin create shadow /for=V: | Select-String 'Successfully|Error|ID'
# Work goes on: some parts of the ledger change, files come and go.
$f = [IO.File]::OpenWrite('V:\ledger.db'); foreach ($i in 1..40) { $f.Position = $i * 700000; $b = [byte[]]::new(5000); $rng.NextBytes($b); $f.Write($b, 0, 5000) }; $f.Close()
Remove-Item V:\Docs\Work\*7.docx; foreach ($i in 1..30) { New-Data "V:\Docs\Work\new $i.docx" 40000 }; Rename-Item V:\Photos\img3.jpg beach.jpg
Write-VolumeCache V; $states += Get-State V:\
vssadmin create shadow /for=V: | Select-String 'Successfully|Error|ID'
# Then every file is encrypted in place and renamed, as ransomware does it.
Get-ChildItem V:\ -Recurse -File | ForEach-Object { New-Data $_.FullName $_.Length; Rename-Item -LiteralPath $_.FullName "$($_.Name).locked" }
Write-VolumeCache V; $states += Get-State V:\
Invoke-DiskPart "select vdisk file=$v", 'detach vdisk'
$before = (Get-FileHash $v).Hash
& $bin snapshots $v | Tee-Object -Variable list
Test-That 'both shadow copies listed' (($list -join ' ') -match '2 shadow copies')
foreach ($n in 1, 2, 3) {
  $as = if ($n -lt 3) { @('--snapshot', "$n") } else { @() }
  $o = "$work\out$n"
  & $bin @as undelete $v --all --out $o 2>"$work\err.txt" | Out-Null; Get-Content "$work\err.txt" | Select-Object -First 2
  $want = $states[$n - 1]
  $bad = @($want.Keys | Where-Object { -not (Test-Path -LiteralPath "$o\$_") -or (Get-FileHash -LiteralPath "$o\$_").Hash -ne $want[$_] })
  Test-That "$(if ($n -lt 3) { "shadow copy $n" } else { 'the drive as it is now' }): all $($want.Count) files as they were" ($bad.Count -eq 0 -and $want.Count -gt 150); $bad | Select-Object -First 6
}
& $bin --snapshot 9 undelete $v 2>$null | Out-Null; Test-That 'a copy that does not exist is refused' ($LASTEXITCODE -ne 0)
Test-That 'image unchanged' ((Get-FileHash $v).Hash -eq $before)
exit $script:fail
