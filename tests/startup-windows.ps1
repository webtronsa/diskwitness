# Startup items of a real Windows: a program, a shortcut, a task and a service,
# switched off and on again, and checked with Windows' own tools.
$ErrorActionPreference = 'Stop'
$bin = '.\target\debug\diskwitness.exe'
$script:fail = 0
function Check($name, $ok) { if ($ok) { "PASS $name" } else { "FAIL $name"; $script:fail = 1 } }
function Items { $j = & $bin startup list --json | Out-String | ConvertFrom-Json; $j.problems | ForEach-Object { Write-Host "note: $_" }; $j.items }
function Set-It($id, $mode) { & $bin startup set $id $mode; if ($LASTEXITCODE) { "FAIL set $id $mode"; $script:fail = 1 } }

$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
if (-not (Test-Path $run)) { New-Item $run -Force | Out-Null }
Set-ItemProperty $run 'DW Test' '"C:\Windows\System32\cmd.exe" /c exit'
Set-ItemProperty $run 'DW Gone' 'C:\No\such\program.exe'
$folder = [Environment]::GetFolderPath('Startup'); New-Item -ItemType Directory -Force $folder | Out-Null
$lnk = (New-Object -ComObject WScript.Shell).CreateShortcut("$folder\DW Shortcut.lnk"); $lnk.TargetPath = 'C:\Windows\System32\cmd.exe'; $lnk.Save()
Register-ScheduledTask 'DW Task' -Action (New-ScheduledTaskAction -Execute 'cmd.exe' -Argument '/c exit') -Trigger (New-ScheduledTaskTrigger -AtLogOn) | Out-Null
New-Service 'DWService' -BinaryPathName 'C:\Tools\dw-none.exe' -StartupType Automatic | Out-Null
try {
  $t = Measure-Command { $script:i = Items }
  "listed $($i.Count) items in $([int]$t.TotalSeconds) s"
  $prog = $i | Where-Object name -eq 'DW Test'
  Check 'program listed as on' ($prog.enabled -and -not $prog.missing)
  Check 'missing program is marked' ($i | Where-Object name -eq 'DW Gone').missing
  $link = $i | Where-Object { $_.kind -eq 'folder' -and $_.name -eq 'DW Shortcut' }
  Check 'shortcut listed' ($link.enabled)
  $task = $i | Where-Object { $_.kind -eq 'task' -and $_.name -eq 'DW Task' }
  Check 'task listed' ($task.enabled)
  $svc = $i | Where-Object id -eq 'service:DWService'
  Check 'service listed as automatic' ($svc.mode -eq 'automatic')
  $own = $i | Where-Object id -eq 'service:EventLog'
  Check "Windows' own service is locked" ($own.system)

  Set-It $prog.id disabled
  $flag = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run').'DW Test'
  Check 'switched off the way Task Manager does it' ($flag[0] -band 1)
  Check 'the entry itself stays' ((Get-ItemProperty $run).'DW Test')
  Set-It $link.id disabled
  Check 'the shortcut stays' (Test-Path "$folder\DW Shortcut.lnk")
  Set-It $task.id disabled
  Check 'task is off' ((Get-ScheduledTask 'DW Task').State -eq 'Disabled')
  foreach ($m in @(@('delayed', 2), @('manual', 3), @('disabled', 4), @('automatic', 2))) {
    Set-It 'service:DWService' $m[0]
    $k = Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Services\DWService'
    Check "service set to $($m[0])" ($k.Start -eq $m[1] -and [bool]$k.DelayedAutostart -eq ($m[0] -eq 'delayed'))
  }
  $j = Items
  Check 'the list shows all three off' (-not (@($j | Where-Object { $_.id -in $prog.id, $link.id, $task.id }).enabled -contains $true))
  foreach ($id in $prog.id, $link.id, $task.id) { Set-It $id enabled }
  $j = Items
  Check 'and on again' (-not (@($j | Where-Object { $_.id -in $prog.id, $link.id, $task.id }).enabled -contains $false))
  $ErrorActionPreference = 'Continue'
  & $bin startup set service:EventLog disabled 2>$null
  Check "Windows' own service cannot be switched off" ($LASTEXITCODE -ne 0 -and (Get-Service EventLog).StartType -eq 'Automatic')
  & $bin startup set "run:HKCU:x' ; New-Item C:\dw-injected ; '" disabled 2>$null
  Check 'names are not run as commands' ($LASTEXITCODE -ne 0 -and -not (Test-Path C:\dw-injected))
} finally {
  $ErrorActionPreference = 'Continue'
  Remove-ItemProperty $run 'DW Test', 'DW Gone'
  Remove-Item "$folder\DW Shortcut.lnk"
  Unregister-ScheduledTask 'DW Task' -Confirm:$false
  sc.exe delete DWService | Out-Null
}
exit $script:fail
