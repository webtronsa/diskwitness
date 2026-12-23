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
$script:ids = @()
function New-Shadow { $t = vssadmin create shadow /for=V: | Out-String; if ($t -notmatch 'Shadow Copy ID: \{([^}]+)\}') { throw "no shadow copy: $t" }; $script:ids += $Matches[1].ToUpper() }
# The number the program gives to a copy that Windows made.
function Get-Number($list, $id) { foreach ($l in $list) { if ($l -match "^\s+(\d+) .*$id") { return [int]$Matches[1] } }; 0 }
function Invoke-Encryption($files) { $files | ForEach-Object { New-Data $_.FullName $_.Length; Rename-Item -LiteralPath $_.FullName "$($_.Name).locked" } }
# Get everything out of one copy. What the program calls recovered must be the
# old contents. What it cannot vouch for must be in the folder "not-certain",
# and what it knows to be damaged must be named as failed.
function Get-Copy($n, $want, $out) {
  & $bin --snapshot $n undelete $v --all --out $out 2>"$out.err" | Out-Null
  Get-Content "$out.err" | Where-Object { $_ -match 'CAUTION|showing|is left' } | Write-Host
  $ok = @{}
  if (Test-Path "$out\diskwitness-report.json") { (Get-Content -Raw "$out\diskwitness-report.json" | ConvertFrom-Json).items | ForEach-Object { $ok[$_.output_path.Substring($out.Length + 1)] = $_.hashes.sha256.ToUpper() } }
  $r = @{ good = 0; wrong = @(); failed = @(); unsure = @(); unsureRight = 0; absent = 0; told = $false }
  $err = Get-Content -Raw "$out.err"; $r.told = $err -match 'not listed'
  foreach ($k in $want.Keys) {
    if ($ok.ContainsKey($k)) { if ($ok[$k] -eq $want[$k]) { $r.good++ } else { $r.wrong += $k } }
    elseif ($ok.ContainsKey("not-certain\$k")) { $r.unsure += $k; if ($ok["not-certain\$k"] -eq $want[$k]) { $r.unsureRight++ } }
    elseif ($err.Contains("failed /$($k.Replace('\', '/')):")) { $r.failed += $k } else { $r.absent++ }
  }
  $r
}
# Puts a file of 16 KiB pieces on chosen places of the volume, with the call
# that defragmenting uses. The places come from the lists in the copies.
Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.ComponentModel; using System.IO; using System.Runtime.InteropServices; using Microsoft.Win32.SafeHandles;
public static class Place {
  [DllImport("kernel32", SetLastError = true, CharSet = CharSet.Unicode)] static extern SafeFileHandle CreateFile(string n, uint access, uint share, IntPtr sec, uint how, uint flags, IntPtr t);
  [DllImport("kernel32", SetLastError = true)] static extern bool DeviceIoControl(SafeFileHandle h, uint code, ref Move m, int n, IntPtr o, int on, out int got, IntPtr ov);
  [StructLayout(LayoutKind.Sequential)] struct Move { public IntPtr File; public long Vcn; public long Lcn; public int Count; }
  // Every third block the copies keep, except parts of the file table.
  public static long[] Kept(string image, long start) {
    var found = new List<long>(); var b = new byte[16384]; var k = new byte[4];
    using (var f = File.OpenRead(image)) for (long at = 0; start + at + 16384 <= f.Length; at += 16384) {
      f.Position = start + at; f.ReadExactly(b, 0, 16384);
      if (BitConverter.ToUInt64(b, 0) != 0x4E48C1763808876B || BitConverter.ToUInt32(b, 20) != 3 || BitConverter.ToInt64(b, 32) != at) continue;
      for (int i = 128; i + 32 <= 16384; i += 32) {
        long to = BitConverter.ToInt64(b, i + 16); if (to == 0 || BitConverter.ToUInt32(b, i + 24) != 0) continue;
        f.Position = start + to; f.ReadExactly(k, 0, 4);
        if (k[0] != 'F' || k[1] != 'I') found.Add(to);
      }
    }
    return found.FindAll(x => found.IndexOf(x) % 3 == 0).ToArray();
  }
  // What is really left of the kept blocks, by comparing with an older image.
  public static string Left(string before, string now, long start) {
    int same = 0, records = 0, recordsSame = 0; var text = ""; var b = new byte[16384]; var x = new byte[16384]; var y = new byte[16384];
    using (var f = File.OpenRead(before)) using (var g = File.OpenRead(now)) for (long at = 0; start + at + 16384 <= f.Length; at += 16384) {
      f.Position = start + at; f.ReadExactly(b, 0, 16384);
      if (BitConverter.ToUInt64(b, 0) != 0x4E48C1763808876B || BitConverter.ToUInt32(b, 20) != 3 || BitConverter.ToInt64(b, 32) != at) continue;
      text += $"\n list {at:x}:";
      for (int i = 128; i + 32 <= 16384; i += 32) {
        long home = BitConverter.ToInt64(b, i), to = BitConverter.ToInt64(b, i + 16); if (to == 0) continue;
        f.Position = g.Position = start + to; f.ReadExactly(x, 0, 16384); g.ReadExactly(y, 0, 16384);
        bool eq = x.AsSpan().SequenceEqual(y), rec = x[0] == 'F' && x[1] == 'I'; if (eq) same++; if (rec) { records++; if (eq) recordsSame++; }
        text += $" {home:x}>{to:x}{(rec ? "R" : "")}{(eq ? "" : "!" + BitConverter.ToString(y, 0, 4))}";
      }
    }
    return $"{same} kept blocks unharmed; {recordsSame} of {records} with file records{text}";
  }
  public static int Put(string file, string volume, long[] places) {
    int ok = 0;
    using (var v = CreateFile(volume, 0xC0000000, 3, IntPtr.Zero, 3, 0, IntPtr.Zero)) using (var f = CreateFile(file, 0x80000000, 3, IntPtr.Zero, 3, 0, IntPtr.Zero)) {
      if (v.IsInvalid || f.IsInvalid) throw new Win32Exception();
      for (int i = 0; i < places.Length; i++) {
        var m = new Move { File = f.DangerousGetHandle(), Vcn = i * 4, Lcn = places[i] / 4096, Count = 4 }; int got;
        if (DeviceIoControl(v, 0x90074, ref m, Marshal.SizeOf(m), IntPtr.Zero, 0, out got, IntPtr.Zero)) ok++;
      }
    }
    return ok;
  }
}
'@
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
# Every file but two is encrypted and renamed, then the copies are deleted.
Invoke-Encryption (Get-ChildItem V:\ -Recurse -File | Where-Object Name -notin 'img1.jpg', 'img2.jpg')
Write-VolumeCache V
vssadmin delete shadows /for=V: /all /quiet | Out-Null
Test-That 'Windows has no shadow copies left' ((vssadmin list shadows /for=V: | Out-String) -notmatch 'Shadow Copy ID')
Dismount-Test
$before = (Get-FileHash $v).Hash
$list = & $bin snapshots $v 2>$null; $list
Test-That 'both deleted copies found' (($list -join ' ') -match '2 shadow copies, 2 of them deleted')
foreach ($n in 1, 2) {
  $want = $states[$n - 1]; $r = Get-Copy $n $want "$work\a$n"
  Test-That "deleted copy ${n}: next to nothing reported missing" (@($list -match "^\s+$n .*DELETED, (9[7-9]|100)% left").Count -eq 1)
  Test-That "deleted copy ${n}: all $($want.Count) files as they were" ($r.good -eq $want.Count -and $want.Count -gt 150); $r | Out-String
}
Test-That 'quick list leaves them out' (((& $bin snapshots --quick $v) -join ' ') -match '0 shadow copies')
Test-That 'image unchanged' ((Get-FileHash $v).Hash -eq $before)

# The attack goes on after the copies are gone: two more files are encrypted in
# place, and a new file lands on some of the blocks the copies had kept.
$places = [Place]::Kept($v, 65536)
Copy-Item $v "$work\before.vhd"
Mount-Test
foreach ($i in 1, 2) { $f = [IO.File]::OpenWrite("V:\Photos\img$i.jpg"); $b = [byte[]]::new($f.Length); $rng.NextBytes($b); $f.Write($b, 0, $b.Length); $f.Close() }
New-Data V:\guard.bin (16384 * $places.Count); Write-VolumeCache V
$moved = [Place]::Put('V:\guard.bin', '\\.\V:', $places)
"$moved of $($places.Count) blocks taken"
Test-That 'some of the old blocks are taken' ($moved -gt 10)
Write-VolumeCache V; $states += Get-State V:\
# A new copy after that is a live one and comes first in the list.
New-Shadow
Remove-Item V:\guard.bin; Invoke-Encryption (Get-ChildItem V:\Docs\Work -File | Select-Object -First 20)
Dismount-Test
$list = & $bin snapshots $v 2>$null; $list
[Place]::Left("$work\before.vhd", $v, 65536)
Test-That 'live copy first, then the deleted ones' (($list -join ' ') -match '3 shadow copies, 2 of them deleted' -and $list[0] -notmatch 'DELETED')
$left = [regex]::Matches(($list -join ' '), 'DELETED, (\d+)% left') | ForEach-Object { [int]$_.Groups[1].Value }
Test-That 'the damage is reported' ($left.Count -eq 2 -and ($left | Measure-Object -Maximum).Maximum -lt 99 -and ($list -join ' ') -match 'was overwritten')
$want = $states[2]; $r = Get-Copy 1 $want "$work\b1"
Test-That "live copy: all $($want.Count) files as they were" ($r.good -eq $want.Count)
foreach ($k in 0, 1) {
  $n = Get-Number $list $script:ids[$k]; $want = $states[$k]; $r = Get-Copy $n $want "$work\b$n"; $r | Out-String
  Test-That "damaged copy $($k + 1): nothing wrong passed off as good" ($r.wrong.Count -eq 0); $r.wrong | Select-Object -First 6
  # Overwritten in place after the copies were deleted, so never called good.
  $named = $r.failed + $r.unsure
  Test-That "damaged copy $($k + 1): damaged files are named" ($named -contains 'Photos\img1.jpg' -and $named -contains 'Photos\img2.jpg' -and $r.failed.Count -gt 0)
  Test-That "damaged copy $($k + 1): most files still come out right" (($r.good + $r.unsureRight) -gt 100)
  Test-That "damaged copy $($k + 1): files that are missing are spoken of" ($r.absent -eq 0 -or $r.told)
}
exit $script:fail
