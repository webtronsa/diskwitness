# Drives, partitions and volumes, for the check of what Windows needs to start.
# Only reads. No double quotes in this file: it is passed as an argument.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false
try {
  $vol = @{}
  foreach ($v in Get-Volume) { $vol[$v.Path] = $v }
  $disks = foreach ($d in Get-Disk) {
    [ordered]@{ number = [int]$d.Number; name = [string]$d.FriendlyName; style = [string]$d.PartitionStyle; health = [string]$d.HealthStatus }
  }
  $parts = foreach ($p in Get-Partition) {
    $guid = @($p.AccessPaths | Where-Object { $_ -like '\\?\Volume*' })[0]
    $v = if ($guid) { $vol[$guid] }
    $letter = if ([int]$p.DriveLetter) { [string]$p.DriveLetter } else { '' }
    [ordered]@{
      disk = [int]$p.DiskNumber; number = [int]$p.PartitionNumber; letter = $letter; path = [string]$guid
      gpt = ([string]$p.GptType).Trim('{}').ToLower(); active = [bool]$p.IsActive; system = [bool]$p.IsSystem; boot = [bool]$p.IsBoot
      fs = [string]$v.FileSystem; health = [string]$v.HealthStatus; free = [uint64]$v.SizeRemaining; size = [uint64]$p.Size
    }
  }
  $r = @{ disks = @($disks); parts = @($parts) }
} catch { $r = @{ error = $_.Exception.Message } }
ConvertTo-Json $r -Depth 4 -Compress
