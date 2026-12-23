# Lists what starts with Windows, or switches one item on or off.
# The action arrives in environment variables, never as part of the script.
# No double quotes in this file: it is passed as a command-line argument.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false
$RunPath = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Run'
$ApprovedPath = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved'
$AppsPath = 'SOFTWARE\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData'
$Runs = @{
  HKCU   = @('CurrentUser', 'Registry64', 'Run')
  HKLM   = @('LocalMachine', 'Registry64', 'Run')
  HKLM32 = @('LocalMachine', 'Registry32', 'Run32')
}
$Folders = @{
  user    = @('CurrentUser', [Environment]::GetFolderPath('Startup'))
  machine = @('LocalMachine', [Environment]::GetFolderPath('CommonStartup'))
}
$ServiceModes = @{ automatic = 'auto'; delayed = 'delayed-auto'; manual = 'demand'; disabled = 'disabled' }

function Open-Hive($hive, $view) { [Microsoft.Win32.RegistryKey]::OpenBaseKey($hive, $view) }

# The program a command line starts, without its arguments.
function Get-Program([string]$cmd) {
  $c = [Environment]::ExpandEnvironmentVariables($cmd).Trim()
  $c = $c -replace '^\\\?\?\\', '' -replace '^\\SystemRoot\\', ($env:SystemRoot + '\')
  if ($c -match '^\x22([^\x22]+)\x22') { $p = $Matches[1] }
  elseif ($c -match '^(.+?\.(exe|com|bat|cmd|vbs|js|ps1|lnk|scr))(\s|$)') { $p = $Matches[1] }
  else { $p = ($c -split '\s+')[0] }
  if ($p -and $p -notmatch '^([a-zA-Z]:|\\\\)') {
    $found = Get-Command $p -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($found) { $p = $found.Path }
  }
  $p
}

$FileInfo = @{}
function Get-FileFacts([string]$path) {
  if (-not $FileInfo.ContainsKey($path)) {
    $facts = @{ company = ''; about = ''; gone = $false }
    try {
      [void][IO.File]::GetAttributes($path)
      $v = [Diagnostics.FileVersionInfo]::GetVersionInfo($path)
      $facts.company = ([string]$v.CompanyName).Trim()
      $facts.about = ([string]$v.FileDescription).Trim()
    } catch {
      # Only 'not found' means that it is gone; it may just be out of bounds.
      $e = $_.Exception
      while ($e.InnerException) { $e = $e.InnerException }
      $facts.gone = $e -is [IO.FileNotFoundException] -or $e -is [IO.DirectoryNotFoundException]
    }
    $FileInfo[$path] = $facts
  }
  $FileInfo[$path]
}

# Part of Windows itself: in the Windows folder and made by Microsoft, or its antivirus.
function Test-Windows([string]$path, $facts) {
  if ($path -match '\\(Windows|Microsoft) Defender') { return $true }
  $path.StartsWith($env:SystemRoot + '\', 'OrdinalIgnoreCase') -and
    (-not $facts.company -or $facts.company -like 'Microsoft*')
}

function New-Item2($id, $kind, $name, $command, $enabled, $machine) {
  $path = Get-Program $command
  $facts = Get-FileFacts ([string]$path)
  $system = Test-Windows ([string]$path) $facts
  # Windows puts nothing of its own in the Startup folders.
  if ($kind -eq 'folder') { $system = $false }
  # A Windows program with arguments may well be starting something else.
  if ($kind -ne 'service' -and $id -notlike 'task:\Microsoft\Windows\*' -and $command -match '\.exe\S?\s+\S') { $system = $false }
  # Store apps are kept where even administrators may not look.
  $known = $path -match '^[a-zA-Z]:\\' -and $path -notlike '*\WindowsApps\*'
  [ordered]@{
    id = $id; kind = $kind; name = $name; command = $command; path = [string]$path
    company = $facts.company; about = $facts.about
    enabled = [bool]$enabled; mode = $null; running = $null
    machine = [bool]$machine; system = [bool]$system
    missing = [bool]($known -and $facts.gone)
  }
}

# Task Manager keeps its on/off choice here; an odd first byte means off.
function Test-Approved($hive, $sub, $name) {
  $k = (Open-Hive $hive 'Registry64').OpenSubKey($ApprovedPath + '\' + $sub)
  if (-not $k) { return $true }
  $v = $k.GetValue($name)
  -not ($v -is [byte[]] -and $v.Length -and ($v[0] -band 1))
}
function Set-Approved($hive, $sub, $name, $on) {
  $k = (Open-Hive $hive 'Registry64').CreateSubKey($ApprovedPath + '\' + $sub)
  $v = New-Object byte[] 12
  if ($on) { $v[0] = 2 } else {
    $v[0] = 3
    [BitConverter]::GetBytes([DateTime]::UtcNow.ToFileTimeUtc()).CopyTo($v, 4)
  }
  $k.SetValue($name, $v, 'Binary')
}

function Get-RunItems {
  foreach ($r in $Runs.Keys) {
    $k = (Open-Hive $Runs[$r][0] $Runs[$r][1]).OpenSubKey($RunPath)
    if (-not $k) { continue }
    foreach ($n in $k.GetValueNames()) {
      if (-not $n) { continue }
      New-Item2 ('run:' + $r + ':' + $n) 'run' $n ([string]$k.GetValue($n)) (Test-Approved $Runs[$r][0] $Runs[$r][2] $n) ($r -ne 'HKCU')
    }
  }
}

function Get-FolderItems {
  $shell = New-Object -ComObject WScript.Shell
  foreach ($f in $Folders.Keys) {
    $dir = $Folders[$f][1]
    if (-not $dir -or -not [IO.Directory]::Exists($dir)) { continue }
    foreach ($e in [IO.Directory]::GetFiles($dir)) {
      $file = [IO.Path]::GetFileName($e)
      if ($file -eq 'desktop.ini') { continue }
      $command = [char]34 + $e + [char]34
      if ($file -like '*.lnk') {
        $l = $shell.CreateShortcut($e)
        if ($l.TargetPath) { $command = ([char]34 + $l.TargetPath + [char]34 + ' ' + $l.Arguments).Trim() }
      }
      New-Item2 ('folder:' + $f + ':' + $file) 'folder' ([IO.Path]::GetFileNameWithoutExtension($e)) $command (Test-Approved $Folders[$f][0] 'StartupFolder' $file) ($f -eq 'machine')
    }
  }
}

function Get-AppItems {
  $root = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($AppsPath)
  if (-not $root) { return }
  foreach ($pkg in $root.GetSubKeyNames()) {
    $k = $root.OpenSubKey($pkg)
    foreach ($t in $k.GetSubKeyNames()) {
      $state = $k.OpenSubKey($t).GetValue('State')
      if ($state -isnot [int]) { continue }
      $name = ($pkg -replace '_[^_]+$', '') -replace '^[0-9A-Fa-f]{8,}\.', ''
      $i = New-Item2 ('app:' + $pkg + ':' + $t) 'app' $name '' ($state -in 2, 4) $false
      $i.system = $false; $i.missing = $false; $i.command = $pkg
      # 3 and 4 are set by the organisation's policy.
      if ($state -in 3, 4) { $i.system = $true }
      $i
    }
  }
}

function Get-StartTasks($folder) {
  foreach ($t in $folder.GetTasks(1)) {
    $starts = $false
    # 8 is at boot, 9 is at sign-in.
    foreach ($g in $t.Definition.Triggers) { if ($g.Type -in 8, 9) { $starts = $true } }
    if (-not $starts) { continue }
    $command = ''
    foreach ($a in $t.Definition.Actions) {
      if ($a.Type -eq 0) { $command = ([char]34 + ([string]$a.Path).Trim([char]34) + [char]34 + ' ' + $a.Arguments).Trim(); break }
    }
    $i = New-Item2 ('task:' + $t.Path) 'task' $t.Name $command $t.Enabled $true
    if (-not $i.about) { $i.about = [string]$t.Definition.RegistrationInfo.Description }
    $i.running = $t.State -eq 4
    $i
  }
  foreach ($f in $folder.GetFolders(0)) {
    if ($f.Path -ne '\Microsoft') { Get-StartTasks $f }
  }
}
function Get-Scheduler { $s = New-Object -ComObject Schedule.Service; $s.Connect(); $s }

function Get-Services([string]$only) {
  $q = @{ ClassName = 'Win32_Service' }
  if ($only) { $q.Filter = 'Name=''' + ($only -replace '\\', '\\' -replace '''', '\''') + '''' }
  foreach ($s in Get-CimInstance @q) {
    $mode = switch ($s.StartMode) { 'Auto' { if ($s.DelayedAutoStart) { 'delayed' } else { 'automatic' } } 'Manual' { 'manual' } 'Disabled' { 'disabled' } default { $null } }
    if (-not $mode) { continue }
    $i = New-Item2 ('service:' + $s.Name) 'service' ([string]$s.DisplayName) ([string]$s.PathName) ($mode -ne 'disabled') $true
    # A program Windows will not describe could be anything; leave it alone.
    if (-not $s.PathName) { $i.system = $true }
    if ($s.Description) { $i.about = [string]$s.Description }
    $i.mode = $mode
    $i.running = $s.State -eq 'Running'
    $i
  }
}

function Find-Item($id) {
  $kind, $rest = $id -split ':', 2
  $all = switch ($kind) {
    'run' { Get-RunItems } 'folder' { Get-FolderItems } 'app' { Get-AppItems }
    'task' { Get-StartTasks (Get-Scheduler).GetFolder('\') } 'service' { Get-Services $rest }
  }
  $hit = @($all | Where-Object { $_.id -ceq $id })
  if ($hit.Count -ne 1) { throw 'This item is no longer there. Refresh the list.' }
  $hit[0]
}

function Set-Item2($id, $mode) {
  $item = Find-Item $id
  if ($item.system) { throw 'This belongs to Windows or is set by your organisation, so DiskWitness does not change it.' }
  $on = $mode -ne 'disabled'
  $kind, $a, $b = $id -split ':', 3
  switch ($kind) {
    'run' { Set-Approved $Runs[$a][0] $Runs[$a][2] $b $on }
    'folder' { Set-Approved $Folders[$a][0] 'StartupFolder' $b $on }
    'app' {
      $k = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($AppsPath + '\' + $a + '\' + $b, $true)
      $k.SetValue('State', $(if ($on) { 2 } else { 1 }), 'DWord')
    }
    'task' { (Get-Scheduler).GetFolder('\').GetTask($id.Substring(5)).Enabled = $on }
    'service' {
      $start = $ServiceModes[$mode]
      if (-not $start) { throw 'Unknown start type.' }
      $out = & ($env:SystemRoot + '\System32\sc.exe') config $id.Substring(8) start= $start
      if ($LASTEXITCODE -eq 5) { throw (New-Object UnauthorizedAccessException) }
      if ($LASTEXITCODE) { throw (($out | Where-Object { $_ }) -join ' ') }
    }
  }
  $now = Find-Item $id
  if ($now.enabled -ne $on -or ($kind -eq 'service' -and $now.mode -ne $mode)) { throw 'Windows did not keep the change.' }
  $now
}

try {
  if ($env:DW_ACTION -eq 'set') {
    $r = @{ items = @(Set-Item2 $env:DW_ID $env:DW_MODE); problems = @() }
  } else {
    $items = @(); $problems = @()
    foreach ($part in @(
        @('startup programs', { Get-RunItems }), @('the Startup folders', { Get-FolderItems }),
        @('Store apps', { Get-AppItems }), @('scheduled tasks', { Get-StartTasks (Get-Scheduler).GetFolder('\') }),
        @('services', { Get-Services }))) {
      try { $items += @(& $part[1]) } catch { $problems += 'Could not read ' + $part[0] + ': ' + $_.Exception.Message }
    }
    $r = @{ items = $items; problems = $problems }
  }
} catch {
  $e = $_.Exception
  while ($e.InnerException) { $e = $e.InnerException }
  $denied = $e -is [UnauthorizedAccessException] -or $e -is [Security.SecurityException]
  $r = @{ error = $(if ($denied) { 'Changing this needs administrator rights.' } else { $e.Message }) }
}
ConvertTo-Json $r -Depth 4 -Compress
