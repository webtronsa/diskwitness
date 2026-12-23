# Shadow copies made by Windows and deleted by Windows, as ransomware does it,
# found again on the virtual disk without Windows.
$ErrorActionPreference = 'Stop'
$bin = (Resolve-Path target\debug\diskwitness.exe).Path
$work = Join-Path $env:RUNNER_TEMP 'vssdel'; New-Item -ItemType Directory -Force $work | Out-Null
$script:fail = 0
function Test-That($name, $ok) { if ($ok) { "PASS $name" } else { "FAIL $name"; $script:fail = 1 } }
$rng = [Random]::new(11)
function New-Data($path, $size) { $b = [byte[]]::new($size); $rng.NextBytes($b); [IO.File]::WriteAllBytes($path, $b) }
function Invoke-DiskPart($lines) { $lines | Set-Content "$work\d.txt"; diskpart /s "$work\d.txt" | Out-Null; if ("$lines" -match 'detach vdisk$') { for ($try = 0; $LASTEXITCODE -and $try -lt 9; $try++) { Start-Sleep 10; diskpart /s "$work\d.txt" | Out-Null } }; if ($LASTEXITCODE) { throw "diskpart: $lines" }; Start-Sleep 3 }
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
  $r = @{ good = 0; wrong = @(); failed = @(); unsure = @(); right = @(); absent = 0; told = $false }
  $err = Get-Content -Raw "$out.err"; $r.told = $err -match 'not listed'
  foreach ($k in $want.Keys) {
    if ($ok.ContainsKey($k)) { if ($ok[$k] -eq $want[$k]) { $r.good++; $r.right += $k } else { $r.wrong += $k } }
    elseif ($ok.ContainsKey("not-certain\$k")) { $r.unsure += $k; if ($ok["not-certain\$k"] -eq $want[$k]) { $r.right += $k } }
    elseif ($err.Contains("failed /$($k.Replace('\', '/')):")) { $r.failed += $k } else { $r.absent++ }
  }
  $r
}
# Puts a file of 16 KiB pieces on chosen places of the volume, with the call
# that defragmenting uses. The places come from the lists in the copies.
Add-Type -TypeDefinition @'
using System; using System.Collections; using System.Collections.Generic; using System.ComponentModel; using System.IO; using System.Runtime.InteropServices; using System.Security.Cryptography; using Microsoft.Win32.SafeHandles;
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
  public sealed class Fate { public List<string> Whole = new(), Hurt = new(), Gone = new(), Missed = new(); public int Right; public bool NoList; public string Note = ""; }
  sealed class Lay { public Dictionary<long, (long at, bool moved)> Base = new(); public Dictionary<long, List<(long at, uint parts)>> Own = new(); public HashSet<long> Bad = new(); public long Head; public bool Gone = true; }
  sealed class Rec { public byte[] Raw, Data, Inside; public string Name; public long Parent, Size; public bool Dir; public List<(long at, long len)> Runs = new(); }
  static byte[] At(FileStream f, long at, int n) { var b = new byte[n]; f.Position = at; f.ReadExactly(b, 0, n); return b; }
  // The lists of all copies in an image, and with a second image which of
  // their entries are no longer there.
  static List<Lay> Lays(FileStream f, FileStream now, long start) {
    var all = new List<Lay>(); var b = new byte[48];
    for (long p = 0; start + p + 16384 <= f.Length; p += 16384) {
      f.Position = start + p; f.ReadExactly(b, 0, 48);
      if (BitConverter.ToUInt64(b, 0) != 0x4E48C1763808876B || BitConverter.ToUInt32(b, 20) != 3 || BitConverter.ToInt64(b, 32) != p || BitConverter.ToInt64(b, 24) != 16384) continue;
      var l = new Lay { Head = p }; var back = new Dictionary<long, long>();
      for (long at = p; at != 0;) {
        var x = At(f, start + at, 16384); bool bad = now != null && !x.AsSpan().SequenceEqual(At(now, start + at, 16384)); l.Gone &= bad;
        for (int i = 128; i + 32 <= 16384; i += 32) {
          long home = BitConverter.ToInt64(x, i), other = BitConverter.ToInt64(x, i + 8), to = BitConverter.ToInt64(x, i + 16); uint kind = BitConverter.ToUInt32(x, i + 24), parts = BitConverter.ToUInt32(x, i + 28);
          if ((home | other | to) == 0 || (kind & 4) != 0) continue;
          if (bad) l.Bad.Add(home);
          if ((kind & 2) != 0) { if (!l.Own.ContainsKey(home)) l.Own[home] = new(); l.Own[home].Add((to, parts)); continue; }
          bool moved = (kind & 1) != 0;
          if (back.Remove(home, out var h)) { home = h; if (moved && home == other) { l.Base.Remove(home); continue; } }
          l.Base[home] = moved ? (other, true) : (to, false); if (moved) back[other] = home;
        }
        at = BitConverter.ToInt64(x, 40);
      }
      all.Add(l);
    }
    return all;
  }
  static long Find(List<Lay> chain, long at, ref bool bad) {
    foreach (var l in chain) {
      bad |= l.Bad.Contains(at);
      if (l.Base.TryGetValue(at, out var b)) { at = b.at; if (!b.moved) break; }
    }
    return at;
  }
  // Bytes of the volume as they were in the first copy of the chain. "Live"
  // copies were made after the others were deleted, so they may also have
  // kept what was in the space of those.
  static byte[] See(FileStream f, long start, List<Lay> chain, List<Lay> live, long at, int n, ref bool bad) {
    var o = new byte[n];
    for (int done = 0; done < n;) {
      long home = (at + done) / 16384 * 16384; int skip = (int)(at + done - home), len = Math.Min(16384 - skip, n - done);
      long p = Find(live, Find(chain, home, ref bad), ref bad);
      f.Position = start + p + skip; f.ReadExactly(o, done, len);
      if (chain[0].Own.TryGetValue(home, out var own)) foreach (var (to, parts) in own) for (int i = 0; i < 32; i++) {
        int lo = Math.Max(i * 512, skip), hi = Math.Min(i * 512 + 512, skip + len);
        if ((parts >> i & 1) != 0 && lo < hi) { f.Position = start + Find(live, to, ref bad) + lo; f.ReadExactly(o, done + lo - skip, hi - lo); }
      }
      done += len;
    }
    return o;
  }
  static Rec Parse(byte[] raw) {
    if (raw[0] != 'F' || raw[1] != 'I' || raw[2] != 'L' || raw[3] != 'E') return null;
    var b = (byte[])raw.Clone(); int u = BitConverter.ToUInt16(b, 4);
    if (BitConverter.ToUInt16(b, 6) != 3 || u > 500) return null;
    for (int i = 1; i < 3; i++) { if (b[i * 512 - 2] != b[u] || b[i * 512 - 1] != b[u + 1]) return null; b[i * 512 - 2] = b[u + 2 * i]; b[i * 512 - 1] = b[u + 2 * i + 1]; }
    int flags = BitConverter.ToUInt16(b, 22); if ((flags & 1) == 0 || BitConverter.ToInt64(b, 32) != 0) return null;
    var r = new Rec { Raw = raw, Dir = (flags & 2) != 0 };
    for (int a = BitConverter.ToUInt16(b, 20); a + 24 <= 1024;) {
      uint kind = BitConverter.ToUInt32(b, a); int len = BitConverter.ToInt32(b, a + 4); if (kind == 0xFFFFFFFF || len < 24 || len > 1024 - a) break;
      if (kind == 0x30) { int c = a + BitConverter.ToUInt16(b, a + 20); if (b[c + 65] != 2) { r.Parent = BitConverter.ToInt64(b, c) & 0xFFFFFFFFFFFF; r.Name = System.Text.Encoding.Unicode.GetString(b, c + 66, b[c + 64] * 2); } }
      if (kind == 0x80 && b[a + 9] == 0) {
        r.Data = b.AsSpan(a, len).ToArray();
        if (b[a + 8] == 0) { r.Size = BitConverter.ToUInt32(b, a + 16); r.Inside = b.AsSpan(a + BitConverter.ToUInt16(b, a + 20), (int)r.Size).ToArray(); }
        else {
          r.Size = BitConverter.ToInt64(b, a + 48); long lcn = 0;
          for (int p = a + BitConverter.ToUInt16(b, a + 32); p < a + len && b[p] != 0;) {
            int n = b[p] & 15, m = b[p] >> 4; long count = 0, off = 0; p++;
            for (int i = 0; i < n; i++) count |= (long)b[p++] << 8 * i;
            for (int i = 0; i < m; i++) off |= (long)b[p++] << 8 * i;
            if (m > 0 && m < 8 && (b[p - 1] & 128) != 0) off -= 1L << 8 * m;
            lcn += off; r.Runs.Add((lcn * 4096, count * 4096));
          }
        }
      }
      a += len;
    }
    return r.Name == null ? null : r;
  }
  static string Sign(Rec r) => r.Name + " " + Convert.ToHexString(SHA256.HashData(r.Data));
  // Which files of a deleted copy can still come back, worked out from the
  // image taken right after the deletion and the damage done since. "Right"
  // counts the files that this reads correctly from the undamaged image.
  public static Fate Judge(string before, string now, long start, int copy, Hashtable want) {
    using var f = File.OpenRead(before); using var g = File.OpenRead(now);
    var old = Lays(f, g, start); var live = Lays(g, null, start); live.RemoveAll(l => old.Exists(o => o.Head == l.Head));
    var none = new List<Lay>(); Fate best = null; HashSet<string> seen = null, any = null; int lone = 0;
    if (old.Count != 2) throw new Exception($"{old.Count} lists");
    foreach (var pair in new[] { new List<Lay> { old[0], old[1] }, new List<Lay> { old[1], old[0] } }) {
      var chain = copy == 0 ? pair : new List<Lay> { pair[1] }; var fate = new Fate { NoList = chain[0].Gone }; bool x = false; lone = 0;
      var boot = See(f, start, chain, none, 0, 512, ref x); var recs = new Dictionary<long, (Rec r, bool same)>(); long no = 0;
      var self = Parse(See(f, start, chain, none, BitConverter.ToInt64(boot, 48) * 4096, 1024, ref x)); if (self == null) continue;
      foreach (var (at, len) in self.Runs) for (long p = 0; p < len; p += 1024, no++) {
        bool bad = false; var raw = See(f, start, chain, none, at + p, 1024, ref x); var r = Parse(raw); if (r == null) continue;
        recs[no] = (r, See(g, start, chain, live, at + p, 1024, ref bad).AsSpan().SequenceEqual(raw) && !bad);
      }
      foreach (var (r, same) in recs.Values) {
        if (r.Dir || r.Data == null) continue;
        var path = r.Name; bool listed = same; long up = r.Parent; int deep = 0;
        for (; up != 5 && deep < 20 && recs.TryGetValue(up, out var d); deep++) { path = d.r.Name + "\\" + path; listed &= d.same; up = d.r.Parent; }
        if (up != 5 || !want.ContainsKey(path)) continue;
        bool whole = true; using var sha = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        if (r.Inside != null) { sha.AppendData(r.Inside); whole = same; }
        long left = r.Size;
        foreach (var (at, len) in r.Runs) for (long p = 0; p < len && left > 0; p += 65536) {
          int n = (int)Math.Min(Math.Min(65536, len - p), left); bool bad = false;
          var a = See(f, start, chain, none, at + p, n, ref x); sha.AppendData(a); left -= n;
          if (whole) whole = See(g, start, chain, live, at + p, n, ref bad).AsSpan().SequenceEqual(a) && !bad;
        }
        if (Convert.ToHexString(sha.GetHashAndReset()) == want[path].ToString()) fate.Right++;
        if (listed) (whole ? fate.Whole : fate.Hurt).Add(path);
        else {
          fate.Gone.Add(path);
          // Is there another record of it anywhere on the disk, and are its contents still there?
          seen ??= Records(g, start, Orphans(old, live)); any ??= Records(g, start, new());
          if (whole || r.Inside != null) { if (seen.Contains(Sign(r))) fate.Missed.Add(path); else if (any.Contains(Sign(r))) lone++; }
        }
      }
      int held = 0; foreach (var l in pair) foreach (var b in l.Base.Values) if (!b.moved && live.Exists(v => v.Base.ContainsKey(b.at))) held++;
      fate.Note = $"{fate.Whole.Count} can come back whole, {fate.Hurt.Count} are damaged, {fate.Gone.Count} have lost their record or folder, {fate.Missed.Count} of these have another record and {lone} only one that nothing dates; {pair[0].Bad.Count + pair[1].Bad.Count} list entries lost, {held} old blocks also kept by a live copy; {fate.Right} read right before the damage";
      if (best == null || fate.Right > best.Right) best = fate;
    }
    return best;
  }
  // Blocks that the old copies kept, but whose list entries are lost. Nothing
  // says any more what day they are from, so a record that is only in these
  // cannot be used. A live copy may have kept such a block once more.
  static HashSet<long> Orphans(List<Lay> old, List<Lay> live) {
    var all = new HashSet<long>();
    foreach (var l in old) foreach (var home in l.Bad) {
      if (l.Base.TryGetValue(home, out var b) && !b.moved) all.Add(b.at);
      if (l.Own.TryGetValue(home, out var own)) foreach (var o in own) all.Add(o.at);
    }
    foreach (var l in live) foreach (var (home, b) in l.Base) if (!b.moved && all.Contains(home)) all.Add(b.at);
    return all;
  }
  static HashSet<string> Records(FileStream g, long start, HashSet<long> skip) {
    var all = new HashSet<string>(); var b = new byte[1 << 20]; int n; long pos = 0; g.Position = 0;
    for (; (n = g.ReadAtLeast(b, b.Length, false)) > 0; pos += n) for (int i = 0; i + 1024 <= n; i += 512) {
      if (b[i] != 'F' || b[i + 1] != 'I' || b[i + 2] != 'L' || skip.Contains((pos + i - start) / 16384 * 16384)) continue;
      Rec r = null; try { r = Parse(b.AsSpan(i, 1024).ToArray()); } catch (Exception e) when (e is ArgumentException or IndexOutOfRangeException) { }
      if (r?.Data != null) all.Add(Sign(r));
    }
    return all;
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
New-Data V:\guard.bin (16384 * 100)
$states = @(); $states += Get-State V:\
New-Shadow
$f = [IO.File]::OpenWrite('V:\ledger.db'); foreach ($i in 1..40) { $f.Position = $i * 700000; $b = [byte[]]::new(5000); $rng.NextBytes($b); $f.Write($b, 0, 5000) }; $f.Close()
Remove-Item V:\Docs\Work\*7.docx; foreach ($i in 1..30) { New-Data "V:\Docs\Work\new $i.docx" 40000 }; Rename-Item V:\Photos\img3.jpg beach.jpg
Write-VolumeCache V; $states += Get-State V:\
New-Shadow
# Every file but three is encrypted and renamed, then the copies are deleted.
Invoke-Encryption (Get-ChildItem V:\ -Recurse -File | Where-Object Name -notin 'img1.jpg', 'img2.jpg', 'guard.bin')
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

# What still can come back is worked out apart from the program, from the image
# before the damage. Those files must come out right, the damaged ones must be
# named, and what has lost its file record must at least be spoken of.
function Get-Fate($k) { [Place]::Judge("$work\before.vhd", $v, 65536, $k, $states[$k]) }
function Test-Damaged($what, $k, $list) {
  $n = Get-Number $list $script:ids[$k]; $want = $states[$k]
  $fate = Get-Fate $k; "$what copy $($k + 1): $($fate.Note)"
  Test-That "$what copy $($k + 1): this check reads all $($want.Count) files before the damage" ($fate.Right -eq $want.Count)
  if ($fate.NoList) {
    # Without its list nothing tells where a kept block belongs, or to which
    # copy. File records may still lie around in such blocks, but there is no
    # telling when they were true, so they do not count as missed. The copy
    # must not be shown, and the program must say that there may be more.
    Test-That "$what copy $($k + 1): its list is gone, so it is not shown" ($n -eq 0)
    Test-That "$what copy $($k + 1): the list says there may have been more" (($list -join ' ') -match 'cannot be found, so there may have been more')
    return
  }
  $r = Get-Copy $n $want "$work\$what$k"; $named = $r.failed + $r.unsure
  "good $($r.good), right $($r.right.Count), not certain $($r.unsure.Count), failed $($r.failed.Count), absent $($r.absent)"
  Test-That "$what copy $($k + 1): nothing wrong passed off as good" ($r.wrong.Count -eq 0); $r.wrong | Select-Object -First 6
  $bad = @($fate.Whole | Where-Object { $r.right -notcontains $_ })
  Test-That "$what copy $($k + 1): all $($fate.Whole.Count) files that can come back are right" ($bad.Count -eq 0); $bad | Select-Object -First 6
  $bad = @($fate.Hurt | Where-Object { $named -notcontains $_ })
  Test-That "$what copy $($k + 1): all $($fate.Hurt.Count) damaged files are named" ($bad.Count -eq 0); $bad | Select-Object -First 6
  $bad = @($fate.Missed | Where-Object { $r.right -notcontains $_ })
  if (@($list | Where-Object { $_ -match "^\s*$n\s+at an unknown time" }).Count) {
    # A record from later on counts only if it is older than the copy. With the
    # copy's date lost that cannot be told, so leaving the file out is right.
    Test-That "$what copy $($k + 1): its date is lost, so records from later on are not trusted" ($bad.Count -eq $fate.Missed.Count -and $r.told)
  } else {
    Test-That "$what copy $($k + 1): no file record elsewhere was missed" ($bad.Count -eq 0); $bad | Select-Object -First 6
  }
  $bad = @($fate.Gone | Where-Object { $r.right -contains $_ -and $r.unsure -notcontains $_ })
  Test-That "$what copy $($k + 1): files with a record from a later copy are marked as not certain" ($bad.Count -eq 0); $bad | Select-Object -First 6
  Test-That "$what copy $($k + 1): files that are missing are spoken of" ($r.absent -eq 0 -or $r.told)
  if ($what -eq 'mild') { Test-That "mild copy $($k + 1): most files survive and some are damaged" ($fate.Whole.Count -gt 100 -and $fate.Hurt -contains 'Photos\img1.jpg' -and $fate.Hurt -contains 'Photos\img2.jpg' -and $fate.Hurt.Count -gt 2) }
}
# Two more files are encrypted in place after the copies are gone.
function Invoke-InPlace { foreach ($i in 1, 2) { $f = [IO.File]::OpenWrite("V:\Photos\img$i.jpg"); $b = [byte[]]::new($f.Length); $rng.NextBytes($b); $f.Write($b, 0, $b.Length); $f.Close() } }
$places = [Place]::Kept($v, 65536); Copy-Item $v "$work\before.vhd"

# Mild damage: parts of a file that was there all along land on some of the
# blocks the copies had kept, but not on file records. Nothing new is written.
$image = $v; $v = "$work\mild.vhd"; Copy-Item $image $v
Mount-Test; Invoke-InPlace; Write-VolumeCache V
$some = @($places | Select-Object -First 100); $moved = [Place]::Put('V:\guard.bin', '\\.\V:', $some)
Test-That "mild: $moved of $($some.Count) blocks taken" ($moved -gt 10)
Dismount-Test
$list = & $bin snapshots $v 2>$null; $list
foreach ($k in 0, 1) { Test-Damaged 'mild' $k $list }
Remove-Item $v; $v = $image

# Heavy damage: new files are written too, and they also land on file records.
Mount-Test; Invoke-InPlace
New-Data V:\filler.bin (16384 * $places.Count); Write-VolumeCache V
$moved = [Place]::Put('V:\filler.bin', '\\.\V:', $places)
Test-That "heavy: $moved of $($places.Count) blocks taken" ($moved -gt 10)
Write-VolumeCache V; $states += Get-State V:\
# A new copy after that is a live one and comes first in the list.
New-Shadow
Remove-Item V:\filler.bin; Invoke-Encryption (Get-ChildItem V:\Docs\Work -File | Select-Object -First 20)
Dismount-Test
$list = & $bin snapshots $v 2>$null; $list
# New files land where Windows likes, and may take the whole list of a copy.
$found = @(0, 1 | Where-Object { -not (Get-Fate $_).NoList }).Count; "$found of 2 deleted copies still have a list"
Test-That 'live copy first, then the deleted ones' (($list -join ' ') -match "$($found + 1) shadow copies, $found of them deleted" -and $list[0] -notmatch 'DELETED')
$left = [regex]::Matches(($list -join ' '), 'DELETED, (\d+)% left') | ForEach-Object { [int]$_.Groups[1].Value }
Test-That 'the damage is reported' ($found -eq 0 -or @($left).Count -eq $found -and ($left | Measure-Object -Maximum).Maximum -lt 99 -and ($list -join ' ') -match 'was overwritten')
$want = $states[2]; $r = Get-Copy 1 $want "$work\b1"
Test-That "live copy: all $($want.Count) files as they were" ($r.good -eq $want.Count)
foreach ($k in 0, 1) { Test-Damaged 'heavy' $k $list }
exit $script:fail
