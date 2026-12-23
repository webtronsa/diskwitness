# UDF volumes made by Windows, as on USB drives and rewritable discs.
$ErrorActionPreference = 'Stop'
$bin = (Resolve-Path target\debug\diskwitness.exe).Path
$work = Join-Path $env:RUNNER_TEMP 'udf'; New-Item -ItemType Directory -Force $work | Out-Null
$script:fail = 0
function Test-That($name, $ok) { if ($ok) { "PASS $name" } else { "FAIL $name"; $script:fail = 1 } }
$rng = [Random]::new(6)
function New-Data($path, $size) { $b = [byte[]]::new($size); $rng.NextBytes($b); [IO.File]::WriteAllBytes($path, $b) }
function Invoke-DiskPart($lines) { $lines | Set-Content "$work\d.txt"; diskpart /s "$work\d.txt" | Out-Null; if ($LASTEXITCODE -and "$lines" -match '^select vdisk .+ detach vdisk$') { for ($try = 0; $LASTEXITCODE -and $try -lt 9; $try++) { Start-Sleep 10; diskpart /s "$work\d.txt" | Out-Null } }; if ($LASTEXITCODE) { throw "diskpart: $lines" }; Start-Sleep 3 }

foreach ($rev in '1.02', '2.01', '2.50') {
  $n = "udf $rev"; "== $n"; $v = "$work\$rev.vhd"
  Invoke-DiskPart "create vdisk file=$v maximum=300 type=fixed", "select vdisk file=$v", 'attach vdisk', 'create partition primary', 'assign letter=U'
  cmd /c "format U: /fs:udf /r:$rev /q /y /v:DWUDF" | Select-Object -Last 3
  New-Item -ItemType Directory U:\Docs\Reports, U:\Stay | Out-Null
  New-Data 'U:\tiny.txt' 300; New-Data 'U:\Docs\Reports\Q3 report.pdf' 5242881; New-Data 'U:\Docs\one.bin' 100000
  foreach ($i in 1..60) { New-Data "U:\Stay\keep number $i.bin" (9000 + $i) }
  Write-VolumeCache U; $gone = @{}; $stay = @{}
  Get-ChildItem U:\ -Recurse -File | ForEach-Object {
    $rel = $_.FullName.Substring(3); $h = (Get-FileHash $_.FullName -Algorithm SHA256).Hash
    if ($rel -match '^(tiny|Docs)') { $gone[$rel] = $h } else { $stay[$rel] = $h }
  }
  Remove-Item U:\tiny.txt; Remove-Item U:\Docs\one.bin; cmd /c 'rd /s /q U:\Docs\Reports'
  Write-VolumeCache U; Start-Sleep 3
  Invoke-DiskPart "select vdisk file=$v", 'detach vdisk'
  $before = (Get-FileHash $v).Hash
  & $bin undelete $v --out "$work\out" 2>"$work\err.txt" | Select-Object -Last 6
  # Windows wipes most deleted names from the disc, so the contents decide.
  $got = @(Get-ChildItem "$work\out" -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object { (Get-FileHash -LiteralPath $_.FullName).Hash })
  $bad = @($gone.Keys | Where-Object { $gone[$_] -notin $got })
  Test-That "${n}: contents of all $($gone.Count) deleted files recovered intact" ($bad.Count -eq 0 -and $gone.Count -eq 3); $bad
  $extra = @($stay.Values | Where-Object { $_ -in $got })
  Test-That "${n}: live files not listed as deleted" ($extra.Count -eq 0)
  & $bin undelete $v --all --out "$work\all" 2>"$work\err.txt" | Out-Null
  $bad = @($stay.Keys | Where-Object { -not (Test-Path -LiteralPath "$work\all\$_") -or (Get-FileHash -LiteralPath "$work\all\$_").Hash -ne $stay[$_] })
  Test-That "${n}: all $($stay.Count) live files read back" ($bad.Count -eq 0 -and $stay.Count -ge 60); $bad | Select-Object -First 5
  Test-That "${n}: volume unchanged" ((Get-FileHash $v).Hash -eq $before)
  Remove-Item $v, "$work\out", "$work\all" -Recurse -Force -ErrorAction SilentlyContinue
}
exit $script:fail
