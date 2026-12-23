# Shadow copies deleted by Windows, as ransomware does it, found again on the
# virtual disk. First look: what does Windows leave behind?
$ErrorActionPreference = 'Stop'
$work = Join-Path $env:RUNNER_TEMP 'vssdel'; New-Item -ItemType Directory -Force $work | Out-Null
$rng = [Random]::new(11)
function New-Data($path, $size) { $b = [byte[]]::new($size); $rng.NextBytes($b); [IO.File]::WriteAllBytes($path, $b) }
function Invoke-DiskPart($lines) { $lines | Set-Content "$work\d.txt"; diskpart /s "$work\d.txt" | Out-Null; if ($LASTEXITCODE) { throw "diskpart: $lines" }; Start-Sleep 3 }
Add-Type -TypeDefinition @'
using System; using System.IO; using System.Text;
public static class Probe {
  static string Hex(byte[] b, int o, int n) { var s = new StringBuilder(); for (int i = 0; i < n; i++) { if (i % 32 == 0) s.Append("\n      " + i.ToString("x3") + ": "); s.Append(b[o + i].ToString("x2")); if (i % 8 == 7) s.Append(' '); } return s.ToString(); }
  static bool Zero(byte[] b, int o, int n) { for (int i = 0; i < n; i++) if (b[o + i] != 0) return false; return true; }
  public static void Run(string p, string what) {
    Console.WriteLine("==== " + what);
    using (var f = File.OpenRead(p)) {
      long start = -1; var h = new byte[16384];
      foreach (long s in new long[] { 65536, 1048576 }) { f.Position = s; f.Read(h, 0, 512); if (Encoding.ASCII.GetString(h, 3, 4) == "NTFS") start = s; }
      Console.WriteLine("volume at " + start);
      f.Position = start + 0x1e00; f.Read(h, 0, 512); Console.WriteLine("volume header" + Hex(h, 0, 128));
      var id = new byte[] { 0x6B, 0x87, 0x08, 0x38, 0x76, 0xC1, 0x48, 0x4E };
      var pat = Encoding.Unicode.GetBytes("{3808876"); var svi = Encoding.Unicode.GetBytes("System Volume");
      var b = new byte[16384]; int[] shown = new int[16];
      for (long at = 0; start + at + 16384 <= f.Length; at += 16384) {
        f.Position = start + at; f.Read(b, 0, 16384);
        if (b.AsSpan(0, 8).SequenceEqual(id)) {
          uint kind = BitConverter.ToUInt32(b, 20);
          int step = kind == 2 ? 128 : kind == 3 ? 32 : kind == 5 ? 24 : 16384; int used = 0, last = -1;
          for (int i = 128; i + step <= 16384; i += step) if (!Zero(b, i, step)) { used++; last = (i - 128) / step; }
          Console.WriteLine($"  at {at:x} ver {BitConverter.ToUInt32(b, 16)} kind {kind} rel {BitConverter.ToInt64(b, 24):x} cur {BitConverter.ToInt64(b, 32):x} next {BitConverter.ToInt64(b, 40):x} info {BitConverter.ToInt64(b, 48):x} used {used} last {last}");
          if (kind < 16 && shown[kind]++ < 4) Console.WriteLine(Hex(b, 0, kind == 2 ? 1024 : kind == 6 ? 192 : 512));
        }
        if (b[0] == 'F' && b[1] == 'I' && b[2] == 'L' && b[3] == 'E') for (int r = 0; r < 16384; r += 1024) {
          var rec = b.AsSpan(r, 1024);
          if (rec[0] == 'F' && (rec.IndexOf(pat) >= 0 || rec.IndexOf(svi) >= 0)) Console.WriteLine($"  file record at {at + r:x} no {BitConverter.ToUInt32(b, r + 44)} lsn {BitConverter.ToInt64(b, r + 8):x} seq {BitConverter.ToUInt16(b, r + 16)} flags {BitConverter.ToUInt16(b, r + 22)}" + Hex(b, r, 640));
        }
      }
    }
  }
}
'@
$v = "$work\v.vhd"
Invoke-DiskPart "create vdisk file=$v maximum=1500 type=fixed", "select vdisk file=$v", 'attach vdisk', 'create partition primary', 'format fs=ntfs quick label=DWDEL', 'assign letter=V'
foreach ($i in 1..60) { New-Data "V:\letter $i.docx" (3000 + $i * 500) }
New-Data V:\ledger.db 20000000
vssadmin create shadow /for=V: | Select-String 'Successfully|Error|ID'
foreach ($i in 1..60) { New-Data "V:\letter $i.docx" (3000 + $i * 500) }
Write-VolumeCache V
vssadmin create shadow /for=V: | Select-String 'Successfully|Error|ID'
New-Data V:\ledger.db 20000000
Write-VolumeCache V
Invoke-DiskPart "select vdisk file=$v", 'detach vdisk'
[Probe]::Run($v, 'two copies')
Invoke-DiskPart "select vdisk file=$v", 'attach vdisk'
Get-Date -Format o
vssadmin delete shadows /for=V: /all /quiet
Write-VolumeCache V
Invoke-DiskPart "select vdisk file=$v", 'detach vdisk'
[Probe]::Run($v, 'both deleted')
