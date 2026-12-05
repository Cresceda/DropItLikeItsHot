// The launcher: one window for everything a player sets before the title starts.
//
//  - asks once for the folder of the player's own copy of the title (a folder is enough: the
//    executable in it is found);
//  - settings: resolution and console profile, DLSS, frame generation, display mode, the card's
//    memory limit, texture loading, frame-rate target, priority, log, further switches;
//  - before the title starts, behind a loading screen: the title's shaders are translated (once
//    per build of the layer and set of switches) and the pipelines earlier runs asked for are
//    compiled, with the very switches of the run;
//  - starts the title, makes its window what "Display" says, and stays in the background
//    (with a layer that reports F1, F1 opens these settings while playing; DILIH's layer instead
//    has its own in-game menu on F1, which writes its changes into launcher.ini);
//  - makes a desktop shortcut on the first start.
//
// It only starts dilih.exe (beside it) with environment switches; nothing of the title is in
// it. Settings: %LOCALAPPDATA%\dilih\launcher.ini. Logs: %LOCALAPPDATA%\dilih\logs.
//
// DILIH port: the base switches are the repository launcher's own (scripts\dilih.ps1
// -PrintEnv, beside this program or up to two folders up); the Display, VRAM limit and keyboard
// Controls choices are left out (DILIH's layer does not read them), and so is the Windows 10
// Direct3D 12 runtime download (DILIH's layer does not load it).
//
// Built by scripts\build-launcher.ps1 with the C# compiler of the .NET Framework that every
// Windows 10/11 has (C# 5: no newer syntax here).
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.IO;
using System.Globalization;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Windows.Forms;
using Microsoft.Win32;

[assembly: AssemblyTitle("DILIH launcher")]
[assembly: AssemblyProduct("DILIH")]
[assembly: AssemblyDescription("Settings and start for the DILIH layer")]
[assembly: AssemblyCompany("DILIH")]
[assembly: AssemblyCopyright("GPL-3.0-or-later")]
[assembly: AssemblyVersion("0.8.2.0")]
[assembly: AssemblyFileVersion("0.8.2.0")]

namespace Dilih
{
    // The launcher reads no keys, changes no other program's window and starts no system tools: the
    // game's own window tells it of F1 and F2 (DILIH_LAUNCHER_KEYS) and takes its display mode itself
    // (DILIH_DISPLAY). Those things, done from outside the game, made antivirus programs flag it.
    static class Native
    {
        [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
        [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
        [DllImport("dxgi.dll")] public static extern int CreateDXGIFactory1([In] ref Guid iid, out IDxgiFactory1 factory);
    }

    // (#127) The card's DirectX Raytracing tier, for the Ray tracing choice's Auto: a D3D12 device on the
    // default adapter asked for D3D12_FEATURE_D3D12_OPTIONS5 (27), whose third dword is the tier
    // (0 none, 10 tier 1.0, 11 tier 1.1: inline ray queries, what the native passes use). Asked once.
    static class Dxr
    {
        [DllImport("d3d12.dll")] static extern int D3D12CreateDevice(IntPtr adapter, int minimumFeatureLevel, [In] ref Guid riid, out IntPtr device);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int CheckFeatureSupport(IntPtr self, int feature, IntPtr data, int size);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate uint Release(IntPtr self);
        static int tier = -1;
        // Mesh shaders on that device (D3D12_FEATURE_D3D12_OPTIONS7, 32, whose first dword is the mesh shader
        // tier, 0: none): 1 yes, 0 no, -1 not known (no device). The layer draws the title's mesh draws through
        // its mesh fallback on a card without them (DILIH_MESH_FALLBACK).
        static int mesh = -1;

        public static int Tier()
        {
            if (tier >= 0) return tier;
            tier = 0;
            try
            {
                Guid iid = new Guid("189819f1-1db6-4b57-be54-1821339b85f7"); // ID3D12Device
                IntPtr device;
                // D3D_FEATURE_LEVEL_11_0.
                if (D3D12CreateDevice(IntPtr.Zero, 0xb000, ref iid, out device) < 0 || device == IntPtr.Zero) return tier;
                IntPtr table = Marshal.ReadIntPtr(device);
                // ID3D12Device's slots: IUnknown 0-2, ID3D12Object 3-6, GetNodeCount 7 ... CheckFeatureSupport 13.
                CheckFeatureSupport check = (CheckFeatureSupport)Marshal.GetDelegateForFunctionPointer(Marshal.ReadIntPtr(table, 13 * IntPtr.Size), typeof(CheckFeatureSupport));
                IntPtr data = Marshal.AllocHGlobal(12);
                for (int k = 0; k < 12; k += 4) Marshal.WriteInt32(data, k, 0);
                if (check(device, 27, data, 12) >= 0) tier = Marshal.ReadInt32(data, 8);
                for (int k = 0; k < 8; k += 4) Marshal.WriteInt32(data, k, 0);
                mesh = check(device, 32, data, 8) >= 0 && Marshal.ReadInt32(data, 0) != 0 ? 1 : 0;
                Marshal.FreeHGlobal(data);
                Release release = (Release)Marshal.GetDelegateForFunctionPointer(Marshal.ReadIntPtr(table, 2 * IntPtr.Size), typeof(Release));
                release(device);
            }
            catch (Exception) { tier = 0; }
            return tier;
        }

        /// DILIH_PRETEND_GPU=pascal (Card.Detect): this card taken for a GeForce GTX 1080 Ti, as the layer takes it.
        public static bool Pretend;

        /// DirectX Raytracing tier 1.1 or higher on this card: what native ray tracing and legacy DXR need. (A GeForce
        /// GTX may report it through the driver's emulation: Card.EmulatedRt.)
        public static bool Native() { return !Pretend && Tier() >= 11; }

        /// The card is known to have no mesh shaders (GTX 10 series, GTX 16 series on old drivers, RX 5000, Vega).
        public static bool NoMeshShaders() { Tier(); return Pretend || mesh == 0; }
    }

    // DXGI's list of graphics adapters (only the calls the card choice makes; the others hold their
    // places in the interfaces' tables).
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct DxgiAdapterDesc1
    {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Description;
        public uint VendorId, DeviceId, SubSysId, Revision;
        public UIntPtr DedicatedVideoMemory, DedicatedSystemMemory, SharedSystemMemory;
        public uint LuidLow;
        public int LuidHigh;
        public uint Flags;
    }

    [ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("29038f61-3839-4626-91fd-086879011a05")]
    interface IDxgiAdapter1
    {
        void SetPrivateData(); void SetPrivateDataInterface(); void GetPrivateData(); void GetParent();
        void EnumOutputs(); void GetDesc(); void CheckInterfaceSupport();
        [PreserveSig] int GetDesc1(out DxgiAdapterDesc1 desc);
    }

    [ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("770aae78-f26f-4dba-a829-253c83d1b387")]
    interface IDxgiFactory1
    {
        void SetPrivateData(); void SetPrivateDataInterface(); void GetPrivateData(); void GetParent();
        void EnumAdapters(); void MakeWindowAssociation(); void GetWindowAssociation(); void CreateSwapChain(); void CreateSoftwareAdapter();
        [PreserveSig] int EnumAdapters1(uint index, out IDxgiAdapter1 adapter);
    }

    [ComImport, Guid("00021401-0000-0000-C000-000000000046")] class ShellLinkObject { }

    [ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("000214F9-0000-0000-C000-000000000046")]
    interface IShellLinkW
    {
        void GetPath([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder file, int max, IntPtr data, uint flags);
        void GetIDList(out IntPtr list);
        void SetIDList(IntPtr list);
        void GetDescription([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder name, int max);
        void SetDescription([MarshalAs(UnmanagedType.LPWStr)] string name);
        void GetWorkingDirectory([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder dir, int max);
        void SetWorkingDirectory([MarshalAs(UnmanagedType.LPWStr)] string dir);
        void GetArguments([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder args, int max);
        void SetArguments([MarshalAs(UnmanagedType.LPWStr)] string args);
        void GetHotkey(out short key);
        void SetHotkey(short key);
        void GetShowCmd(out int cmd);
        void SetShowCmd(int cmd);
        void GetIconLocation([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder path, int max, out int index);
        void SetIconLocation([MarshalAs(UnmanagedType.LPWStr)] string path, int index);
        void SetRelativePath([MarshalAs(UnmanagedType.LPWStr)] string path, uint reserved);
        void Resolve(IntPtr window, uint flags);
        void SetPath([MarshalAs(UnmanagedType.LPWStr)] string file);
    }

    // launcher.ini: key=value lines; in a value a line break is written as \n, a backslash as two.
    class Store
    {
        // (DILIH_LAUNCHER_DIR: another folder, for a check that must not touch the player's settings.)
        public static readonly string Dir = Environment.GetEnvironmentVariable("DILIH_LAUNCHER_DIR")
            ?? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "dilih");
        public static readonly string LogDir = Path.Combine(Dir, "logs");
        readonly Dictionary<string, string> values = new Dictionary<string, string>();
        // The keys this launcher set since it last read or wrote the file, and the file's time then. When another
        // program wrote the file meanwhile (a package's Apply-<card>-Settings.cmd run while the launcher is open),
        // Save reads it again and puts only these keys over it, so what the other program wrote stays (before,
        // the launcher's copy, read at its start, replaced it when the window closed).
        readonly Dictionary<string, bool> changed = new Dictionary<string, bool>();
        DateTime written = DateTime.MinValue;
        static string File_ { get { return Path.Combine(Dir, "launcher.ini"); } }

        public static Store Load()
        {
            Store s = new Store();
            s.written = WriteTime();
            Read(s.values);
            return s;
        }

        // The file's last write (MinValue: no file).
        static DateTime WriteTime()
        {
            try { return File.Exists(File_) ? File.GetLastWriteTimeUtc(File_) : DateTime.MinValue; }
            catch (Exception) { return DateTime.MinValue; }
        }

        // The file's keys into `into`; false when it could not be read.
        static bool Read(Dictionary<string, string> into)
        {
            try
            {
                foreach (string line in File.ReadAllLines(File_, Encoding.UTF8))
                {
                    int eq = line.IndexOf('=');
                    if (eq > 0) into[line.Substring(0, eq)] = Unescape(line.Substring(eq + 1));
                }
                return true;
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
            return false;
        }

        // \\ is a backslash, \n a line break (a path may hold "\n" itself).
        static string Unescape(string v)
        {
            StringBuilder b = new StringBuilder(v.Length);
            for (int i = 0; i < v.Length; i++)
            {
                if (v[i] == '\\' && i + 1 < v.Length) { i++; b.Append(v[i] == 'n' ? '\n' : v[i]); }
                else b.Append(v[i]);
            }
            return b.ToString();
        }

        // Reads the file again if another program wrote it since (the game's own F1 menu, while it ran); keys set
        // here and not saved yet stay.
        public void Reload()
        {
            DateTime now = WriteTime();
            Dictionary<string, string> disk = new Dictionary<string, string>();
            if (now == written || now == DateTime.MinValue || !Read(disk)) return;
            foreach (string key in changed.Keys) disk[key] = values[key];
            values.Clear();
            foreach (KeyValuePair<string, string> p in disk) values[p.Key] = p.Value;
            written = now;
        }

        public string Get(string key, string otherwise)
        {
            string v;
            return values.TryGetValue(key, out v) ? v : otherwise;
        }

        public bool Has(string key) { return values.ContainsKey(key); }

        public void Set(string key, string value)
        {
            value = value ?? "";
            string was;
            if (values.TryGetValue(key, out was) && was == value) return;
            values[key] = value;
            changed[key] = true;
        }

        public void Save()
        {
            try
            {
                Directory.CreateDirectory(Dir);
                Dictionary<string, string> disk = new Dictionary<string, string>();
                DateTime now = WriteTime();
                if (now != written && now != DateTime.MinValue && Read(disk))
                {
                    foreach (string key in changed.Keys) disk[key] = values[key];
                    values.Clear();
                    foreach (KeyValuePair<string, string> p in disk) values[p.Key] = p.Value;
                }
                List<string> lines = new List<string>();
                foreach (KeyValuePair<string, string> p in values) lines.Add(p.Key + "=" + p.Value.Replace("\r", "").Replace("\\", "\\\\").Replace("\n", "\\n"));
                lines.Sort(StringComparer.Ordinal);
                File.WriteAllLines(File_, lines.ToArray(), new UTF8Encoding(false));
                written = WriteTime();
                changed.Clear();
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
    }

    // Whether Windows can give programs the memory the game needs: RAM and page file together (the
    // commit limit). While the game runs the test PC commits about 48 GB in all (31 GB of RAM, the rest
    // in its page file); past the limit allocations fail and the title stops ("Failed to allocate ...").
    // A page file whose size Windows manages grows as needed: no warning then.
    // Windows 10's own Direct3D 12 refuses the root signatures every translated shader uses (descriptor
    // heaps indexed directly); dilih.exe then loads Microsoft's newer runtime (the D3D12 Agility SDK)
    // from a D3D12 folder beside it (apps\dilih\src\agility.rs). `dilih get-d3d12` fetches it.
    static class D3d12Check
    {
        static bool Windows10()
        {
            try
            {
                using (RegistryKey k = Registry.LocalMachine.OpenSubKey(@"SOFTWARE\Microsoft\Windows NT\CurrentVersion"))
                {
                    int build;
                    return k != null && int.TryParse(Convert.ToString(k.GetValue("CurrentBuildNumber", "")), out build) && build < 22000;
                }
            }
            catch (Exception) { return false; }
        }

        // Always false in DILIH: its layer does not load a D3D12 folder beside dilih.exe, so
        // nothing is fetched.
        public static bool Missing(string here)
        {
            return here == null && Windows10();
        }

        public const string Question =
            "This is Windows 10. Its own Direct3D 12 refuses the root signatures the game's translated shaders need, and the game would stop at the start.\n\n" +
            "Microsoft's newer runtime (the D3D12 Agility SDK, D3D12Core.dll) takes them. Download it now from nuget.org (about 20 MB, once)?\n\n" +
            "It goes into the D3D12 folder beside dilih.exe and is kept only when Microsoft signed it. It is Microsoft's, under Microsoft's licence (saved beside it).";
    }

    static class MemoryCheck
    {
        [StructLayout(LayoutKind.Sequential)]
        class Status
        {
            public uint Length = 64;
            public uint Load;
            public ulong TotalPhys, AvailPhys, TotalPageFile, AvailPageFile, TotalVirtual, AvailVirtual, AvailExtended;
        }

        [DllImport("kernel32.dll")] static extern bool GlobalMemoryStatusEx([In, Out] Status s);

        // RAM and page file at least, in GB.
        const double Needed = 52;

        // The PC's RAM in GB (0: not known).
        public static double RamGb()
        {
            double test = Test("DILIH_TEST_RAM_GB");
            if (test >= 0) return test;
            Status s = new Status();
            return GlobalMemoryStatusEx(s) ? s.TotalPhys / 1073741824.0 : 0;
        }

        // Test switches: DILIH_TEST_RAM_GB (installed RAM), DILIH_TEST_FREE_RAM_GB (RAM free now),
        // DILIH_TEST_PAGEFILE_GB (how far the page file can grow) and DILIH_TEST_SYSTEM_FREE_GB (free space on
        // the system drive) make the launcher's notice and recommendations act as on a PC with those figures,
        // to check them without changing this PC (set in the environment before starting the launcher).
        // -1: not set.
        static double Test(string name)
        {
            double v;
            string t = Environment.GetEnvironmentVariable(name);
            return t != null && double.TryParse(t, NumberStyles.Float, CultureInfo.InvariantCulture, out v) && v >= 0 ? v : -1;
        }

        // Memory with ray tracing on. With RTX On the game commits about 30 GB (testers' logs, 2026-12-02); the test
        // PC (32 GB of RAM) used about 48 GB of RAM and page file together. These only warn: the ray tracing
        // recommendation stays the card's (a 2-3 fps collapse with RTX On was seen with 41 GB of RAM free too, so
        // it is not the RAM alone).
        // - RtRam: installed RAM under 30 GB (a 32 GB PC reports about 31.2): RT's ~30 GB cannot stay in RAM beside
        //   Windows, the game pages to disk (stutters, very low frame rates).
        // - RtCommit: RAM plus the most the page file can grow to under 64 GB: the 48 GB measured plus 16 GB for
        //   Windows, drivers and the programs left open (a browser alone takes several GB).
        // - RtFreeNow: under 20 GB of RAM free as the launcher looks: other programs hold what the game needs.
        // - SystemFree: under 20 GB free on the system drive, where Windows grows its page file (the packages'
        //   READ-ME asks for 20 GB): checked with ray tracing off too.
        const double RtRam = 30, RtCommit = 64, RtFreeNow = 20, SystemFree = 20;

        static string SystemDrive() { return Environment.GetEnvironmentVariable("SystemDrive") ?? "C:"; }

        // How far the page files can grow, in GB (-1: not known): a fixed size's maximum, or for a size Windows
        // manages, the system drive's free space on top of its present size, up to Windows' own cap (three times
        // the RAM or 4 GB, at most an eighth of the drive), as ManagedWarning reckons it.
        static double PageFileReachGb(Status s)
        {
            double test = Test("DILIH_TEST_PAGEFILE_GB");
            if (test >= 0) return test;
            double most = MostPageFileGb();
            if (most >= 0) return most;
            double ram = s.TotalPhys / 1073741824.0;
            double now = Math.Max(0, (s.TotalPageFile - s.TotalPhys) / 1073741824.0);
            double[] gb = DriveGb(SystemDrive());
            if (gb == null) return -1;
            return Math.Min(now + gb[0], Math.Min(Math.Max(3 * ram, 4), gb[1] / 8));
        }

        // Free space on the system drive in GB (-1: not known).
        static double SystemFreeGb()
        {
            double test = Test("DILIH_TEST_SYSTEM_FREE_GB");
            if (test >= 0) return test;
            double[] gb = DriveGb(SystemDrive());
            return gb == null ? -1 : gb[0];
        }

        // What may hurt with these settings on this PC, one sentence each (empty: nothing). `rayTracing`: RTX On.
        // Shown under the settings; it never stops a start (Play's own check, Warning, does that for a PC that
        // cannot give the game its memory at all).
        public static List<string> Notices(bool rayTracing)
        {
            List<string> said = new List<string>();
            Status s = new Status();
            if (rayTracing && GlobalMemoryStatusEx(s))
            {
                double ram = RamGb();
                double free = Test("DILIH_TEST_FREE_RAM_GB");
                if (free < 0) free = s.AvailPhys / 1073741824.0;
                double reach = PageFileReachGb(s);
                if (ram > 0 && ram < RtRam)
                    said.Add(string.Format("RTX On with {0:0} GB of RAM: with ray tracing the game commits about 30 GB, more than fits beside Windows, so it pages to disk (stutters, very low frame rates). RTX Off is much lighter.", Math.Ceiling(ram)));
                else if (free < RtFreeNow)
                    said.Add(string.Format("Only {0:0} GB of RAM is free now; RTX On needs about 30 GB. Close browsers and other large programs before playing.", free));
                if (ram > 0 && reach >= 0 && ram + reach < RtCommit)
                    said.Add(string.Format("RAM and page file together reach about {0:0} GB here; with RTX On the test PC used about 48 GB. Let Windows manage the page file size (Start, \"View advanced system settings\", Performance: Settings, Advanced, Virtual memory) or set its maximum to at least {1:0} MB.", ram + reach, Math.Ceiling(RtCommit - ram) * 1024));
            }
            double drive = SystemFreeGb();
            if (drive >= 0 && drive < SystemFree)
                said.Add(string.Format("Only {0:0} GB free on {1}: keep at least {2:0} GB free there for Windows' page file, or the game can stop with \"Failed to allocate\".", drive, SystemDrive(), SystemFree));
            return said;
        }

        // Null when there is enough, else the warning's text.
        public static string Warning()
        {
            Status s = new Status();
            if (!GlobalMemoryStatusEx(s)) return null;
            double ram = s.TotalPhys / 1073741824.0;
            double most = MostPageFileGb();
            if (most < 0) return ManagedWarning(s, ram);
            if (ram + most >= Needed) return null;
            string file = most == 0 ? "no page file" : string.Format("a page file of at most {0:0} GB", most);
            return string.Format(
                "Windows can give programs at most {0:0} GB of memory on this PC: {1:0} GB of RAM and {2}.\n\n" +
                "While the game runs, the test PC uses about 48 GB of it. When Windows runs out, the game stops, often with \"Failed to allocate\".\n\n" +
                "Fix: Start, type \"View advanced system settings\", then Performance: Settings, Advanced, Virtual memory: Change. Tick \"Automatically manage paging file size for all drives\" (or set a maximum of at least {3:0} MB), then restart Windows.\n\n" +
                "Play anyway?",
                ram + most, ram, file, Math.Ceiling(Needed - ram) * 1024);
        }

        // For a page file whose size Windows manages: null when it can grow far enough, else the
        // warning's text. Windows grows such a file only as far as the drive's free space and its own
        // cap (three times the RAM or 4 GB, at most an eighth of the drive) let it. Issue #9: a PC with
        // 32 GB of RAM stood at a limit of 35 GB, 3.3 GB of it left, when the title stopped with
        // "Failed to allocate upload buffer" as its world loaded.
        static string ManagedWarning(Status s, double ram)
        {
            // (The commit limit less the RAM: the page files' present size.)
            return ManagedWarning(PagingFiles(), ram, Math.Max(0, (s.TotalPageFile - s.TotalPhys) / 1073741824.0), DriveGb);
        }

        // A drive's free space and size in GB, null when they cannot be read.
        static double[] DriveGb(string drive)
        {
            try
            {
                DriveInfo info = new DriveInfo(drive);
                return new double[] { info.AvailableFreeSpace / 1073741824.0, info.TotalSize / 1073741824.0 };
            }
            catch (Exception) { return null; }
        }

        // ManagedWarning for the page file entries `files`, `ram` and `now` GB of RAM and page files,
        // and drives as `readDrive` reads them (free space, size).
        static string ManagedWarning(string[] files, double ram, double now, Func<string, double[]> readDrive)
        {
            if (files == null) return null;
            List<string> drives = new List<string>();
            foreach (string f in files)
            {
                string[] p = f.Trim().Split(new char[] { ' ' }, StringSplitOptions.RemoveEmptyEntries);
                if (p.Length == 0) continue;
                long min = 0, max = 0;
                bool managed = p[0].StartsWith("?") || p.Length < 3
                    || (long.TryParse(p[1], out min) && long.TryParse(p[2], out max) && min == 0 && max == 0);
                if (!managed) return null;                                  // fixed and managed together: not judged
                if (!p[0].StartsWith("?") && (p[0].Length < 2 || p[0][1] != ':')) return null;
                string drive = p[0].StartsWith("?") ? (Environment.GetEnvironmentVariable("SystemDrive") ?? "C:") : p[0].Substring(0, 2);
                if (!drives.Contains(drive.ToUpperInvariant())) drives.Add(drive.ToUpperInvariant());
            }
            if (drives.Count == 0) return null;
            double free = 0, cap = 0;
            foreach (string d in drives)
            {
                double[] gb = readDrive(d);
                if (gb == null) return null;
                free += gb[0];
                cap += Math.Min(Math.Max(3 * ram, 4), gb[1] / 8);
            }
            double reach = ram + Math.Min(now + free, cap);
            if (reach >= Needed) return null;
            string where = string.Join(", ", drives.ToArray());
            // (Space freed helps only while Windows' own cap is far enough off.)
            bool byDisk = now + free < cap && ram + cap >= Needed;
            return string.Format(
                "Windows manages the page file's size, but it can grow only so far: Windows can give programs at most about {0:0} GB of memory on this PC ({1:0} GB of RAM, a page file of {2:0} GB now on {3}, {4}).\n\n" +
                "While the game runs, the test PC uses about 48 GB of it. When Windows runs out, the game stops, often with \"Failed to allocate\".\n\n" +
                "Fix: {5}, then restart Windows.\n\n" +
                "Play anyway?",
                reach, ram, now, where,
                byDisk ? string.Format("{0:0} GB free there", free) : string.Format("Windows grows it to at most {0:0} GB there", cap),
                byDisk
                    ? string.Format("free at least {0:0} GB on {1}, or put the page file on a drive with more free space (Start, type \"View advanced system settings\", then Performance: Settings, Advanced, Virtual memory: Change)", Math.Ceiling(Needed - reach), where)
                    : string.Format("set a page file of a fixed size instead (Start, type \"View advanced system settings\", then Performance: Settings, Advanced, Virtual memory: Change; untick \"Automatically manage\", choose \"Custom size\" with a maximum of at least {0:0} MB)", Math.Ceiling(Needed - ram) * 1024));
        }

        // The registry's page file entries ("path min max" in MB), null when they cannot be read.
        static string[] PagingFiles()
        {
            try
            {
                using (RegistryKey k = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management"))
                {
                    return k == null ? null : k.GetValue("PagingFiles") as string[];
                }
            }
            catch (Exception) { return null; }
        }

        // The most the page files may grow to, in GB: -1 when Windows manages a size (it grows as
        // needed, ManagedWarning) or the setting cannot be read.
        static double MostPageFileGb()
        {
            string[] files = PagingFiles();
            if (files == null) return -1;
            double sum = 0;
            foreach (string f in files)
            {
                string[] p = f.Trim().Split(new char[] { ' ' }, StringSplitOptions.RemoveEmptyEntries);
                if (p.Length == 0) continue;
                if (p[0].StartsWith("?") || p.Length < 3) return -1;    // managed by Windows
                long min, max;
                if (!long.TryParse(p[1], out min) || !long.TryParse(p[2], out max)) return -1;
                if (min == 0 && max == 0) return -1;                    // "System managed size"
                sum += max / 1024.0;
            }
            return sum;                                                 // 0: no page file
        }
    }

    // The graphics card a run uses, by the layer's rule: the first hardware adapter whose name holds
    // DILIH_ADAPTER (a further switch or the environment), else the one with the most memory of its own.
    // The choice is DXGI's: the registry's figure for an integrated GPU can be larger than a graphics
    // card's (issue #14). The size is the registry's for the chosen card where it has one.
    class Card
    {
        public string Name = "";
        public double Gb;   // 0: not found
        public bool Nvidia { get { return Name.IndexOf("NVIDIA", StringComparison.OrdinalIgnoreCase) >= 0; } }
        // DLSS Multi Frame Generation (3x, 4x): GeForce RTX 50 cards.
        public bool Rtx50 { get { return Nvidia && System.Text.RegularExpressions.Regex.IsMatch(Name, @"RTX\s*50\d\d"); } }
        public bool Amd { get { return Name.IndexOf("AMD", StringComparison.OrdinalIgnoreCase) >= 0 || Name.IndexOf("Radeon", StringComparison.OrdinalIgnoreCase) >= 0; } }
        // An NVIDIA RTX card (tensor cores: DLSS; ray-tracing hardware).
        public bool Rtx { get { return Nvidia && Name.IndexOf("RTX", StringComparison.OrdinalIgnoreCase) >= 0; } }
        // An NVIDIA card without RTX (GeForce GTX 10 and 16 series, TITAN Xp): whatever ray tracing its driver reports is
        // an emulation on the shader cores (a few fps), and it has no DLSS.
        public bool EmulatedRt { get { return Nvidia && !Rtx; } }

        public static Card Detect()
        {
            string named = Environment.GetEnvironmentVariable("DILIH_ADAPTER") ?? "";
            string pretend = Environment.GetEnvironmentVariable("DILIH_PRETEND_GPU") ?? "";
            foreach (string raw in Store.Load().Get("extra", "").Split('\n'))
            {
                string line = raw.Trim();
                int eq = line.IndexOf('=');
                if (eq <= 0 || line.StartsWith("#")) continue;
                string key = line.Substring(0, eq).Trim().ToUpperInvariant();
                if (key == "DILIH_ADAPTER" || key == "ADAPTER") named = line.Substring(eq + 1).Trim();
                if (key == "DILIH_PRETEND_GPU" || key == "PRETEND_GPU") pretend = line.Substring(eq + 1).Trim();
            }
            named = named.Trim();
            // DILIH_PRETEND_GPU=pascal: the card as the layer then takes it, a GeForce GTX 1080 Ti of 11 GB (no mesh
            // shaders, no ray-tracing hardware, no DLSS): the launcher's defaults for such a card.
            if (pretend.Trim().Equals("pascal", StringComparison.OrdinalIgnoreCase))
            {
                Dxr.Pretend = true;
                return new Card { Name = "NVIDIA GeForce GTX 1080 Ti (DILIH_PRETEND_GPU=pascal)", Gb = 11 };
            }
            Card best = new Card();
            try
            {
                Guid iid = typeof(IDxgiFactory1).GUID;
                IDxgiFactory1 factory;
                if (Native.CreateDXGIFactory1(ref iid, out factory) == 0 && factory != null)
                {
                    long most = -1;
                    for (uint i = 0; i < 64; i++)
                    {
                        IDxgiAdapter1 a;
                        if (factory.EnumAdapters1(i, out a) != 0 || a == null) break;
                        DxgiAdapterDesc1 d;
                        int hr = a.GetDesc1(out d);
                        Marshal.ReleaseComObject(a);
                        if (hr != 0 || (d.Flags & 2) != 0) continue;   // 2: the software adapter
                        long own = (long)d.DedicatedVideoMemory.ToUInt64();
                        string name = (d.Description ?? "").Trim();
                        if (named.Length > 0 && name.IndexOf(named, StringComparison.OrdinalIgnoreCase) >= 0) { best.Name = name; best.Gb = own / 1073741824.0; break; }
                        if (own > most) { most = own; best.Name = name; best.Gb = own / 1073741824.0; }
                    }
                    Marshal.ReleaseComObject(factory);
                }
            }
            catch (Exception) { }
            if (best.Name.Length == 0) return FromRegistry(null);
            Card listed = FromRegistry(best.Name);
            if (listed.Gb > 0) best.Gb = listed.Gb;
            return best;
        }

        // The registry's cards: the one named (null: the one with the most memory).
        static Card FromRegistry(string only)
        {
            Card best = new Card();
            try
            {
                using (RegistryKey cls = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}"))
                {
                    if (cls == null) return best;
                    foreach (string sub in cls.GetSubKeyNames())
                    {
                        try
                        {
                            using (RegistryKey k = cls.OpenSubKey(sub))
                            {
                                if (k == null) continue;
                                object size = k.GetValue("HardwareInformation.qwMemorySize");
                                object name = k.GetValue("DriverDesc");
                                if (size == null || name == null) continue;
                                if (only != null && !string.Equals(name.ToString().Trim(), only, StringComparison.OrdinalIgnoreCase)) continue;
                                double gb = Convert.ToInt64(size) / 1073741824.0;
                                if (gb > best.Gb) { best.Gb = gb; best.Name = name.ToString(); }
                            }
                        }
                        catch (Exception) { }   // subkeys this user may not open
                    }
                }
            }
            catch (Exception) { }
            return best;
        }
    }

    class Opt
    {
        public string Key, Label, Otherwise, Hint;
        public string[] Values, Names;
        public bool Live;   // takes effect at once, in a running game
        public Opt(string key, string label, bool live, string otherwise, string[] values, string[] names, string hint)
        {
            Key = key; Label = label; Live = live; Otherwise = otherwise; Values = values; Names = names; Hint = hint;
        }
    }

    static class Settings
    {
        public static Opt[] Options(Card card)
        {
            string cardText = card.Gb > 0 ? string.Format("{0}, {1:0.#} GB", card.Name, card.Gb) : "not found";
            return new Opt[] {
                new Opt("resolution", "Console version", false, "1440",
                    new string[] { "1440", "1440s", "1080", "4k" },
                    new string[] { "Xbox Series X, 1440p (full detail; default)", "Xbox Series S, 1440p (lighter)", "Xbox Series S, 1080p (lightest)", "Xbox Series X, the game's own output size (not recommended)" },
                    "Which console the game is told it runs on, and the size of its picture. Series X: full detail, the tested choice, for cards of 12 GB and more. " +
                    "Series S: the game's lighter settings and a smaller scene inside, less work for the card and its memory, with the same 2560x1440 picture, DLSS and ray tracing; for cards under 12 GB. " +
                    "Series S, 1080p: the Series S version at its own 1080p picture, the lightest of all. " +
                    "The game's own output size on Series X: much more work for the card for a picture a 1440p screen cannot show; here for whoever wants it, never set by the presets."),
                new Opt("dlss", "DLSS", false, "quality",
                    new string[] { "off", "dlaa", "quality", "balanced", "performance" },
                    new string[] { "Off (the game's own upscaling)", "DLAA (scene at full size)", "Quality (scene at 67%)", "Balanced (scene at 58%)", "Performance (scene at 50%)" },
                    "NVIDIA RTX cards, both profiles (on Series S it takes the place of the title's own upscaling to 1080p). Needs the folder of NVIDIA's Streamline SDK (set above; NVIDIA's licence does not let it be shipped here). A smaller scene is less work for the card; where the processor is the limit it changes nothing."),
                new Opt("framegen", "Frame generation", false, "0",
                    card.Rtx50 ? new string[] { "0", "1", "3", "4", "fsr", "lossless" } : new string[] { "0", "1", "fsr", "lossless" },
                    card.Rtx50
                        ? new string[] { "Off", "2x (needs DLSS)", "3x (Multi Frame Generation, untested)", "4x (Multi Frame Generation, untested)", "AMD FSR 3, 2x", "Lossless Scaling (start it yourself)" }
                        : new string[] { "Off", "On (RTX 40 or later, needs DLSS)", "AMD FSR 3, 2x", "Lossless Scaling (start it yourself)" },
                    "Frames made between the game's real ones: motion looks smoother, but the game does not run or answer faster, and the stats in the game always say the real frames first. " +
                    "DLSS Frame Generation: made by the card (best from 30 real fps up). Needs DLSS on (choosing it with DLSS off sets DLSS to Quality), hardware-accelerated GPU scheduling in Windows, and the game's window in front: DLSS Frame Generation shows no generated frame while another window has the focus. It works in a window as well as full screen. 3x and 4x (RTX 50 only) are DLSS Multi Frame Generation. With Log Full the log says every 5 s \"frame generation: base fps, presented fps, generated per present, status\", and why when no generated frame was shown. " +
                    "AMD FSR 3: frames between the title's made in the game from its depth and motion vectors, with the picture without the interface (any card; on the Series X profile it needs DLSS upscaling, and choosing it sets DLSS to Balanced). Needs AMD's FidelityFX files (amd_fidelityfx_loader_dx12.dll and amd_fidelityfx_framegeneration_dx12.dll from AMD's FidelityFX SDK, MIT licence) in a fidelityfx folder beside dilih.exe. On the development PC: about 27 rendered and 54 shown a second, smoother, but with artefacts where frames differ most at this base rate (rain, hard edges such as binocular and letterbox borders, thin details); with DLSS Quality the whole PC froze after a few minutes of busy play, with Balanced not in 14 minutes. " +
                    "Lossless Scaling: the game is set up for the Lossless Scaling app's frame generation, which you start yourself (LSFG, X2 or Adaptive, then Scale and click the game): borderless full screen, DLSS Frame Generation off, frames shown at the next refresh. It sees the finished picture, so the interface and small bright details can smear, and it shares the card with the game: on the development PC busy scenes fell to 15 rendered and 30 shown a second. This choice sets the game up as in the one session that did not freeze there (a window, DLSS Balanced, 2.5 GB of the card left to the app, our helper threads at normal priority); with DLSS Quality and full screen two sessions froze the whole PC. " +
                    "Experimental: reports of the title stopping at its first loading with DLSS on: with the 60 fps frame rate (RTX 4090, RTX 5070 Ti), and with 30 fps on a PC whose memory for programs (RAM and page file) was nearly used up (RTX 5070, issue #9)."),
                new Opt("raytracing", "Ray tracing", false, RtDefault(card),
                    new string[] { "on", "off" },
                    new string[] { "On (DXR)", "Off" },
                    "The title's ray-traced lighting (global light from probes, reflections, sun, irradiance and laser shadows). " +
                    "RTX On: on a card with DirectX Raytracing 1.1, native ray tracing, DILIH's main ray tracing: the card's ray-tracing hardware traces the title's rays against structures built from the title's real geometry. " +
                    "On a card without DirectX Raytracing 1.1, RTX On is the title's own ray casting (slow). " +
                    "RTX Off: a lighting stand-in, the lightest, and the default on cards under 10 GB: there RTX On runs out of the card's memory and can fall to 2-3 fps. " +
                    "A 6 GB card has no room for ray tracing at all: leave RTX Off there (the layer's log says so too). " +
                    "The layer's low-VRAM profile (cards under 12 GB: smaller texture pools and ray-tracing structures, memory given back past the card's budget) is on either way; DILIH_LOW_VRAM=0 in Further switches turns it off. " +
                    "Known issue: RTX On can drop to a few fps in some areas on some PCs (being fixed). If it does, choose RTX Off here."),
                new Opt("rr", "Ray Reconstruction", false, "on",
                    new string[] { "off", "on" },
                    new string[] { "Off", "On: Ray reconstruction (DLSS, RTX)" },
                    "NVIDIA DLSS Ray Reconstruction in place of DLSS Super Resolution: the card's network upscales the scene with the title's surface colours, normals and roughness as guides, which can sharpen ray-traced reflections and light. " +
                    "Only with DLSS on and Ray tracing on (RTX On), on an NVIDIA RTX card, with sl.dlss_d.dll and nvngx_dlssd.dll in the Streamline folder (both are in the Streamline SDK's bin\\x64). " +
                    "On by default, as every measured run uses it. If anything it needs is missing, the log says so and DLSS Super Resolution upscales instead."),
                new Opt("textures", "Texture loading", false, "auto",
                    new string[] { "auto", "sharp", "ondemand" },
                    new string[] { "Auto (all detail)", "All detail loaded (sharp)", "Detail on demand (less VRAM, blurry or missing textures)" },
                    "All detail loaded: every texture level is put on the card. On demand: levels are loaded as they are needed; less memory, but on a full card textures stay blurry or missing (Series S test at 6 GB, 2026-11-28). Auto: all detail on every card."),
                new Opt("water", "Water", false, "light",
                    new string[] { "light", "nopatches" },
                    new string[] { "With its light (dark patches can show)", "No dark patches (darker water, faster)" },
                    "The water's see-through light is made tile by tile by two of the game's programs. Their translation for 32-lane cards (NVIDIA) is fixed in this build, so the light should show without dark patches. Leaving them out anyway saves about 15 ms of the card's work a frame in water scenes; the water then looks darker and bluer (no teal glow)."),
                new Opt("ambient", "Light without RT", false, "0.8",
                    new string[] { "0.6", "0.8", "1.0", "1.3", "1.6" },
                    new string[] { "Darker (0.6)", "As tested (0.8)", "Brighter (1.0)", "Bright (1.3)", "Brightest (1.6)" },
                    "Ray tracing is off: an estimate stands in for the light that reaches rooms and shadows indirectly. This is the share of that estimate that is used; a higher value lifts dark rooms and shadows."),
                new Opt("fps", "Frame rate", false, "title",
                    new string[] { "title", "40", "60" },
                    new string[] { "30 fps (the game's own)", "40 fps (experimental)", "60 fps (up to 60; uneven in busy scenes)" },
                    "The rate the title is told to run at (its own setting is 30; its frame time, its limiter and its simulation step follow, so the game is not faster, only smoother). The layer needs about 26 ms a frame in gameplay on the tested PC, so 40 is near what it reaches and 60 is not reached yet; frames then come as fast as they are made. Frame Generation doubles what is shown. Experimental: with 60 fps and DLSS two runs stopped where the world first loads (\"Failed to allocate upload buffer\", issue #9); at 30 fps one PC did too, with its memory for programs (RAM and page file) nearly used up."),
                new Opt("profile", "Profile", false, "1",
                    new string[] { "1", "2", "3", "4" },
                    new string[] { "Profile 1 (the saves so far)", "Profile 2", "Profile 3", "Profile 4" },
                    "Separate players on one PC: each profile has its own saves and game settings (a data folder of its own under %LOCALAPPDATA%\\dilih), and its own name in the game (Player, Player 2, ...). Profile 1 is the folder every earlier version used."),
                new Opt("priority", "Process priority", true, "normal",
                    new string[] { "normal", "above", "high" },
                    new string[] { "Normal", "Above normal", "High" },
                    "The priority Windows gives the game's process. Changes at once. Higher can steady frame times when other programs are busy."),
                new Opt("build", "Build", false, "release",
                    new string[] { "release", "diag" },
                    new string[] { "Release", "Diagnostics (slower; F2 saves the frame)" },
                    "Diagnostics: for finding faults. Needs dilih-diag.exe beside the launcher (built from the source with the diagnostics feature; not in the release). While playing, F2 saves the frame being drawn, with everything needed to look at it later, under %LOCALAPPDATA%\\dilih\\captures (several GB each)."),
                new Opt("log", "Log", false, "full",
                    new string[] { "full", "warn" },
                    new string[] { "Full (for bug reports)", "Warnings only" },
                    "What a run writes to its log file (about 50 MB an hour when full; the last 8 logs are kept)."),
            };
        }

        // The picture options: taste settings past the console's picture, all off until chosen, in a window of
        // their own (the settings' "Picture and mouse" button), with the mouse's two at the end. Each is a switch of the layer (README, "Picture
        // options"); none changes a shader's translation.
        public static Opt[] PictureOptions()
        {
            return new Opt[] {
                new Opt("screen", "Window", false, "borderless",
                    new string[] { "window", "borderless" },
                    new string[] { "Windowed (with a caption)", "Borderless, whole screen (default)" },
                    "The game's window. With a caption, a picture as big as the monitor (2560x1440 on a 2560x1440 screen) does not fit: Windows makes the window smaller and the picture is stretched into it, softer and slightly out of shape (2458x1353 on the development PC). " +
                    "Fullscreen borderless, the default, covers the whole main monitor without caption or borders: a picture of the monitor's size is shown pixel for pixel, the sharpest it can be, and Windows can show each frame as it is (independent flip) instead of scaling and composing every one, which costs the card time. Alt+Tab works as with any window; without a caption there is no close button: Alt+F4 or the taskbar close the game."),
                new Opt("sharpen", "Sharpening", false, "off",
                    new string[] { "off", "0.3", "0.5", "0.8" },
                    new string[] { "Off (as the game)", "Light", "Medium", "Strong" },
                    "Sharpens the finished picture, which the title's own anti-aliasing leaves soft: a contrast-adaptive sharpen (after AMD's FidelityFX CAS) run on the card, about 0.1 to 0.2 ms a frame at 1440p. " +
                    "On the Series X profile it runs in front of the title's interface, so the map and the text keep their own edges; on the Series S profile, where the interface is put over the scene. " +
                    "Too strong shows as grain in the sky and bright outlines on fine detail. Off: the picture as the title makes it."),
                new Opt("aniso", "Texture filtering", false, "title",
                    new string[] { "title", "8", "16", "16t" },
                    new string[] { "The game's own (4x to 8x)", "8x", "16x", "16x, tiling textures too" },
                    "How many samples a texture gets where its surface is seen at a slant (roads, floors, walls along the view). The title asks for 4 to 8 on the textures it filters that way; 16 keeps them sharp farther along the surface. " +
                    "\"Tiling textures too\" also filters that way the repeating textures the title only blends between two levels of (detail and tint maps): a wider effect, less tested. The title's lookups of data (shadows, colour tables, screen buffers) are never touched. " +
                    "Cost on the card: a few percent in scenes full of slanted surfaces. The pipelines whose samplers change are compiled again once, at the next start."),
                new Opt("lodbias", "Texture sharpness", false, "0",
                    new string[] { "0", "-0.5", "-1" },
                    new string[] { "The game's own", "Finer (-0.5)", "Finest (-1.0, can shimmer)" },
                    "Moves the same textures to a finer level than the title picks: sharper surfaces at this resolution. Finer is the usual choice with the title's own anti-aliasing or DLSS; " +
                    "Finest can shimmer on fine patterns (grates, distant roofs) while moving. A little more work for the card."),
                new Opt("shade", "Shade", false, "off",
                    new string[] { "off", "0.6,2", "1,2.5" },
                    new string[] { "Off (creases only)", "On", "Deep" },
                    "Only with Ray tracing: RTX Off. The lighting estimate that stands in for traced light has no shape of its own. With this, what stands around a point (walls, furniture, cars; out to 2 m, Deep: 2.5 m and stronger) shades it, " +
                    "and its light comes from the open side: the ground under things and the corners of rooms look less flat. Cost on the card: about 0.4 to 0.8 ms a frame at 1440p."),
                new Opt("reflect", "Reflections", false, "title",
                    new string[] { "title", "0.5", "1" },
                    new string[] { "As traced", "Smoothed", "Smoothed more" },
                    "Only with Ray tracing: RTX On (native ray tracing). The reflections the card traces come in at half the picture's size from the title's low-detail world: blocks in windows, sparks and streaks of sky on glossy wood. " +
                    "With this they are evened out right after they are traced (a lone spark is held to its neighbours; texels on one surface are blended where they are about as bright, so edges in what is reflected stay), before the title's own filtering over time. " +
                    "\"Smoothed more\" softens what a mirror shows too. Experimental: not yet checked in the game. Cost on the card: about 0.15 ms a frame."),
                // Mouse look is always on: no step turns it off (DILIH_MOUSE_LOOK=0 would). The same steps as the F1 menu's
                // CONTROLS page (crates\dilih-gpu\src\menu\model.rs, MOUSE_STEPS), which changes both while playing.
                new Opt("mouse_sens", "Mouse sensitivity", false, "0.075",
                    new string[] { "0.03", "0.04", "0.05", "0.06", "0.075", "0.09", "0.11", "0.13", "0.16", "0.2" },
                    new string[] { "1 (slowest)", "2", "3", "4", "5 (default)", "6", "7", "8", "9", "10 (fastest)" },
                    "How far the camera turns for the mouse moved (DILIH_MOUSE_LOOK). 5 is the default; 1 is about 0.4 of it, 10 about 2.5 times. " +
                    "In the game, F1 > CONTROLS changes it at once."),
                new Opt("mouse_invert", "Invert mouse Y", false, "off",
                    new string[] { "off", "on" },
                    new string[] { "Off", "On (mouse up looks down)" },
                    "The mouse moved up turns the camera down (DILIH_MOUSE_INVERT_Y=1). In the game, F1 > CONTROLS changes it at once."),
            };
        }

        // The options of `keys`, in that order, from both lists (a card of the Advanced page).
        public static Opt[] Pick(Card card, params string[] keys)
        {
            List<Opt> all = new List<Opt>(Options(card));
            all.AddRange(PictureOptions());
            List<Opt> got = new List<Opt>();
            foreach (string key in keys)
            {
                Opt o = all.Find(delegate(Opt x) { return x.Key == key; });
                if (o != null) got.Add(o);
            }
            return got.ToArray();
        }

        // What the next start uses, in the words the game's own stats (F3) and STATUS page use: the home page's
        // marks, so a tester can read them back. As it will run, not as it was picked: DLSS without NVIDIA's files
        // is "off", and so on.
        public static string[] Summary(Store s, Card card)
        {
            string res = s.Get("resolution", "1440");
            string picture = res == "1080" ? "1080p" : res == "4k" ? "The game's own output size" : "1440p";
            string rt = RayTracing(s, card);
            string dlss = s.Get("dlss", "quality");
            bool dlssOn = dlss != "off" && dlss.Length > 0 && DlssUsable(s, card);
            string fg = s.Get("framegen", "0");
            bool fgDlss = fg == "1" || fg == "3" || fg == "4";
            return new string[] {
                picture + (s.Get("screen", "borderless") == "borderless" ? ", borderless" : ", in a window"),
                SeriesS(s) ? "Series S version" : "Series X version",
                rt == "native" ? "Ray tracing on (DXR)" : rt == "emulated" ? "Ray tracing on (raycast, slow)" : "Ray tracing off",
                !dlssOn ? "DLSS off (the game's own upscaling)"
                    : "DLSS " + char.ToUpperInvariant(dlss[0]) + dlss.Substring(1) + (s.Get("rr", "on") == "on" && RrUsable(s, card) ? " + Ray Reconstruction" : ""),
                TexturesFull(s, card) ? "Textures full" : s.Get("textures", "auto") == "ondemand" ? "Textures on demand" : "Textures one level down (card under 12 GB)",
                fg == "fsr" ? "Frame generation: FSR 3" : fg == "lossless" ? "Frame generation: Lossless Scaling"
                    : fgDlss && dlssOn ? "Frame generation: DLSS " + (fg == "1" ? "2" : fg) + "x" : "Frame generation off",
            };
        }

        // Every texture level on the card (the script's -MipDrop 0): chosen, or Auto with 12 GB of card memory or more.
        public static bool TexturesFull(Store s, Card card)
        {
            string choice = s.Get("textures", "auto");
            return choice == "sharp" || (choice == "auto" && card.Gb >= 12);
        }

        // The base switches: the repository launcher's own (scripts\dilih.ps1 -PrintEnv), so this window
        // starts the title as that script and the test harness do. Looked for beside this program and up to two
        // folders up (the repository's layout: target\launcher\ -> ..\..\scripts). Empty if not found (the
        // layer's defaults).
        static string LauncherScript()
        {
            string here = Path.GetDirectoryName(Application.ExecutablePath);
            foreach (string up in new string[] { here, Path.Combine(here, ".."), Path.Combine(here, Path.Combine("..", "..")) })
            {
                string p = Path.GetFullPath(Path.Combine(Path.Combine(up, "scripts"), "dilih.ps1"));
                if (File.Exists(p)) return p;
            }
            return null;
        }

        /// The Ray tracing switch as it applies: where the card supports DirectX Raytracing 1.1, RTX On is native
        /// ray tracing ("native"); on another card it is the title's own ray casting ("emulated"); RTX Off is off.
        /// (Values saved by earlier launchers, auto, native, emulated and legacy (Legacy DXR, no longer a choice),
        /// are On.)
        public static string RayTracing(Store s, Card card)
        {
            string v = s.Get("raytracing", RtDefault(card));
            if (v == "off") return "off";
            return NoRtHardware(card) ? "emulated" : "native";
        }

        // The script's switches for a Ray tracing mode (RayTracing above): -RayTracing native ray tracing,
        // -Raycast the title's own ray casting, none for off.
        static string RayTracingArgs(string rt)
        {
            if (rt == "native") return " -RayTracing";
            if (rt == "emulated") return " -Raycast";
            return "";
        }

        static Dictionary<string, string> BaseSwitches(string game, string console, string mipDrop, string rt)
        {
            Dictionary<string, string> env = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            string script = LauncherScript();
            if (script == null || string.IsNullOrEmpty(game) || !File.Exists(game)) return env;
            try
            {
                ProcessStartInfo i = new ProcessStartInfo("powershell.exe",
                    "-NoProfile -ExecutionPolicy Bypass -File \"" + script + "\" -Game \"" + game + "\" -Console " + console + " -MipDrop " + mipDrop + RayTracingArgs(rt) + " -ColourFirst -ComputeFirst -PrintEnv");
                i.UseShellExecute = false; i.CreateNoWindow = true; i.RedirectStandardOutput = true; i.RedirectStandardError = true;
                using (Process p = Process.Start(i))
                {
                    string output = p.StandardOutput.ReadToEnd();
                    p.WaitForExit(60000);
                    foreach (string raw in output.Split('\n'))
                    {
                        string line = raw.Trim();
                        int eq = line.IndexOf('=');
                        if (eq > 0 && line.StartsWith("DILIH_", StringComparison.OrdinalIgnoreCase)) env[line.Substring(0, eq)] = line.Substring(eq + 1);
                    }
                }
            }
            catch (Exception) { }
            return env;
        }

        // Switches that do not change a shader's translation: left out of the stamp that decides
        // whether the shaders are gone through again.
        public static readonly string[] NotOfShaders = {
            "DILIH_DLSS", "DILIH_DLSS_MODE", "DILIH_DLSS_RR", "DILIH_FRAMEGEN", "DILIH_STREAMLINE_DIR", "DILIH_VRAM_BUDGET_MB",
            // (The title's engine settings as a set, and our own allocator: neither is the shaders' business.)
            "DILIH_ENGINE_PRESET", "DILIH_ALLOC",
            "DILIH_FRAME_INTERVAL_MS", "DILIH_RECORD", "DILIH_LOG", "DILIH_GAME_DIR", "DILIH_LEVELS_ON_DEMAND", "DILIH_RIPE_BLOCKS",
            "DILIH_AMBIENT", "DILIH_AMBIENT_AIR", "DILIH_AMBIENT_SPECULAR", "DILIH_DISPLAY", "DILIH_LAUNCHER_KEYS", "DILIH_CONTROLS_FILE",
            "DILIH_PLACED_ORDER", "DILIH_FRAMEGEN_FRAMES", "DILIH_FRAMEGEN_SLEEP", "DILIH_FRAMEGEN_TEARING", "DILIH_FRAMEGEN_MARKERS", "DILIH_FRAMEGEN_HUDLESS", "DILIH_DATA_DIR", "DILIH_GAMERTAG", "DILIH_TEARING", "DILIH_FSR_FRAMEGEN", "DILIH_LEAVE_OUT", "DILIH_HELPER_PRIORITY", "DILIH_FG_RECT", "DILIH_FG_BARS_CLEAR",
            "DILIH_LOW_VRAM", "DILIH_MESH_FALLBACK", "DILIH_MESH_FALLBACK_MB", "DILIH_PRETEND_GPU",
            // (the in-game menu's other switches: the stats on the screen, the title's motion blur and detail
            // distance, and the older sharpening name)
            "DILIH_OVERLAY", "DILIH_CAS", "DILIH_MOTION_BLUR", "DILIH_LOD_SCALE",
            // (the mouse's camera: read by the input module)
            "DILIH_MOUSE_LOOK", "DILIH_MOUSE_INVERT_Y",
            // (Picture options: passes of the layer's own and the samplers' descriptions. Pipelines whose static
            // samplers DILIH_ANISO or DILIH_LOD_BIAS changes are other pipelines: the pipeline warm-up compiles them.)
            "DILIH_SHARPEN", "DILIH_SHARPEN_STRENGTH", "DILIH_SHARPEN_EARLY", "DILIH_ANISO", "DILIH_LOD_BIAS",
            "DILIH_AMBIENT_OCCLUSION", "DILIH_AMBIENT_STEADY", "DILIH_RT_REFLECT_FILTER",
        };

        // The Series S profile: its 1080p class, or its 1440p output (the title's output reservation grown, see dilih's native_1440p).
        public static bool SeriesS(Store s) { string res = s.Get("resolution", "1440"); return res == "1080" || res == "1440s"; }

        public static readonly string CaptureDir = Path.Combine(Store.Dir, "captures");

        public static bool DiagThere() { return File.Exists(Path.Combine(Path.GetDirectoryName(Application.ExecutablePath), "dilih-diag.exe")); }

        public static bool Diag(Store s) { return s.Get("build", "release") == "diag" && DiagThere(); }

        public static string StreamlineDir(Store s)
        {
            string dir = s.Get("streamline_dir", "");
            return dir.Length > 0 && File.Exists(Path.Combine(dir, "sl.interposer.dll")) ? dir : "";
        }

        // Where the layer keeps its caches unless told otherwise (dilih-core's default).
        public static readonly string DefaultCacheDir = Moved(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "dilih", "cache"));

        // A folder of earlier builds (the same name under %LOCALAPPDATA%\victory: saves, the shader
        // cache) moved to `path` the first time, so no save is left behind; if it cannot be moved
        // (a file in use) it is used where it is and the next start tries again.
        public static string Moved(string path)
        {
            try
            {
                string local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
                string old = Path.Combine(Path.Combine(local, "victory"), Path.GetFileName(path));
                if (Directory.Exists(path) || !Directory.Exists(old)) return path;
                Directory.CreateDirectory(Path.GetDirectoryName(path));
                Directory.Move(old, path);
                return path;
            }
            catch (Exception)
            {
                string local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
                string old = Path.Combine(Path.Combine(local, "victory"), Path.GetFileName(path));
                return Directory.Exists(path) || !Directory.Exists(old) ? path : old;
            }
        }

        // The cache folder chosen in the launcher, if it is still there ("": the default).
        public static string CacheDir(Store s)
        {
            string dir = s.Get("cache_dir", "");
            return dir.Length > 0 && Directory.Exists(dir) ? dir : "";
        }

        // The game save folder chosen in the launcher, if it is still there ("": the profile's own).
        public static string SaveDir(Store s)
        {
            string dir = s.Get("save_dir", "");
            return dir.Length > 0 && Directory.Exists(dir) ? dir : "";
        }

        /// Ray tracing when nobody chose: off on a card under 10 GB (the layer's low-VRAM profile's tight tier, where
        /// RTX On ran out of the card's memory: 2-3 fps) and on a card without ray-tracing hardware (no DirectX
        /// Raytracing 1.1, or a GeForce GTX whose driver emulates it: RTX On would be the title's own ray casting, slow),
        /// on elsewhere (the recommendations say the same).
        public static string RtDefault(Card card)
        {
            return SmallCard(card) || NoRtHardware(card) ? "off" : "on";
        }

        /// No ray-tracing hardware: no DirectX Raytracing 1.1, or only the driver's emulation of it (a GeForce GTX).
        public static bool NoRtHardware(Card card)
        {
            return !Dxr.Native() || card.EmulatedRt;
        }

        /// A card under 10 GB (0: not found, not small).
        public static bool SmallCard(Card card)
        {
            return card.Gb > 0 && card.Gb < 10;
        }

        /// A 6 GB card or less (under 7 GB; 0: not found, not tiny): the layer's minimal low-VRAM profile, where
        /// ray tracing has no room at all.
        public static bool TinyCard(Card card)
        {
            return card.Gb > 0 && card.Gb < 7;
        }

        public static bool DlssUsable(Store s, Card card)
        {
            // (an NVIDIA RTX card: a GeForce GTX has no tensor cores, Streamline refuses it)
            return StreamlineDir(s).Length > 0 && (card.Rtx || card.Gb == 0);
        }

        // DLSS Ray Reconstruction's plugin and network, NVIDIA's (never shipped here), in the Streamline folder.
        public static bool RrFiles(Store s)
        {
            string dir = StreamlineDir(s);
            return dir.Length > 0 && File.Exists(Path.Combine(dir, "sl.dlss_d.dll")) && File.Exists(Path.Combine(dir, "nvngx_dlssd.dll"));
        }

        // Ray reconstruction applies: DLSS usable and on, native ray tracing on, its files there.
        public static bool RrUsable(Store s, Card card)
        {
            string rt = RayTracing(s, card);
            return DlssUsable(s, card) && s.Get("dlss", "quality") != "off" && rt == "native" && RrFiles(s);
        }

        public static Dictionary<string, string> Environment_(Store s, Card card)
        {
            string res = s.Get("resolution", "1440");
            // Full texture detail with 12 GB of card memory or more (the script's -MipDrop 0), else its default.
            string mip = TexturesFull(s, card) ? "0" : "1";
            // (#127) Ray tracing (no lighting stand-in with any of it): native ray tracing, the script's
            // -RayTracing, with the switches the test runs use (set here too, for a start without the script);
            // the title's own ray casting, -Raycast.
            string rt = RayTracing(s, card);
            Dictionary<string, string> env = BaseSwitches(s.Get("game_exe", ""), SeriesS(s) ? "series-s" : "series-x", mip, rt);
            if (rt == "native")
            {
                env["DILIH_RT_NATIVE"] = "1";
                env["DILIH_HEAP_HOOKS"] = "1";
                env["DILIH_BARRIER_MERGE"] = "1";
            }
            // Native 1440p output, the default, on both console versions (the start script's base set has it on Series X;
            // on Series S the layer puts the output size into the title's settings): the Series S version's own 1080p
            // ("1080") and the title's own output on Series X ("4k") leave it out.
            if (res == "1440" || res == "1440s") env["DILIH_NATIVE_1440P"] = "1";
            else env.Remove("DILIH_NATIVE_1440P");
            string dlss = s.Get("dlss", "quality");
            if (dlss != "off" && DlssUsable(s, card))
            {
                env["DILIH_DLSS"] = "1";
                env["DILIH_DLSS_MODE"] = dlss;
                env["DILIH_STREAMLINE_DIR"] = StreamlineDir(s);
                string fg = s.Get("framegen", "0");
                if (fg == "1" || fg == "3" || fg == "4")
                {
                    env["DILIH_FRAMEGEN"] = "1";
                    // 3x and 4x: Multi Frame Generation, RTX 50 only (the layer asks no more than the card can).
                    if (fg != "1" && card.Rtx50) env["DILIH_FRAMEGEN_FRAMES"] = fg;
                }
                // DLSS Ray Reconstruction (the layer falls back to Super Resolution if it cannot run).
                if (s.Get("rr", "on") == "on" && RrUsable(s, card)) env["DILIH_DLSS_RR"] = "1";
            }
            string textures = s.Get("textures", "auto");
            // (auto was "on demand under 11 GB" until 2026-11-28: on a 6 GB card it left the opening's textures and
            // models missing, ~19,600 waiting; off, as the layer's default, they load)
            if (textures == "ondemand") env["DILIH_LEVELS_ON_DEMAND"] = "1";
            // (The lighting stand-in only without ray tracing, as the script leaves it out with -RayTracing.)
            if (rt == "off") env["DILIH_AMBIENT"] = s.Get("ambient", "0.8");
            // Water without its tiled light (the two programs that leave black tiles on NVIDIA).
            if (s.Get("water", "light") == "nopatches")
            {
                string left;
                env["DILIH_LEAVE_OUT"] = (env.TryGetValue("DILIH_LEAVE_OUT", out left) && left.Length > 0 ? left + "," : "") + "5dc3b25986622949,6f225b641c5b0708";
            }
            // Lossless Scaling (an app the player starts): DLSS Frame Generation off (the DLSS block above sets it only
            // for 1, 3 and 4), borderless full screen, and frames shown at the next refresh, so its capture of the
            // window gets whole frames.
            // AMD FSR 3 frame generation (the layer checks AMD's signatures; without the files it stays off and says so).
            if (s.Get("framegen", "0") == "fsr")
            {
                env["DILIH_FSR_FRAMEGEN"] = "1";
                // Generation kept inside the picture, the letterbox and binocular bars cleared.
                env["DILIH_FG_RECT"] = "auto";
                env["DILIH_FG_BARS_CLEAR"] = "1";
            }
            if (s.Get("framegen", "0") == "lossless")
            {
                // As in the one Lossless Scaling session that did not freeze the development PC (2026-11-30): a window
                // (the app scales it), our helper threads at normal priority, frames at the next refresh, and 2.5 GB of
                // the card left to the app when the card's memory is set to automatic.
                env["DILIH_HELPER_PRIORITY"] = "0";
            }
            // Picture options (all off until chosen): sharpening, texture filtering and detail; shade from what
            // stands around a point (the lighting stand-in: RTX Off); the traced reflections smoothed (RTX On).
            if (s.Get("screen", "borderless") == "borderless") env["DILIH_DISPLAY"] = "borderless";
            string sharpen = s.Get("sharpen", "off");
            if (sharpen != "off") env["DILIH_SHARPEN"] = "cas:" + sharpen;
            string aniso = s.Get("aniso", "title");
            if (aniso == "16t") env["DILIH_ANISO"] = "16,tiled";
            else if (aniso != "title") env["DILIH_ANISO"] = aniso;
            string lodbias = s.Get("lodbias", "0");
            if (lodbias != "0") env["DILIH_LOD_BIAS"] = lodbias;
            string shade = s.Get("shade", "off");
            if (shade != "off" && rt == "off") env["DILIH_AMBIENT_OCCLUSION"] = shade;
            string reflect = s.Get("reflect", "title");
            if (reflect != "title" && rt == "native") env["DILIH_RT_REFLECT_FILTER"] = reflect;
            if (CacheDir(s).Length > 0) env["DILIH_CACHE_DIR"] = CacheDir(s);
            string fps = s.Get("fps", "title");
            // (The repository launcher sets 60 fps; the title's own 30 is without the frame interval.)
            if (fps == "title") env.Remove("DILIH_FRAME_INTERVAL_MS");
            else if (fps == "40") env["DILIH_FRAME_INTERVAL_MS"] = "25";
            else if (fps == "60") env["DILIH_FRAME_INTERVAL_MS"] = "16.667";
            // Profiles 2-4: saves and settings in a data folder of their own (issue #11).
            string profile = s.Get("profile", "1");
            if (profile == "2" || profile == "3" || profile == "4")
            {
                env["DILIH_DATA_DIR"] = Settings.Moved(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "dilih", "data-profile" + profile));
                env["DILIH_GAMERTAG"] = "Player " + profile;
            }
            // A game save folder chosen in the launcher: the game's saves and settings come from (and go to) it.
            string saveDir = SaveDir(s);
            if (saveDir.Length > 0) env["DILIH_DATA_DIR"] = saveDir;
            if (s.Get("log", "full") == "warn") env["DILIH_LOG"] = "warn";
            else
            {
                // "Full (for bug reports)": the per-second frame line (fps, ms a frame, draws and what was dropped) is
                // logged at info by dilih_gpu::host, which the repository launcher's DILIH_LOG=error leaves out;
                // added back as the test harness does, everything else at the script's level.
                string level;
                if (!env.TryGetValue("DILIH_LOG", out level)) level = "";
                if (level.IndexOf("dilih_gpu::host", StringComparison.Ordinal) < 0)
                    level = (level.Length > 0 ? level + "," : "") + "dilih_gpu::host=info";
                // (#70) The card's memory: the low-VRAM profile's line, the VRAM census every 10 s (both memory groups,
                // ray-tracing structures, texture pools; past the budget a warning with the likely cause), what the
                // layer did past the budget, and the card-memory governor's line. Testers' logs had none of it when
                // ray tracing fell to 2-3 fps.
                if (level.IndexOf("dilih_gpu::lowvram", StringComparison.Ordinal) < 0) level += ",dilih_gpu::lowvram=info";
                if (level.IndexOf("dilih_gpu::governor", StringComparison.Ordinal) < 0) level += ",dilih_gpu::governor=info";
                // A card without mesh shaders (or MESH_FALLBACK=1): that the mesh fallback draws the world, what it
                // could not draw, and its line every 600 frames. Nothing is logged there on other cards.
                if (level.IndexOf("dilih_gpu::meshfall", StringComparison.Ordinal) < 0) level += ",dilih_gpu::meshfall=info";
                // DLSS / frame generation write their per-second line (evaluations, sizes, what failed) from
                // dilih_gpu::streamline: without it a report cannot say whether DLSS ran.
                if (env.ContainsKey("DILIH_DLSS") || env.ContainsKey("DILIH_FRAMEGEN") || env.ContainsKey("DILIH_FSR_FRAMEGEN"))
                    level += ",dilih_gpu::streamline=info";
                // The picture options say what they did (where the frame was sharpened, how many samplers changed).
                if (env.ContainsKey("DILIH_SHARPEN") || env.ContainsKey("DILIH_ANISO") || env.ContainsKey("DILIH_LOD_BIAS")
                    || env.ContainsKey("DILIH_AMBIENT_OCCLUSION") || env.ContainsKey("DILIH_RT_REFLECT_FILTER") || env.ContainsKey("DILIH_DISPLAY"))
                    level += ",dilih_gpu::sharpen=info,dilih_gpu::texfilter=info,dilih_gpu::reflect=info,dilih_gpu::ambient=info,dilih_gpu::display=info";
                env["DILIH_LOG"] = level;
            }
            if (Diag(s)) env["DILIH_RECORD"] = CaptureDir;
            // The in-game stats' compact view (F1 > SMOOTHNESS, or F3), saved by the game into launcher.ini.
            if (s.Get("overlay", "off") == "on") env["DILIH_OVERLAY"] = "1";
            // Mouse look, always on: a sensitivity step (an unknown value: the default), and inverted y.
            string sens = s.Get("mouse_sens", "0.075");
            double sensValue;
            bool sensOk = double.TryParse(sens, NumberStyles.Float, CultureInfo.InvariantCulture, out sensValue) && sensValue > 0;
            env["DILIH_MOUSE_LOOK"] = sensOk ? sens : "0.075";
            if (s.Get("mouse_invert", "off") == "on") env["DILIH_MOUSE_INVERT_Y"] = "1";
            foreach (string raw in s.Get("extra", "").Split('\n'))
            {
                string line = raw.Trim();
                int eq = line.IndexOf('=');
                if (eq <= 0 || line.StartsWith("#")) continue;
                string name = line.Substring(0, eq).Trim();
                if (!name.StartsWith("DILIH_", StringComparison.OrdinalIgnoreCase)) name = "DILIH_" + name;
                env[name.ToUpperInvariant()] = line.Substring(eq + 1).Trim();
            }
            return env;
        }

        // The title's executable in a folder (or one folder below it); null: none or several.
        public static string FindExecutable(string folder)
        {
            try
            {
                string found = OneExecutable(folder);
                if (found != null) return found;
                foreach (string sub in Directory.GetDirectories(folder))
                {
                    found = OneExecutable(sub);
                    if (found != null) return found;
                }
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
            return null;
        }

        static string OneExecutable(string folder)
        {
            string[] exes;
            try { exes = Directory.GetFiles(folder, "*.exe"); }
            catch (IOException) { return null; }
            catch (UnauthorizedAccessException) { return null; }
            if (exes.Length == 1) return exes[0];
            string game = null;
            int games = 0;
            foreach (string e in exes)
                if (Path.GetFileName(e).StartsWith("game", StringComparison.OrdinalIgnoreCase)) { game = e; games++; }
            return games == 1 ? game : null;
        }
    }

    // The "Recommended settings" button: looks at the graphics card (model, memory), the monitor (pixels, refresh
    // rate), the RAM, the processor's threads and Windows' GPU scheduling, and picks the lists' values for the
    // highest frame rate that keeps the picture. Measured on one PC only (RTX 4070 SUPER 12 GB, 1440p, 32 GB,
    // 16 threads): what is chosen for other hardware follows the rules below, not tests, and the window says so.
    static class Recommended
    {
        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        struct DevMode
        {
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string DeviceName;
            public short SpecVersion, DriverVersion, Size, DriverExtra;
            public int Fields, PositionX, PositionY, DisplayOrientation, DisplayFixedOutput;
            public short Color, Duplex, YResolution, TTOption, Collate;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string FormName;
            public short LogPixels;
            public int BitsPerPel, PelsWidth, PelsHeight, DisplayFlags, DisplayFrequency;
            public int ICMMethod, ICMIntent, MediaType, DitherType, Reserved1, Reserved2, PanningWidth, PanningHeight;
        }

        [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern bool EnumDisplaySettingsW(string device, int mode, ref DevMode dm);

        // The primary monitor's mode in real pixels (whatever Windows' scaling is) and its refresh rate; zeros: not known.
        public static void Monitor(out int width, out int height, out int hz)
        {
            width = height = hz = 0;
            try
            {
                DevMode dm = new DevMode();
                dm.Size = (short)Marshal.SizeOf(typeof(DevMode));
                if (EnumDisplaySettingsW(null, -1, ref dm)) { width = dm.PelsWidth; height = dm.PelsHeight; hz = dm.DisplayFrequency; }
            }
            catch (Exception) { }
        }

        // 20, 30, 40, 50 for a GeForce RTX card of that series; 0: another card.
        static int RtxSeries(Card card)
        {
            if (!card.Nvidia) return 0;
            System.Text.RegularExpressions.Match m = System.Text.RegularExpressions.Regex.Match(card.Name, @"RTX\s*(\d\d)\d\d");
            return m.Success ? int.Parse(m.Groups[1].Value) : 0;
        }

        // Windows' hardware-accelerated GPU scheduling, which DLSS Frame Generation needs: 1 on, 0 off, -1 not known.
        public static int GpuScheduling()
        {
            try
            {
                using (RegistryKey k = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\GraphicsDrivers"))
                {
                    object v = k == null ? null : k.GetValue("HwSchMode");
                    if (v == null) return -1;
                    return Convert.ToInt32(v) == 2 ? 1 : 0;
                }
            }
            catch (Exception) { return -1; }
        }

        // What was found, the values to set (list key, value) in the lists' order, and what the user should know.
        public static List<KeyValuePair<string, string>> For(Store store, Card card, out string found, List<string> notes)
        {
            int width, height, hz;
            Monitor(out width, out height, out hz);
            double ram = MemoryCheck.RamGb();
            int threads = Environment.ProcessorCount;
            found = string.Format("Graphics card: {0}\nMonitor: {1}\nRAM: {2}\nProcessor: {3} threads",
                card.Gb > 0 ? string.Format("{0}, {1:0.#} GB", card.Name, card.Gb) : "not found",
                width > 0 ? string.Format("{0} x {1}{2}", width, height, hz > 1 ? ", " + hz + " Hz" : "") : "not found",
                // (Windows reports a little less than is installed: 31.2 of 32 GB.)
                ram > 0 ? string.Format("{0:0} GB", Math.Ceiling(ram)) : "not found",
                threads);
            List<KeyValuePair<string, string>> picks = new List<KeyValuePair<string, string>>();
            // The console version, ray tracing, DLSS and frame generation: this PC's preset (Presets.For). The picture is
            // 1440p, DLSS is Quality with Ray Reconstruction and frame generation is off in every one of them; the
            // game's own output size is never recommended.
            string preset = Presets.For(card);
            picks.AddRange(Presets.Keys(preset, card));
            bool rtFits = preset != "rtoff";
            int series = RtxSeries(card);
            if (card.Gb <= 0) notes.Add("No graphics card was found: these are the settings for a card of 12 GB or more.");
            else if (preset == "lighter") notes.Add(string.Format("{0:0} GB of card memory: the Series S version (the same 1440p picture, ray tracing and DLSS; lighter on the card's memory).", card.Gb));
            if (height > 0 && height != 1440) notes.Add(string.Format("The monitor is {0} x {1}: the 1440p picture is scaled to it.", width, height));
            if (card.Nvidia && series >= 20 && Settings.StreamlineDir(store).Length == 0)
                notes.Add("DLSS is not set up yet (NVIDIA's files: Advanced, Folders). Until then the game's own upscaling is used.");
            // Frame generation: left off. It adds frames between the real ones; it is not how the game gets faster.
            if (series >= 40)
                notes.Add("Frame generation is left off: it makes motion look smoother, it does not make the game run faster. It can be turned on by hand.");
            // 60: the title's limit lifted. On the tested PC (2026-11-30, 300 s from the bench save) gameplay went from
            // 30.0 to 38.8 fps median (never under 33.5 there), busy scenes from 30.0 to 31.7, the picture the same.
            // The two stops with 60 (issue #9) were PCs short of memory for programs: 60 only with 30 GB of RAM or
            // more and 12 processor threads or more.
            // v0.8.2 (user's choice, 2026-11-30): a steady 30 is recommended for everyone; 60 raises light scenes
            // only and makes the rate swing between them and busy ones.
            picks.Add(new KeyValuePair<string, string>("fps", "title"));
            if (ram >= 30 && threads >= 12) notes.Add("Frame rate 30, steady. 60 can be chosen by hand: more frames in light scenes (about 39 fps tested), busy city scenes stay near 20-30, so the rate swings.");
            else notes.Add("Frame rate 30, steady (60 also needs 30 GB of RAM and 12 processor threads or more).");
            picks.Add(new KeyValuePair<string, string>("vram", "auto"));
            picks.Add(new KeyValuePair<string, string>("textures", "auto"));
            picks.Add(new KeyValuePair<string, string>("ambient", "0.8"));
            // v0.8.2 fixed the water's dark blocks: its lighting is on again for everyone.
            picks.Add(new KeyValuePair<string, string>("water", "light"));
            if (!rtFits) notes.Add(Settings.SmallCard(card)
                ? string.Format("Ray tracing off: {0:0} GB of card memory is not enough for it (it can still be turned on by hand).", card.Gb)
                : "Ray tracing off: this card has no ray-tracing hardware (it can still be turned on by hand: the game's own ray casting, slow).");
            else notes.Add("Ray tracing can drop to a few fps in some areas on some PCs (being fixed): if it does, turn it off.");
            // (RAM and page file only warn: the rule above stays the card's.)
            foreach (string said in MemoryCheck.Notices(rtFits)) notes.Add(said);
            if (card.Amd) notes.Add("AMD card: no DLSS; the game's own FidelityFX upscaling is used. AMD FSR 3 frame generation can be turned on by hand (smoother, some artefacts in rain and on edges).");
            if (card.Gb > 0 && card.Gb < 12) notes.Add(string.Format("{0:0} GB of card memory: the layer's low-VRAM profile is on (smaller texture pools and ray-tracing structures; past the card's budget it gives memory back instead of letting the driver page). DILIH_LOW_VRAM=0 in Further switches turns it off.", card.Gb));
            // 6 GB cards: the profile's minimal tier, and no ray tracing.
            if (Settings.TinyCard(card)) notes.Add(string.Format("{0:0} GB of card memory is less than the game was tested with (8 GB): the profile's minimal tier keeps it inside the card (fewer textures on the card, the largest a level softer, the rest read from the PC's memory, which is slower). Ray tracing has no room on this card: leave RTX Off.", card.Gb));
            // No mesh shaders: the layer's mesh fallback draws the world.
            if (Dxr.NoMeshShaders()) notes.Add("This card has no mesh shaders (GTX 10 series, GTX 16 series on old drivers, RX 5000, Vega): the game's world is drawn through the layer's mesh fallback (compute passes in their place). Slower than on a card with mesh shaders, and not yet tested on such a card: reports are welcome. MESH_FALLBACK=0 in Further switches turns it off (no world then).");
            if (ram > 0 && ram < 30) notes.Add(string.Format("{0:0} GB of RAM: the tested PC has 32 GB, and the game uses about 48 GB of memory in all. The page file must cover the rest (Play warns when it cannot).", ram));
            if (threads < 12) notes.Add(string.Format("{0} processor threads (tested: 16): the processor is the limit in busy scenes, expect under 30 fps there.", threads));
            return picks;
        }

        // This PC's default of every setting the recommendations cover (the Advanced page's "default" and "changed").
        public static Dictionary<string, string> Defaults(Store store, Card card)
        {
            string found;
            Dictionary<string, string> d = new Dictionary<string, string>();
            foreach (KeyValuePair<string, string> pick in For(store, card, out found, new List<string>())) d[pick.Key] = pick.Value;
            return d;
        }

        // What the recommendations depend on: card (name, memory), monitor, RAM, processor threads. When it
        // changes (a new card, more RAM), the launcher applies the recommendations again by itself.
        public static string Signature(Card card)
        {
            int width, height, hz;
            Monitor(out width, out height, out hz);
            return string.Format("{0}|{1:0.#}|{2}x{3}|{4:0}|{5}", card.Name, card.Gb, width, height, Math.Ceiling(MemoryCheck.RamGb()), Environment.ProcessorCount);
        }

        // Who chose a setting. Auto-apply (first start, new hardware) may set a setting only when nobody chose it:
        // it was never set, or it still holds the value auto-apply itself set (kept in "auto_values" as
        // key:value pairs). A value written by a package's Apply-<card>-Settings.cmd, picked in the lists, or
        // there from an older launcher is the player's and is never replaced by auto-apply; "Recommended
        // settings" (asking first) is the way to take the recommendations over it.
        static Dictionary<string, string> AutoValues(Store store)
        {
            Dictionary<string, string> d = new Dictionary<string, string>();
            foreach (string part in store.Get("auto_values", "").Split(','))
            {
                int c = part.IndexOf(':');
                if (c > 0) d[part.Substring(0, c)] = part.Substring(c + 1);
            }
            return d;
        }

        static void SaveAutoValues(Store store, Dictionary<string, string> d)
        {
            List<string> parts = new List<string>();
            foreach (KeyValuePair<string, string> p in d) parts.Add(p.Key + ":" + p.Value);
            parts.Sort(StringComparer.Ordinal);
            store.Set("auto_values", string.Join(",", parts.ToArray()));
        }

        // Whether nobody chose `key` (auto-apply may set it).
        public static bool Unchosen(Store store, string key)
        {
            if (!store.Has(key)) return true;
            string v;
            return AutoValues(store).TryGetValue(key, out v) && v == store.Get(key, "");
        }

        // Sets `key` as the launcher's own choice: auto-apply may change it again.
        public static void SetAuto(Store store, string key, string value)
        {
            Dictionary<string, string> d = AutoValues(store);
            d[key] = value ?? "";
            store.Set(key, value);
            SaveAutoValues(store, d);
        }

        // The recommended value of `key` for this PC (`otherwise` when there is none).
        public static string Pick(Store store, Card card, string key, string otherwise)
        {
            string found;
            foreach (KeyValuePair<string, string> pick in For(store, card, out found, new List<string>()))
                if (pick.Key == key) return pick.Value;
            return otherwise;
        }

        // An install the launcher of 2026-12-02 (auto-apply without "auto_values") set up, on the same hardware:
        // the values that are today's recommendations are taken as auto-apply's, the others as the player's.
        public static void AdoptMatching(Store store, Card card)
        {
            string found;
            Dictionary<string, string> auto = AutoValues(store);
            foreach (KeyValuePair<string, string> pick in For(store, card, out found, new List<string>()))
                if (store.Has(pick.Key) && store.Get(pick.Key, "") == pick.Value) auto[pick.Key] = pick.Value;
            SaveAutoValues(store, auto);
            store.Save();
        }

        // Sets the recommended settings without asking (the first start, or new hardware), only where nobody chose
        // (Unchosen); a one-line summary of what was set for the status line, or null when nothing changed.
        // `kept`: the chosen settings left as they are that differ from the recommendations.
        public static string Apply(Store store, Card card, out int kept)
        {
            kept = 0;
            string found;
            List<string> notes = new List<string>();
            List<KeyValuePair<string, string>> picks = For(store, card, out found, notes);
            Opt[] options = Settings.Options(card);
            Dictionary<string, string> auto = AutoValues(store);
            List<string> parts = new List<string>();
            int changes = 0;
            foreach (KeyValuePair<string, string> pick in picks)
            {
                Opt o = Array.Find(options, delegate(Opt x) { return x.Key == pick.Key; });
                if (o == null) continue;
                int to = Array.IndexOf(o.Values, pick.Value);
                if (to < 0) continue;
                string now = store.Get(o.Key, o.Otherwise), was;
                bool free = !store.Has(pick.Key) || (auto.TryGetValue(pick.Key, out was) && was == store.Get(pick.Key, ""));
                if (!free)
                {
                    if (now != pick.Value) kept++;
                    continue;
                }
                if (now != pick.Value) changes++;
                store.Set(pick.Key, pick.Value);
                auto[pick.Key] = pick.Value;
                if (pick.Key == "resolution" || pick.Key == "raytracing") parts.Add(o.Label + ": " + o.Names[to]);
            }
            SaveAutoValues(store, auto);
            store.Save();
            if (changes == 0) return null;
            if (parts.Count == 0) parts.Add(changes == 1 ? "1 setting" : changes + " settings");
            return (card.Gb > 0 ? string.Format("{0} ({1:0} GB)", card.Name, card.Gb) : "this PC") + ": " + string.Join(", ", parts.ToArray());
        }

        // Shows what was found and what would change, and sets it if the user agrees. Whether anything was set.
        // `quiet`: nothing is shown when the settings are the recommended ones already (the first start's look).
        public static bool Ask(IWin32Window owner, Store store, Card card, bool quiet)
        {
            string found;
            List<string> notes = new List<string>();
            List<KeyValuePair<string, string>> picks = For(store, card, out found, notes);
            Opt[] options = Settings.Options(card);
            StringBuilder text = new StringBuilder();
            text.Append("Found on this PC\n").Append(found).Append("\n\nRecommended\n");
            int changes = 0;
            foreach (KeyValuePair<string, string> pick in picks)
            {
                Opt o = Array.Find(options, delegate(Opt x) { return x.Key == pick.Key; });
                if (o == null) continue;
                int to = Array.IndexOf(o.Values, pick.Value), from = Array.IndexOf(o.Values, store.Get(o.Key, o.Otherwise));
                if (to < 0) continue;
                text.Append(o.Label).Append(": ").Append(o.Names[to]);
                if (from != to) { changes++; text.Append("   (now: ").Append(from < 0 ? "?" : o.Names[from]).Append(")"); }
                text.Append("\n");
            }
            if (notes.Count > 0)
            {
                text.Append("\nNotes\n");
                foreach (string note in notes) text.Append("- ").Append(note).Append("\n");
            }
            text.Append("\nMeasured on one PC (RTX 4070 SUPER 12 GB, 1440p). For other hardware these are rules, not test results.");
            if (changes == 0)
            {
                if (quiet) return false;
                MessageBox.Show(owner, text + "\n\nThe settings are these already.", "Recommended settings", MessageBoxButtons.OK, MessageBoxIcon.Information);
                return false;
            }
            if (MessageBox.Show(owner, text + string.Format("\n\nSet {0}?", changes == 1 ? "this 1 setting" : "these " + changes + " settings"),
                    "Recommended settings", MessageBoxButtons.YesNo, MessageBoxIcon.Question) != DialogResult.Yes)
                return false;
            // (Taken by the player as the recommendations: new hardware may change them again.)
            Dictionary<string, string> auto = AutoValues(store);
            foreach (KeyValuePair<string, string> pick in picks) { store.Set(pick.Key, pick.Value); auto[pick.Key] = pick.Value; }
            SaveAutoValues(store, auto);
            store.Save();
            return true;
        }
    }

    // The starting points a player picks from (the first start's last step, and "Change settings"): each only
    // sets lists the launcher has anyway. The product's rules hold in all of them: a 1440p picture, DLSS Quality
    // with Ray Reconstruction, frame generation off, and nothing about the textures (SelfTest checks this).
    static class Presets
    {
        public static readonly string[] Names = { "recommended", "lighter", "rtoff" };

        public static string Title(string name)
        {
            return name == "recommended" ? "Recommended" : name == "lighter" ? "Lighter" : name == "rtoff" ? "Ray tracing off" : "Your own settings";
        }

        public static string Text(string name)
        {
            return name == "recommended" ? "Ray tracing on, DLSS Quality with Ray Reconstruction, the Series X version: full detail."
                : name == "lighter" ? "The same picture features on the Series S version: less work for the card and its memory."
                : "The lightest lighting, for a card without ray-tracing hardware or with little memory.";
        }

        public static string Whom(string name)
        {
            return name == "recommended" ? "For cards of 12 GB and more" : name == "lighter" ? "For cards of 10 to 12 GB" : "For small and older cards";
        }

        // The lists a preset sets, and to what.
        public static List<KeyValuePair<string, string>> Keys(string name, Card card)
        {
            bool seriesS = name == "lighter" || (name == "rtoff" && card.Gb > 0 && card.Gb < 12);
            List<KeyValuePair<string, string>> keys = new List<KeyValuePair<string, string>>();
            keys.Add(new KeyValuePair<string, string>("resolution", seriesS ? "1440s" : "1440"));
            keys.Add(new KeyValuePair<string, string>("raytracing", name == "rtoff" ? "off" : "on"));
            keys.Add(new KeyValuePair<string, string>("dlss", "quality"));
            keys.Add(new KeyValuePair<string, string>("rr", "on"));
            keys.Add(new KeyValuePair<string, string>("framegen", "0"));
            return keys;
        }

        // This PC's preset: ray tracing off without the hardware for it or under 10 GB of card memory (there it
        // ran out of the card's memory: 2-3 fps), the Series S version under 12 GB (Series X with ray tracing takes
        // about 11.6 GB at 1440p), else the full one.
        public static string For(Card card) { return For(card, !Settings.NoRtHardware(card)); }

        public static string For(Card card, bool rtHardware)
        {
            if (!rtHardware || Settings.SmallCard(card)) return "rtoff";
            return card.Gb > 0 && card.Gb < 12 ? "lighter" : "recommended";
        }

        // The preset the settings are now ("custom": none of them).
        public static string Current(Store store, Card card)
        {
            foreach (string name in Names)
            {
                bool all = true;
                foreach (KeyValuePair<string, string> k in Keys(name, card))
                {
                    string otherwise = k.Key == "resolution" ? "1440" : k.Key == "raytracing" ? Settings.RtDefault(card) : k.Key == "dlss" ? "quality" : k.Key == "rr" ? "on" : "0";
                    if (store.Get(k.Key, otherwise) != k.Value) all = false;
                }
                if (all) return name;
            }
            return "custom";
        }

        // The player's pick: theirs from now on (the launcher's own recommendations no longer replace these lists).
        public static void Apply(Store store, Card card, string name)
        {
            foreach (KeyValuePair<string, string> k in Keys(name, card)) store.Set(k.Key, k.Value);
            store.Save();
        }
    }

    // Display scaling (issue #38). The forms are laid out by hand in pixels of a 96-DPI screen, while their
    // fonts, given in points, grow with the display's scaling; at 150 % the text no longer fitted its places.
    // Each form's finished layout is scaled once by the display's DPI before it is shown (WinForms' own
    // automatic scaling is off, so nothing is scaled twice). DILIH_TEST_DPI=<dpi> lays the windows out as
    // at that DPI on any screen (fonts made bigger to match), to check them without changing Windows.
    static class Scaling
    {
        static readonly float screen = ScreenDpi();
        public static readonly float Dpi = TestDpi() > 0 ? TestDpi() : screen;

        static float ScreenDpi()
        {
            try { using (Graphics g = Graphics.FromHwnd(IntPtr.Zero)) return g.DpiX > 0 ? g.DpiX : 96f; }
            catch (Exception) { return 96f; }
        }

        static float TestDpi()
        {
            float v;
            string t = Environment.GetEnvironmentVariable("DILIH_TEST_DPI");
            return t != null && float.TryParse(t, NumberStyles.Float, CultureInfo.InvariantCulture, out v) && v >= 72f && v <= 480f ? v : 0f;
        }

        // A font of `points` as it looks at Dpi (the screen's own unless testing).
        public static Font Font(string name, float points)
        {
            return new Font(name, points * Dpi / screen);
        }

        public static void Fit(Form f)
        {
            float k = Dpi / 96f;
            if (Math.Abs(k - 1f) < 0.01f) return;
            Point at = f.Location;
            Size before = f.ClientSize;
            f.Scale(new SizeF(k, k));
            f.Location = at;
            // Windows keeps a window within the screen: what does not fit is reached by scrolling.
            Size full = new Size((int)Math.Round(before.Width * k), (int)Math.Round(before.Height * k));
            Rectangle work = Screen.FromPoint(at).WorkingArea;
            int chromeW = f.Width - f.ClientSize.Width, chromeH = f.Height - f.ClientSize.Height;
            if (full.Width + chromeW > work.Width || full.Height + chromeH > work.Height)
            {
                f.Size = new Size(Math.Min(full.Width + chromeW, work.Width), Math.Min(full.Height + chromeH, work.Height));
                f.AutoScroll = true;
                f.AutoScrollMinSize = full;
            }
        }
    }

    class ScaledForm : Form
    {
        bool fitted;

        public ScaledForm()
        {
            Icon mark = Theme.AppIcon();
            if (mark != null) Icon = mark;
        }

        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            Theme.DarkFrame(Handle);
        }

        protected override void OnLoad(EventArgs e)
        {
            if (!fitted) { fitted = true; Scaling.Fit(this); }
            base.OnLoad(e);
        }
    }

    enum ButtonKind { Primary, Secondary, Ghost }

    // The look of every window: one dark palette with one accent colour, the fonts, and the drawing
    // helpers the custom-drawn controls below share. Sizes given to S() are pixels of a 96-DPI screen.
    static class Theme
    {
        public static readonly Color Back = Color.FromArgb(16, 17, 21);        // the windows
        public static readonly Color Surface = Color.FromArgb(25, 27, 33);     // the cards on them
        public static readonly Color Panel = Color.FromArgb(35, 38, 46);       // fields and lists
        public static readonly Color Raised = Color.FromArgb(47, 51, 62);      // secondary buttons
        public static readonly Color Border = Color.FromArgb(52, 56, 68);
        public static readonly Color BorderHot = Color.FromArgb(98, 104, 120);
        public static readonly Color Text = Color.FromArgb(236, 238, 242);
        public static readonly Color Dim = Color.FromArgb(162, 168, 182);
        public static readonly Color Faint = Color.FromArgb(112, 118, 134);
        // Buttons, the field in hand, a changed setting: blue, the in-game menu's heading colour.
        public static readonly Color Accent = Color.FromArgb(108, 196, 255);
        public static readonly Color OnAccent = Color.FromArgb(6, 22, 38);     // text on the accent
        // Something is wrong, and only that (the rule of the game's own stats and menu): never a button, a mark
        // or a plain status.
        public static readonly Color Problem = Color.FromArgb(255, 140, 80);
        // The mark's own colours: a picture, not a status.
        static readonly Color Brand = Color.FromArgb(244, 138, 46), OnBrand = Color.FromArgb(28, 17, 6);

        static readonly string Semibold = Face("Segoe UI Semibold", "Segoe UI");
        public static readonly Font Body = Scaling.Font("Segoe UI", 9.5f);
        public static readonly Font Small = Scaling.Font("Segoe UI", 8.5f);
        public static readonly Font Help = Scaling.Font("Segoe UI", 9f);
        public static readonly Font Strong = Scaling.Font(Semibold, 10.5f);
        public static readonly Font Caption = Scaling.Font(Semibold, 8f);
        public static readonly Font Head = Scaling.Font(Face("Segoe UI Variable Display Semib", "Segoe UI Semibold", "Segoe UI"), 17f);
        public static readonly Font Mono = Scaling.Font(Face("Cascadia Mono", "Consolas"), 9f);

        [DllImport("dwmapi.dll")] static extern int DwmSetWindowAttribute(IntPtr window, int attribute, ref int value, int size);
        [DllImport("uxtheme.dll", CharSet = CharSet.Unicode)] static extern int SetWindowTheme(IntPtr window, string app, string ids);

        // The first of the font families that is installed.
        static string Face(params string[] names)
        {
            foreach (string name in names)
            {
                try
                {
                    using (Font f = new Font(name, 9f))
                        if (string.Equals(f.Name, name, StringComparison.OrdinalIgnoreCase)) return name;
                }
                catch (Exception) { }
            }
            return "Segoe UI";
        }

        // Pixels of a 96-DPI layout at the display's scaling (for what is drawn, not placed).
        public static int S(int pixels) { return (int)Math.Round(pixels * Scaling.Dpi / 96f); }

        public static Color Mix(Color a, Color b, double share)
        {
            return Color.FromArgb(
                (int)Math.Round(a.R + (b.R - a.R) * share),
                (int)Math.Round(a.G + (b.G - a.G) * share),
                (int)Math.Round(a.B + (b.B - a.B) * share));
        }

        // The colour behind a control: its nearest parent's that is not see-through.
        public static Color Behind(Control c)
        {
            while (c != null)
            {
                if (c.BackColor.A == 255) return c.BackColor;
                c = c.Parent;
            }
            return Back;
        }

        public static GraphicsPath Round(Rectangle r, int radius)
        {
            GraphicsPath p = new GraphicsPath();
            int d = Math.Max(2, Math.Min(2 * radius, Math.Min(r.Width, r.Height)));
            p.AddArc(r.X, r.Y, d, d, 180, 90);
            p.AddArc(r.Right - d, r.Y, d, d, 270, 90);
            p.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90);
            p.AddArc(r.X, r.Bottom - d, d, d, 90, 90);
            p.CloseFigure();
            return p;
        }

        // A rounded box; Color.Empty leaves the fill or the edge out.
        public static void FillRound(Graphics g, Rectangle r, int radius, Color fill, Color edge)
        {
            if (r.Width < 2 || r.Height < 2) return;
            SmoothingMode was = g.SmoothingMode;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            using (GraphicsPath p = Round(r, radius))
            {
                if (!fill.IsEmpty) using (SolidBrush b = new SolidBrush(fill)) g.FillPath(b, p);
                if (!edge.IsEmpty) using (Pen pen = new Pen(edge)) g.DrawPath(pen, p);
            }
            g.SmoothingMode = was;
        }

        static PointF At(Rectangle r, double u, double v)
        {
            return new PointF(r.X + (float)(r.Width * u), r.Y + (float)(r.Height * v));
        }

        // The mark: a flame on a tile of its own orange.
        public static void Logo(Graphics g, Rectangle r)
        {
            SmoothingMode was = g.SmoothingMode;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            Rectangle tile = new Rectangle(r.X, r.Y, r.Width - 1, r.Height - 1);
            using (GraphicsPath p = Round(tile, Math.Max(2, r.Width * 10 / 40)))
            using (LinearGradientBrush b = new LinearGradientBrush(r, Mix(Brand, Color.White, 0.22), Mix(Brand, Color.FromArgb(214, 72, 24), 0.55), 55f))
                g.FillPath(b, p);
            using (GraphicsPath flame = new GraphicsPath())
            using (SolidBrush ink = new SolidBrush(OnBrand))
            {
                flame.AddBezier(At(r, 0.54, 0.15), At(r, 0.60, 0.33), At(r, 0.78, 0.43), At(r, 0.76, 0.62));
                flame.AddBezier(At(r, 0.76, 0.62), At(r, 0.74, 0.78), At(r, 0.63, 0.86), At(r, 0.50, 0.86));
                flame.AddBezier(At(r, 0.50, 0.86), At(r, 0.36, 0.86), At(r, 0.24, 0.77), At(r, 0.24, 0.62));
                flame.AddBezier(At(r, 0.24, 0.62), At(r, 0.24, 0.50), At(r, 0.31, 0.44), At(r, 0.35, 0.35));
                flame.AddBezier(At(r, 0.35, 0.35), At(r, 0.38, 0.43), At(r, 0.42, 0.47), At(r, 0.46, 0.46));
                flame.AddBezier(At(r, 0.46, 0.46), At(r, 0.44, 0.35), At(r, 0.47, 0.23), At(r, 0.54, 0.15));
                flame.CloseFigure();
                g.FillPath(ink, flame);
            }
            using (GraphicsPath core = new GraphicsPath())
            using (SolidBrush glow = new SolidBrush(Mix(Brand, Color.White, 0.12)))
            {
                core.AddBezier(At(r, 0.51, 0.55), At(r, 0.56, 0.62), At(r, 0.62, 0.66), At(r, 0.61, 0.72));
                core.AddBezier(At(r, 0.61, 0.72), At(r, 0.60, 0.78), At(r, 0.55, 0.80), At(r, 0.50, 0.80));
                core.AddBezier(At(r, 0.50, 0.80), At(r, 0.44, 0.80), At(r, 0.39, 0.77), At(r, 0.39, 0.71));
                core.AddBezier(At(r, 0.39, 0.71), At(r, 0.39, 0.64), At(r, 0.47, 0.62), At(r, 0.51, 0.55));
                core.CloseFigure();
                g.FillPath(glow, core);
            }
            g.SmoothingMode = was;
        }

        static Icon appIcon;

        // The mark as the windows' icon (null if it cannot be made).
        public static Icon AppIcon()
        {
            if (appIcon != null) return appIcon;
            try
            {
                using (Bitmap b = new Bitmap(32, 32))
                {
                    using (Graphics g = Graphics.FromImage(b)) Logo(g, new Rectangle(0, 0, 32, 32));
                    appIcon = Icon.FromHandle(b.GetHicon());
                }
            }
            catch (Exception) { }
            return appIcon;
        }

        // A dark title bar in the window's own colour, where Windows has one (10 from 1809, 11).
        public static void DarkFrame(IntPtr window)
        {
            try
            {
                int on = 1;
                if (DwmSetWindowAttribute(window, 20, ref on, 4) != 0) DwmSetWindowAttribute(window, 19, ref on, 4);
                int colour = Back.R | Back.G << 8 | Back.B << 16;
                DwmSetWindowAttribute(window, 35, ref colour, 4);   // the caption (Windows 11)
            }
            catch (Exception) { }
        }

        // Dark scroll bars for a control of this program, where Windows has them.
        public static void DarkScroll(Control c)
        {
            try { SetWindowTheme(c.Handle, "DarkMode_Explorer", null); }
            catch (Exception) { }
        }

        public static Button Button(string text, bool accent)
        {
            return Button(text, accent ? ButtonKind.Primary : ButtonKind.Secondary);
        }

        public static Button Button(string text, ButtonKind kind)
        {
            FlatButton b = new FlatButton(kind);
            b.Text = text;
            b.Font = kind == ButtonKind.Primary ? Strong : Body;
            b.Height = kind == ButtonKind.Primary ? 34 : 32;
            return b;
        }

        public static Label Label(string text, Font font, Color color)
        {
            Label l = new Label();
            l.Text = text; l.Font = font; l.ForeColor = color; l.BackColor = Color.Transparent; l.AutoSize = true;
            l.UseMnemonic = false;
            return l;
        }

        // The head of a window: the mark, a title and (if any) a line under it. `y` is the mark's top.
        public static void Header(Control host, int x, int y, string title, string under)
        {
            LogoBox logo = new LogoBox();
            logo.SetBounds(x, y, 40, 40);
            Label head = Label(title, Head, Text);
            head.Location = new Point(x + 50, under.Length > 0 ? y - 7 : y + 3);
            host.Controls.Add(logo);
            host.Controls.Add(head);
            if (under.Length == 0) return;
            Label sub = Label(under, Small, Dim);
            sub.Location = new Point(x + 53, y + 25);
            host.Controls.Add(sub);
        }
    }

    // A flat button with rounded corners: the primary one filled with the accent, a secondary one grey,
    // a ghost one text only until the mouse is over it.
    class FlatButton : Button
    {
        readonly ButtonKind kind;
        bool hover, down;
        public bool PlayMark;   // a play triangle before the text

        public FlatButton(ButtonKind kind)
        {
            this.kind = kind;
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            FlatStyle = FlatStyle.Flat;
            FlatAppearance.BorderSize = 0;
        }

        protected override void OnMouseEnter(EventArgs e) { hover = true; Invalidate(); base.OnMouseEnter(e); }
        protected override void OnMouseLeave(EventArgs e) { hover = false; down = false; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnMouseDown(MouseEventArgs e) { if (e.Button == MouseButtons.Left) down = true; Invalidate(); base.OnMouseDown(e); }
        protected override void OnMouseUp(MouseEventArgs e) { down = false; Invalidate(); base.OnMouseUp(e); }
        protected override void OnEnabledChanged(EventArgs e) { Invalidate(); base.OnEnabledChanged(e); }

        protected override void OnPaint(PaintEventArgs e)
        {
            Graphics g = e.Graphics;
            Color behind = Theme.Behind(Parent);
            g.Clear(behind);
            Color fill, edge, ink;
            if (kind == ButtonKind.Primary)
            {
                fill = down ? Theme.Mix(Theme.Accent, Color.Black, 0.14) : hover ? Theme.Mix(Theme.Accent, Color.White, 0.16) : Theme.Accent;
                edge = fill; ink = Theme.OnAccent;
            }
            else if (kind == ButtonKind.Secondary)
            {
                fill = down ? Theme.Panel : hover ? Theme.Mix(Theme.Raised, Color.White, 0.08) : Theme.Raised;
                edge = hover ? Theme.BorderHot : Theme.Mix(Theme.Raised, Color.White, 0.10); ink = Theme.Text;
            }
            else
            {
                fill = down ? Theme.Panel : hover ? Theme.Raised : behind;
                edge = fill; ink = hover ? Theme.Text : Theme.Dim;
            }
            if (!Enabled)
            {
                fill = kind == ButtonKind.Ghost ? behind : Theme.Mix(behind, Theme.Raised, 0.5);
                edge = fill; ink = Theme.Faint;
            }
            Rectangle box = new Rectangle(0, 0, Width - 1, Height - 1);
            Theme.FillRound(g, box, Theme.S(6), fill, edge);
            if (Focused && ShowFocusCues)
                Theme.FillRound(g, Rectangle.Inflate(box, -Theme.S(3), -Theme.S(3)), Theme.S(4), Color.Empty, kind == ButtonKind.Primary ? Theme.OnAccent : Theme.Accent);
            TextFormatFlags flags = TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding;
            Size text = TextRenderer.MeasureText(g, Text, Font, new Size(int.MaxValue, int.MaxValue), flags);
            int mark = PlayMark ? Theme.S(11) : 0, gap = PlayMark ? Theme.S(9) : 0;
            int left = Math.Max(Theme.S(6), (Width - mark - gap - text.Width) / 2);
            if (PlayMark)
            {
                int half = Theme.S(6), mid = Height / 2;
                SmoothingMode was = g.SmoothingMode;
                g.SmoothingMode = SmoothingMode.AntiAlias;
                using (SolidBrush b = new SolidBrush(ink))
                    g.FillPolygon(b, new PointF[] { new PointF(left, mid - half), new PointF(left + mark, mid), new PointF(left, mid + half) });
                g.SmoothingMode = was;
            }
            TextRenderer.DrawText(g, Text, Font, new Rectangle(left + mark + gap, 0, Width - left - mark - gap - Theme.S(4), Height), ink, flags | TextFormatFlags.EndEllipsis);
        }
    }

    // A drop-down list drawn in the theme's colours (the field and the list's rows).
    class ThemedCombo : ComboBox
    {
        bool hover;

        public ThemedCombo()
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            DropDownStyle = ComboBoxStyle.DropDownList;
            DrawMode = DrawMode.OwnerDrawVariable;
            FlatStyle = FlatStyle.Flat;
            BackColor = Theme.Panel; ForeColor = Theme.Text; Font = Theme.Body;
            // (An owner-drawn list's height is its row's and 6 pixels: the scaling of the form leaves it alone.)
            ItemHeight = Theme.S(28) - 6;
        }

        protected override void OnMeasureItem(MeasureItemEventArgs e) { e.ItemHeight = Theme.S(26); }
        protected override void OnMouseEnter(EventArgs e) { hover = true; Invalidate(); base.OnMouseEnter(e); }
        protected override void OnMouseLeave(EventArgs e) { hover = false; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnGotFocus(EventArgs e) { Invalidate(); base.OnGotFocus(e); }
        protected override void OnLostFocus(EventArgs e) { Invalidate(); base.OnLostFocus(e); }
        protected override void OnSelectedIndexChanged(EventArgs e) { Invalidate(); base.OnSelectedIndexChanged(e); }
        protected override void OnEnabledChanged(EventArgs e) { Invalidate(); base.OnEnabledChanged(e); }
        protected override void OnDropDownClosed(EventArgs e) { Invalidate(); base.OnDropDownClosed(e); }

        // The list is as wide as its longest row.
        protected override void OnDropDown(EventArgs e)
        {
            int widest = Width;
            foreach (object item in Items)
                widest = Math.Max(widest, TextRenderer.MeasureText(Convert.ToString(item), Font).Width + Theme.S(18));
            DropDownWidth = widest;
            Invalidate();
            base.OnDropDown(e);
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            Graphics g = e.Graphics;
            Color behind = Theme.Behind(Parent);
            g.Clear(behind);
            Color fill = Enabled ? Theme.Panel : Theme.Mix(behind, Theme.Panel, 0.45);
            Color edge = !Enabled ? Theme.Mix(behind, Theme.Border, 0.6) : Focused || DroppedDown ? Theme.Accent : hover ? Theme.BorderHot : Theme.Border;
            Theme.FillRound(g, new Rectangle(0, 0, Width - 1, Height - 1), Theme.S(5), fill, edge);
            int arrow = Theme.S(26);
            if (SelectedIndex >= 0)
                TextRenderer.DrawText(g, Convert.ToString(Items[SelectedIndex]), Font, new Rectangle(Theme.S(9), 0, Width - Theme.S(9) - arrow, Height),
                    Enabled ? Theme.Text : Theme.Faint, TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis | TextFormatFlags.NoPadding);
            float cx = Width - arrow / 2f - Theme.S(2), cy = Height / 2f, a = Theme.S(4);
            SmoothingMode was = g.SmoothingMode;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            using (Pen pen = new Pen(Enabled ? Theme.Dim : Theme.Faint, Math.Max(1.4f, Theme.S(3) / 2f)))
            {
                pen.StartCap = LineCap.Round; pen.EndCap = LineCap.Round; pen.LineJoin = LineJoin.Round;
                g.DrawLines(pen, new PointF[] { new PointF(cx - a, cy - a / 2), new PointF(cx, cy + a / 2), new PointF(cx + a, cy - a / 2) });
            }
            g.SmoothingMode = was;
        }

        protected override void OnDrawItem(DrawItemEventArgs e)
        {
            if (e.Index < 0) return;
            bool chosen = (e.State & DrawItemState.Selected) != 0;
            using (SolidBrush b = new SolidBrush(chosen ? Theme.Mix(Theme.Panel, Theme.Accent, 0.30) : Theme.Panel)) e.Graphics.FillRectangle(b, e.Bounds);
            Rectangle text = new Rectangle(e.Bounds.X + Theme.S(9), e.Bounds.Y, e.Bounds.Width - Theme.S(12), e.Bounds.Height);
            TextRenderer.DrawText(e.Graphics, Convert.ToString(Items[e.Index]), Font, text, Theme.Text,
                TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding);
        }
    }

    // A text box in a rounded field (the box itself has no border of its own).
    class FieldBox : Panel
    {
        public readonly TextBox Box = new TextBox();

        public FieldBox(bool lines)
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            BackColor = Theme.Panel;
            Box.BorderStyle = BorderStyle.None;
            Box.BackColor = Theme.Panel; Box.ForeColor = Theme.Text; Box.Font = Theme.Body;
            Box.Multiline = lines;
            Box.Enter += delegate { Invalidate(); };
            Box.Leave += delegate { Invalidate(); };
            Box.HandleCreated += delegate { Theme.DarkScroll(Box); };
            Controls.Add(Box);
        }

        // (Placed here, not by the form's scaling: a one-line box is as high as its font.)
        protected override void OnLayout(LayoutEventArgs e)
        {
            base.OnLayout(e);
            int side = Theme.S(9);
            if (Box.Multiline) Box.SetBounds(side, Theme.S(5), Width - side - Theme.S(3), Height - 2 * Theme.S(5));
            else Box.SetBounds(side, (Height - Box.Height) / 2, Width - 2 * side, Box.Height);
        }

        protected override void OnClick(EventArgs e) { Box.Focus(); base.OnClick(e); }

        protected override void OnPaintBackground(PaintEventArgs e)
        {
            e.Graphics.Clear(Theme.Behind(Parent));
            Theme.FillRound(e.Graphics, new Rectangle(0, 0, Width - 1, Height - 1), Theme.S(5), Theme.Panel, Box.Focused && !Box.ReadOnly ? Theme.Accent : Theme.Border);
        }
    }

    // A card: a rounded surface that groups rows, with a small title.
    class Section : Panel
    {
        public Section(string title)
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            BackColor = Theme.Surface;
            if (title.Length == 0) return;
            Label l = Theme.Label(title.ToUpperInvariant(), Theme.Caption, Theme.Faint);
            l.Location = new Point(18, 13);
            Controls.Add(l);
        }

        protected override void OnPaintBackground(PaintEventArgs e)
        {
            e.Graphics.Clear(Theme.Behind(Parent));
            Theme.FillRound(e.Graphics, new Rectangle(0, 0, Width - 1, Height - 1), Theme.S(8), Theme.Surface, Theme.Border);
        }
    }

    // The card that explains the setting in hand: its name and its text, which scrolls when it is long.
    class HelpPane : Section
    {
        readonly Label heading, body;
        readonly Panel scroll = new Panel();

        public HelpPane() : base("Help")
        {
            heading = Theme.Label("", Theme.Strong, Theme.Text);
            heading.AutoSize = false; heading.AutoEllipsis = true;
            body = Theme.Label("", Theme.Help, Theme.Dim);
            body.Location = new Point(0, 0);
            scroll.BackColor = Theme.Surface;
            scroll.AutoScroll = true;
            scroll.Controls.Add(body);
            scroll.HandleCreated += delegate { Theme.DarkScroll(scroll); };
            scroll.Layout += delegate { Wrap(); };
            Controls.Add(heading);
            Controls.Add(scroll);
        }

        // In pixels of the 96-DPI layout, before the form is scaled.
        public void Place(int x, int y, int width, int height)
        {
            SetBounds(x, y, width, height);
            heading.SetBounds(18, 36, width - 36, 24);
            scroll.SetBounds(18, 66, width - 18 - 5, height - 66 - 12);
        }

        // The text's lines end before the place of the scroll bar.
        void Wrap()
        {
            int width = Math.Max(60, scroll.Width - SystemInformation.VerticalScrollBarWidth - Theme.S(6));
            if (body.MaximumSize.Width != width || body.MaximumSize.Height != 0) body.MaximumSize = new Size(width, 0);
        }

        public void Set(string title, string text)
        {
            heading.Text = title;
            body.Text = text;
            scroll.AutoScrollPosition = new Point(0, 0);
        }
    }

    // The mark, as a control.
    class LogoBox : Control
    {
        public LogoBox()
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            TabStop = false;
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            e.Graphics.Clear(Theme.Behind(Parent));
            int side = Math.Min(Width, Height);
            Theme.Logo(e.Graphics, new Rectangle(0, 0, side, side));
        }
    }

    // A few words in a rounded tag.
    class Pill : Control
    {
        readonly Color ink;

        public Pill(string text, Color ink)
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            this.ink = ink;
            Text = text; Font = Theme.Small; TabStop = false;
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            Color behind = Theme.Behind(Parent);
            e.Graphics.Clear(behind);
            Theme.FillRound(e.Graphics, new Rectangle(0, 0, Width - 1, Height - 1), Height / 2, Theme.Mix(behind, ink, 0.16), Color.Empty);
            TextRenderer.DrawText(e.Graphics, Text, Font, ClientRectangle, ink,
                TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix);
        }
    }

    // The loading screen's bar: it glides to the share that is done, or runs to and fro while no end is known.
    class ProgressLine : Control
    {
        readonly System.Windows.Forms.Timer tick = new System.Windows.Forms.Timer();
        double target = -1, shown, phase;   // target < 0: no known end

        public ProgressLine()
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            TabStop = false;
            tick.Interval = 16;
            tick.Tick += delegate { Step(); };
        }

        // The share done, 0 to 1; under 0: no known end.
        public void Set(double share)
        {
            if (share < 0) { target = -1; shown = 0; }
            else
            {
                target = Math.Min(1, share);
                if (target < shown) shown = target;   // a new stage starts from its own share
            }
            Invalidate();
        }

        void Step()
        {
            if (target < 0) { phase += 0.011; if (phase >= 1) phase -= 1; Invalidate(); }
            else if (Math.Abs(target - shown) > 0.0004) { shown += (target - shown) * 0.16; Invalidate(); }
            else if (shown != target) { shown = target; Invalidate(); }
        }

        protected override void OnHandleCreated(EventArgs e) { base.OnHandleCreated(e); tick.Start(); }
        protected override void OnHandleDestroyed(EventArgs e) { tick.Stop(); base.OnHandleDestroyed(e); }

        protected override void Dispose(bool disposing)
        {
            if (disposing) tick.Dispose();
            base.Dispose(disposing);
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            Graphics g = e.Graphics;
            g.Clear(Theme.Behind(Parent));
            Rectangle track = new Rectangle(0, 0, Width - 1, Height - 1);
            Theme.FillRound(g, track, Height, Theme.Panel, Color.Empty);
            using (GraphicsPath inside = Theme.Round(track, Height))
            {
                g.SetClip(inside);
                Rectangle part;
                if (target < 0)
                {
                    int length = Width * 3 / 10;
                    part = new Rectangle((int)Math.Round(phase * (Width + length)) - length, 0, length, Height - 1);
                }
                else part = new Rectangle(0, 0, shown <= 0 ? 0 : Math.Max(Height, (int)Math.Round(shown * (Width - 1))), Height - 1);
                Theme.FillRound(g, part, Height, Theme.Accent, Color.Empty);
                g.ResetClip();
            }
        }
    }

    // The rows of options: a label, a list, and (in the F1 menu) when a change takes effect.
    class OptionsPanel : Panel
    {
        readonly Store store;
        readonly Card card;
        readonly Opt[] options;
        readonly Dictionary<string, ComboBox> boxes = new Dictionary<string, ComboBox>();
        readonly Dictionary<string, string> atStart = new Dictionary<string, string>();
        // Beside each list (not in the game's menu): "default" while it holds this PC's default, else "changed".
        readonly Dictionary<string, Label> marks = new Dictionary<string, Label>();
        bool filling;
        // The card with the text of the setting in hand: placed by the window, beside the rows.
        public readonly HelpPane Help;
        public const int LabelWidth = 124, RowPitch = 32, MarkWidth = 58;
        public event Action<Opt> Changed;

        public OptionsPanel(Store store, Card card, bool menu, int width) : this(store, card, menu, width, Settings.Options(card)) { }

        public OptionsPanel(Store store, Card card, bool menu, int width, Opt[] list) : this(store, card, menu, width, list, null) { }

        // The rows of a list of options; `help`: a help card shared with other panels (the Advanced page's cards).
        public OptionsPanel(Store store, Card card, bool menu, int width, Opt[] list, HelpPane help)
        {
            this.store = store; this.card = card;
            options = list;
            Help = help ?? new HelpPane();
            BackColor = Theme.Surface;
            Width = width;
            int y = 0, tagWidth = menu ? 96 : MarkWidth;
            foreach (Opt o in options)
            {
                Label l = Theme.Label(o.Label, Theme.Body, Theme.Text);
                l.Location = new Point(0, y + 5);
                Controls.Add(l);
                ComboBox c = new ThemedCombo();
                c.Location = new Point(LabelWidth, y);
                c.Width = width - LabelWidth - tagWidth;
                c.Items.AddRange(o.Names);
                c.Tag = o;
                c.SelectedIndexChanged += OnPick;
                c.Enter += delegate(object sender, EventArgs e) { ShowHint((Opt)((ComboBox)sender).Tag); };
                Controls.Add(c);
                boxes[o.Key] = c;
                if (menu)
                {
                    Pill tag = new Pill(o.Live ? "at once" : "after restart", o.Live ? Theme.Dim : Theme.Accent);
                    tag.SetBounds(width - tagWidth + 10, y + 4, tagWidth - 10, 20);
                    Controls.Add(tag);
                }
                else
                {
                    Label mark = Theme.Label("", Theme.Small, Theme.Faint);
                    mark.AutoSize = false; mark.TextAlign = ContentAlignment.MiddleRight;
                    mark.SetBounds(width - tagWidth + 4, y + 4, tagWidth - 4, 20);
                    Controls.Add(mark);
                    marks[o.Key] = mark;
                }
                y += RowPitch;
            }
            Height = y - (RowPitch - 28);
            if (help == null) Help.Set("Settings", "Select a setting to read what it does.");
            Fill();
            foreach (Opt o in options) atStart[o.Key] = store.Get(o.Key, o.Otherwise);
        }

        // Selections from the store; lists that cannot apply are greyed.
        public void Fill()
        {
            filling = true;
            foreach (Opt o in options)
            {
                ComboBox c = boxes[o.Key];
                int at = Array.IndexOf(o.Values, store.Get(o.Key, o.Otherwise));
                c.SelectedIndex = at < 0 ? Array.IndexOf(o.Values, o.Otherwise) : at;
            }
            // Lists that cannot apply are greyed (each where its card has it).
            string rt = Settings.RayTracing(store, card);
            Able("dlss", Settings.DlssUsable(store, card));
            Able("rr", Settings.RrUsable(store, card));
            Able("build", Settings.DiagThere());
            // (The picture options: the shade and the light are the lighting stand-in's, the smoothing native ray tracing's.)
            Able("shade", rt == "off");
            Able("ambient", rt == "off");
            Able("reflect", rt == "native");
            if (marks.Count > 0)
            {
                Dictionary<string, string> usual = Recommended.Defaults(store, card);
                foreach (Opt o in options)
                {
                    string d;
                    if (!usual.TryGetValue(o.Key, out d)) d = o.Otherwise;
                    bool same = store.Get(o.Key, o.Otherwise) == d;
                    marks[o.Key].Text = same ? "default" : "changed";
                    marks[o.Key].ForeColor = same ? Theme.Faint : Theme.Accent;
                }
            }
            filling = false;
        }

        void Able(string key, bool able)
        {
            ComboBox c;
            if (boxes.TryGetValue(key, out c)) c.Enabled = able;
        }

        // The options changed since this panel was made that need a restart.
        public int WaitingForRestart()
        {
            int n = 0;
            foreach (Opt o in options)
                if (!o.Live && atStart[o.Key] != store.Get(o.Key, o.Otherwise)) n++;
            return n;
        }

        void ShowHint(Opt o)
        {
            string more = "";
            if (o.Key == "dlss" && !Settings.DlssUsable(store, card) || o.Key == "framegen" && !Settings.DlssUsable(store, card) && store.Get("framegen", "0") != "lossless")
                more = Settings.SeriesS(store) ? " (Not with the Series S profile.)"
                    : !card.Nvidia && card.Gb > 0 ? " (No NVIDIA card found.)" : " (Set up NVIDIA's DLSS files first: Advanced, Folders.)";
            if (o.Key == "rr" && !Settings.RrUsable(store, card))
                more = !Settings.DlssUsable(store, card) || store.Get("dlss", "quality") == "off" ? " (Needs DLSS on.)"
                    : Settings.RayTracing(store, card) != "native" ? " (Needs Ray tracing on: RTX On, on a card with DirectX Raytracing 1.1.)"
                    : " (sl.dlss_d.dll and nvngx_dlssd.dll are not in the folder of NVIDIA's DLSS files.)";
            Help.Set(o.Label, o.Hint + more);
        }

        void OnPick(object sender, EventArgs e)
        {
            if (filling) return;
            ComboBox c = (ComboBox)sender;
            Opt o = (Opt)c.Tag;
            if (c.SelectedIndex < 0) return;
            store.Set(o.Key, o.Values[c.SelectedIndex]);
            // Frame generation of AMD's or Lossless Scaling's with DLSS Quality froze the development PC; with Balanced not.
            string fgNow = store.Get("framegen", "0"), dlssNow = store.Get("dlss", "quality");
            if (o.Key == "framegen" && (fgNow == "fsr" || fgNow == "lossless") && (dlssNow == "quality" || dlssNow == "dlaa")) store.Set("dlss", "balanced");
            // DLSS Frame Generation runs only with DLSS on (Settings.Environment_ sets it inside DLSS): choosing it turns DLSS on.
            if (o.Key == "framegen" && (fgNow == "1" || fgNow == "3" || fgNow == "4") && dlssNow == "off") store.Set("dlss", "quality");
            store.Save();
            Fill();
            ShowHint(o);
            if (Changed != null) Changed(o);
        }
    }

    // What the next start uses, as a row of rounded marks that wraps; the ones that say "off" are fainter.
    class Chips : Control
    {
        string[] items = new string[0];

        public Chips()
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            Font = Theme.Body; TabStop = false;
        }

        public void Set(string[] list) { items = list; Invalidate(); }

        protected override void OnPaint(PaintEventArgs e)
        {
            e.Graphics.Clear(Theme.Behind(Parent));
            int x = 0, y = 0, h = Theme.S(26), gapX = Theme.S(8), gapY = Theme.S(6), padX = Theme.S(12);
            TextFormatFlags flags = TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix;
            foreach (string item in items)
            {
                int wide = TextRenderer.MeasureText(e.Graphics, item, Font, new Size(int.MaxValue, h), TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix).Width + 2 * padX;
                if (x > 0 && x + wide > Width) { x = 0; y += h + gapY; }
                Rectangle r = new Rectangle(x, y, wide - 1, h - 1);
                Theme.FillRound(e.Graphics, r, h / 2, Theme.Panel, Theme.Border);
                bool off = item.EndsWith(" off", StringComparison.Ordinal) || item.IndexOf(" off ", StringComparison.Ordinal) >= 0;
                TextRenderer.DrawText(e.Graphics, item, Font, r, off ? Theme.Faint : Theme.Text, flags);
                x += wide + gapX;
            }
        }
    }

    // A starting point to pick (Presets): its name, what it sets and whom it is for; the one picked has the
    // accent's edge.
    class ChoiceCard : Control
    {
        public string Title = "", Body = "", Foot = "";
        bool picked;
        public bool Picked { get { return picked; } set { picked = value; Invalidate(); } }

        public ChoiceCard()
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw | ControlStyles.Selectable, true);
            TabStop = true; Cursor = Cursors.Hand;
        }

        protected override void OnGotFocus(EventArgs e) { Invalidate(); base.OnGotFocus(e); }
        protected override void OnLostFocus(EventArgs e) { Invalidate(); base.OnLostFocus(e); }
        protected override void OnMouseDown(MouseEventArgs e) { Focus(); base.OnMouseDown(e); }
        protected override bool IsInputKey(Keys key) { return key == Keys.Space || base.IsInputKey(key); }
        protected override void OnKeyDown(KeyEventArgs e) { if (e.KeyCode == Keys.Space) OnClick(EventArgs.Empty); base.OnKeyDown(e); }

        protected override void OnPaint(PaintEventArgs e)
        {
            Graphics g = e.Graphics;
            g.Clear(Theme.Behind(Parent));
            Rectangle box = new Rectangle(0, 0, Width - 1, Height - 1);
            Theme.FillRound(g, box, Theme.S(8), Theme.Surface, picked ? Theme.Accent : Focused ? Theme.BorderHot : Theme.Border);
            if (picked) Theme.FillRound(g, Rectangle.Inflate(box, -1, -1), Theme.S(7), Color.Empty, Theme.Accent);
            int p = Theme.S(14), foot = Theme.S(18), head = Theme.S(28);
            TextRenderer.DrawText(g, Title, Theme.Strong, new Rectangle(p, p, Width - 2 * p, head), Theme.Text, TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding);
            TextRenderer.DrawText(g, Body, Theme.Small, new Rectangle(p, p + head, Width - 2 * p, Height - 2 * p - head - foot), Theme.Dim, TextFormatFlags.NoPrefix | TextFormatFlags.WordBreak | TextFormatFlags.NoPadding);
            TextRenderer.DrawText(g, Foot, Theme.Small, new Rectangle(p, Height - p - foot, Width - 2 * p, foot), picked ? Theme.Accent : Theme.Faint, TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding | TextFormatFlags.Bottom);
        }
    }

    // The first start's three steps (the game folder, what this PC can do, a starting point) and, as the home
    // page's "Change settings", the third alone.
    class SetupForm : ScaledForm
    {
        readonly MainForm main;
        readonly Store store;
        readonly Card card;
        readonly bool presetsOnly;
        readonly Panel[] pages = new Panel[3];
        readonly Label step, title, lead, found, dlssValue;
        readonly TextBox gameBox;
        readonly Button dlssSetUp, back, next;
        readonly ChoiceCard[] cards = new ChoiceCard[Presets.Names.Length];
        int at;
        string picked;

        public SetupForm(MainForm main, Store store, Card card, bool presetsOnly)
        {
            this.main = main; this.store = store; this.card = card; this.presetsOnly = presetsOnly;
            Text = "DILIH";
            FormBorderStyle = FormBorderStyle.FixedDialog;
            MaximizeBox = false; MinimizeBox = false;
            StartPosition = FormStartPosition.CenterScreen;
            BackColor = Theme.Back;
            AutoScaleMode = AutoScaleMode.None;
            const int m = 24, wide = 660, top = 96, pageH = 236, pad = 18;
            step = Theme.Label("", Theme.Caption, Theme.Faint);
            step.Location = new Point(m + 1, 18);
            title = Theme.Label("", Theme.Head, Theme.Text);
            title.Location = new Point(m - 2, 32);
            lead = Theme.Label("", Theme.Small, Theme.Dim);
            lead.Location = new Point(m + 1, 68);
            for (int i = 0; i < pages.Length; i++)
            {
                pages[i] = new Panel();
                pages[i].BackColor = Theme.Back;
                pages[i].SetBounds(m, top, wide, pageH);
                pages[i].Visible = false;
            }
            // 1: the game folder.
            Section game = new Section("Your copy of the game");
            game.SetBounds(0, 0, wide, 112);
            gameBox = MainForm.PathRow(game, "Game folder", pad, 38, wide - 2 * pad, delegate { this.main.PickGame(this); Show_(); });
            found = Theme.Label("", Theme.Small, Theme.Dim);
            found.Location = new Point(pad + OptionsPanel.LabelWidth, 76);
            game.Controls.Add(found);
            pages[0].Controls.Add(game);
            // 2: what this PC can do.
            int width, height, hz;
            Recommended.Monitor(out width, out height, out hz);
            double ram = MemoryCheck.RamGb();
            Section pc = new Section("This PC");
            pc.SetBounds(0, 0, wide, 176);
            Fact(pc, 0, "Graphics card", card.Gb > 0 ? string.Format("{0}, {1:0.#} GB", card.Name, card.Gb) : "not found");
            Fact(pc, 1, "Ray tracing", Settings.NoRtHardware(card) ? "No ray-tracing hardware here: it stays off" : "Yes (DirectX Raytracing 1.1)");
            dlssValue = Fact(pc, 2, "DLSS", "");
            dlssSetUp = Theme.Button("Set up...", false);
            dlssSetUp.SetBounds(wide - pad - 92, 38 + 2 * 26 - 4, 92, 26);
            dlssSetUp.Click += delegate { this.main.PickStreamline(this); Show_(); };
            pc.Controls.Add(dlssSetUp);
            Fact(pc, 3, "Memory", ram > 0 ? string.Format("{0:0} GB of RAM", Math.Ceiling(ram)) : "not found");
            Fact(pc, 4, "Monitor", width > 0 ? string.Format("{0} x {1}{2}", width, height, hz > 1 ? ", " + hz + " Hz" : "") : "not found");
            Label dlssNote = Theme.Label("DLSS: NVIDIA does not let us ship its files. Download streamline-sdk-v2.14.16.zip from github.com/NVIDIA-RTX/Streamline/releases, unpack it, " +
                "then press \"Set up\" and choose the unpacked folder. You can skip this: the game then uses its own upscaling, and Advanced has the same button later.", Theme.Small, Theme.Dim);
            dlssNote.AutoSize = false;
            dlssNote.SetBounds(1, 184, wide - 2, 50);
            dlssNote.Visible = card.Rtx || card.Gb == 0;
            pages[1].Controls.AddRange(new Control[] { pc, dlssNote });
            // 3: a starting point.
            picked = presetsOnly ? Presets.Current(store, card) : Presets.For(card);
            int cardW = (wide - 2 * 10) / 3;
            for (int i = 0; i < cards.Length; i++)
            {
                string name = Presets.Names[i];
                ChoiceCard c = new ChoiceCard();
                c.Title = Presets.Title(name); c.Body = Presets.Text(name);
                c.Foot = name == Presets.For(card) ? "Chosen for this PC" : Presets.Whom(name);
                c.SetBounds(i * (cardW + 10), 0, cardW, 150);
                c.Click += delegate { picked = name; Show_(); };
                cards[i] = c;
                pages[2].Controls.Add(c);
            }
            Label rules = Theme.Label("All three: a 1440p picture in a borderless window, DLSS Quality with Ray Reconstruction on an NVIDIA RTX card, frame generation off, " +
                "and the textures as they are. Everything else, and every single setting, is under Advanced.", Theme.Small, Theme.Dim);
            rules.AutoSize = false;
            rules.SetBounds(1, 164, wide - 2, 50);
            pages[2].Controls.Add(rules);
            int by = top + pageH + 14;
            back = Theme.Button("Back", ButtonKind.Ghost);
            back.SetBounds(m, by + 2, 84, 32);
            back.Click += delegate { if (at == 0 || this.presetsOnly) Close(); else { at--; Show_(); } };
            next = Theme.Button("Next", true);
            next.SetBounds(m + wide - 140, by, 140, 36);
            next.Click += delegate
            {
                if (at < 2) { at++; Show_(); return; }
                if (picked != "custom" && picked != Presets.Current(this.store, this.card)) Presets.Apply(this.store, this.card, picked);
                DialogResult = DialogResult.OK;
                Close();
            };
            Controls.AddRange(new Control[] { step, title, lead, pages[0], pages[1], pages[2], back, next });
            ClientSize = new Size(wide + 2 * m, by + 36 + 18);
            AcceptButton = next;
            at = presetsOnly ? 2 : 0;
            Show_();
        }

        // A name and its value on the "This PC" card; the value's label.
        static Label Fact(Control host, int row, string name, string value)
        {
            Label n = Theme.Label(name, Theme.Body, Theme.Dim);
            n.Location = new Point(18, 38 + row * 26);
            Label v = Theme.Label(value, Theme.Body, Theme.Text);
            v.Location = new Point(18 + OptionsPanel.LabelWidth, 38 + row * 26);
            host.Controls.AddRange(new Control[] { n, v });
            return v;
        }

        // (For pictures of the steps: SelfTest.Shots.)
        public void Go(int to) { at = to; Show_(); }

        // The step in hand, from the settings as they are now.
        void Show_()
        {
            for (int i = 0; i < pages.Length; i++) pages[i].Visible = i == at;
            string exe = store.Get("game_exe", "");
            bool have = exe.Length > 0 && File.Exists(exe);
            step.Text = presetsOnly ? "SETTINGS" : string.Format("STEP {0} OF 3", at + 1);
            title.Text = at == 0 ? "Where is your copy of the game?" : at == 1 ? "What this PC can do" : "Choose a starting point";
            lead.Text = at == 0 ? "DILIH includes no game files. Choose the folder of your own copy (the folder with its .exe)."
                : at == 1 ? "Checked just now. Nothing is changed on the PC."
                : "You can change it any time. The frame rate differs from PC to PC: F3 in the game says what limits it on yours.";
            gameBox.Text = have ? Path.GetDirectoryName(exe) : "(not chosen yet)";
            found.Text = have ? "Found: " + Path.GetFileName(exe) : "";
            bool rtx = card.Rtx || card.Gb == 0;
            bool ready = Settings.StreamlineDir(store).Length > 0;
            dlssValue.Text = !rtx ? "Not on this card: the game's own upscaling is used"
                : !ready ? "Needs one download from NVIDIA"
                : Settings.RrFiles(store) ? "Ready, with Ray Reconstruction" : "Ready (no Ray Reconstruction files in that folder)";
            dlssSetUp.Visible = rtx;
            dlssSetUp.Text = ready ? "Change..." : "Set up...";
            for (int i = 0; i < cards.Length; i++) cards[i].Picked = Presets.Names[i] == picked;
            back.Text = presetsOnly ? "Cancel" : at == 0 ? "Close" : "Back";
            next.Text = presetsOnly ? "Use this" : at == 2 ? "Finish" : "Next";
            next.Enabled = at == 0 ? have : at < 2 || picked != "custom";
        }
    }

    // Checks without a window, for the build script and for reviews. --selftest <file>: the presets, the lists'
    // defaults and the home page's words against the product's rules; what fails is written to the file and the
    // exit code is 1. --shots <folder>: pictures of the windows (PNG), from an empty settings folder
    // (DILIH_LAUNCHER_DIR), shown off the screen.
    static class SelfTest
    {
        // No first-start steps, no background checks: the windows are only made to be drawn.
        public static bool Quiet;

        public static int Run(string file)
        {
            List<string> bad = new List<string>();
            Card big = Of("NVIDIA GeForce RTX 5080", 16), mid = Of("NVIDIA GeForce RTX 3080", 10), small = Of("NVIDIA GeForce RTX 3070", 8),
                amd = Of("AMD Radeon RX 7900 XT", 20), gtx = Of("NVIDIA GeForce GTX 1080 Ti", 11), none = Of("", 0);
            Check(bad, Presets.For(big, true) == "recommended", "16 GB with ray-tracing hardware: Recommended");
            Check(bad, Presets.For(amd, true) == "recommended", "an AMD card of 20 GB with ray-tracing hardware: Recommended (native DXR on capable cards)");
            Check(bad, Presets.For(mid, true) == "lighter", "10 GB: Lighter (Series S)");
            Check(bad, Presets.For(small, true) == "rtoff", "8 GB: ray tracing off");
            Check(bad, Presets.For(gtx, false) == "rtoff", "no ray-tracing hardware: ray tracing off");
            Check(bad, Presets.For(none, true) == "recommended", "no card found: the full preset");
            foreach (Card card in new Card[] { big, mid, small, amd, gtx, none })
                foreach (string name in Presets.Names)
                {
                    Dictionary<string, string> k = new Dictionary<string, string>();
                    foreach (KeyValuePair<string, string> p in Presets.Keys(name, card)) k[p.Key] = p.Value;
                    string what = name + " on " + (card.Name.Length > 0 ? card.Name : "no card") + ": ";
                    Check(bad, k["resolution"] == "1440" || k["resolution"] == "1440s", what + "a 1440p picture");
                    Check(bad, k["dlss"] == "quality" && k["rr"] == "on", what + "DLSS Quality with Ray Reconstruction");
                    Check(bad, k["framegen"] == "0", what + "frame generation off");
                    Check(bad, k["raytracing"] == (name == "rtoff" ? "off" : "on"), what + "ray tracing");
                    Check(bad, !k.ContainsKey("textures"), what + "the textures are left alone");
                    // A store holding a preset is that preset, and its marks say 1440p and no frame generation.
                    Store s = new Store();
                    foreach (KeyValuePair<string, string> p in k) s.Set(p.Key, p.Value);
                    Check(bad, Presets.Current(s, card) == name, what + "read back as itself");
                    string[] marks = Settings.Summary(s, card);
                    Check(bad, marks[0] == "1440p, borderless", what + "says 1440p, borderless (" + marks[0] + ")");
                    Check(bad, marks[5] == "Frame generation off", what + "says frame generation off");
                    Check(bad, marks[4] == (card.Gb >= 12 ? "Textures full" : "Textures one level down (card under 12 GB)"), what + "says what the textures are (" + marks[4] + ")");
                }
            // The lists' own defaults.
            List<Opt> all = new List<Opt>(Settings.Options(big));
            all.AddRange(Settings.PictureOptions());
            Dictionary<string, Opt> o = new Dictionary<string, Opt>();
            foreach (Opt x in all) o[x.Key] = x;
            Check(bad, o["resolution"].Otherwise == "1440", "the default picture is 1440p on Series X");
            Check(bad, o["resolution"].Values[o["resolution"].Values.Length - 1] == "4k", "the game's own output size is the last choice");
            foreach (string n in o["resolution"].Names) Check(bad, n.IndexOf("4K", StringComparison.OrdinalIgnoreCase) < 0 && n.IndexOf("2160", StringComparison.Ordinal) < 0, "no list names 4K: " + n);
            Check(bad, o["dlss"].Otherwise == "quality" && o["rr"].Otherwise == "on", "DLSS Quality with Ray Reconstruction by default");
            Check(bad, o["framegen"].Otherwise == "0", "frame generation off by default");
            Check(bad, o["screen"].Otherwise == "borderless", "borderless by default");
            Check(bad, o["textures"].Otherwise == "auto", "the textures' default is not a lower one");
            foreach (string v in o["mouse_sens"].Values) Check(bad, v != "0" && v != "off", "no mouse step turns mouse look off");
            foreach (Opt x in all) Check(bad, Array.IndexOf(x.Values, x.Otherwise) >= 0 && x.Values.Length == x.Names.Length, x.Key + ": its default is one of its choices");
            // An untouched install on a big card: nothing the rules forbid.
            string[] fresh = Settings.Summary(new Store(), big);
            Check(bad, fresh[0] == "1440p, borderless" && fresh[4] == "Textures full" && fresh[5] == "Frame generation off", "a new install on 16 GB: " + string.Join("; ", fresh));
            try { File.WriteAllLines(file, bad.ToArray()); }
            catch (Exception) { }
            return bad.Count == 0 ? 0 : 1;
        }

        static Card Of(string name, double gb)
        {
            Card c = new Card();
            c.Name = name; c.Gb = gb;
            return c;
        }

        static void Check(List<string> bad, bool ok, string what) { if (!ok) bad.Add("FAILED: " + what); }

        public static void Shots(string folder)
        {
            Quiet = true;
            Directory.CreateDirectory(folder);
            using (MainForm f = new MainForm(new string[0]))
            {
                Draw(f, Path.Combine(folder, "1-home.png"));
                f.ShowPage(true);
                Draw(f, Path.Combine(folder, "2-advanced.png"));
                for (int i = 0; i < 3; i++)
                    using (SetupForm steps = new SetupForm(f, f.Store_, f.Card_, false))
                    {
                        steps.Go(i);
                        Draw(steps, Path.Combine(folder, "3-first-start-" + (i + 1) + ".png"));
                    }
            }
        }

        // Shown far off the screen (a window has to be shown to lay itself out), drawn into a picture, closed.
        static void Draw(Form f, string file)
        {
            f.StartPosition = FormStartPosition.Manual;
            f.Location = new Point(-30000, -30000);
            f.ShowInTaskbar = false;
            f.Show();
            Application.DoEvents();
            using (Bitmap b = new Bitmap(f.Width, f.Height))
            {
                f.DrawToBitmap(b, new Rectangle(Point.Empty, f.Size));
                b.Save(file, System.Drawing.Imaging.ImageFormat.Png);
            }
            f.Hide();
        }
    }

    class LoadingForm : ScaledForm
    {
        readonly Label stage, detail, percent;
        readonly ProgressLine bar;
        readonly Button skip;
        public event Action Cancelled, Skipped;

        public LoadingForm()
        {
            Text = "DILIH";
            FormBorderStyle = FormBorderStyle.FixedDialog;
            MaximizeBox = false; MinimizeBox = false; ControlBox = false;
            StartPosition = FormStartPosition.CenterScreen;
            BackColor = Theme.Back;
            AutoScaleMode = AutoScaleMode.None;
            const int x = 28, w = 544;
            ClientSize = new Size(w + 2 * x, 262);
            Theme.Header(this, x, 22, "Getting ready", "");
            stage = Theme.Label("", Theme.Strong, Theme.Text);
            stage.Location = new Point(x - 2, 84);
            percent = new Label();
            percent.Font = Theme.Strong; percent.ForeColor = Theme.Accent; percent.BackColor = Theme.Back;
            percent.TextAlign = ContentAlignment.TopRight;
            percent.SetBounds(x + w - 70, 84, 70, 24);
            bar = new ProgressLine();
            bar.SetBounds(x, 114, w, 8);
            detail = new Label();
            detail.Font = Theme.Small; detail.ForeColor = Theme.Dim; detail.UseMnemonic = false;
            detail.SetBounds(x - 2, 134, w + 2, 68);
            Button cancel = Theme.Button("Cancel", false);
            cancel.SetBounds(x + w - 96, 210, 96, 32);
            cancel.Click += delegate { if (Cancelled != null) Cancelled(); };
            skip = Theme.Button("Skip: compile while playing", false);
            skip.SetBounds(x + w - 96 - 8 - 214, 210, 214, 32);
            skip.Visible = false;
            skip.Click += delegate { skip.Enabled = false; if (Skipped != null) Skipped(); };
            Controls.AddRange(new Control[] { stage, percent, bar, detail, skip, cancel });
            PreloadControls.Attach(this, x, 210);
        }

        // done < 0 or total <= 0: no known end (the bar runs to and fro).
        // The pipelines can be left to the run (it compiles what is missing while playing).
        public void CanSkip(bool can) { skip.Visible = can; skip.Enabled = can; }

        public void Show_(string stageText, string detailText, int done, int total)
        {
            stage.Text = stageText;
            detail.Text = detailText;
            if (total > 0 && done >= 0)
            {
                double share = Math.Min(done, total) / (double)total;
                bar.Set(share);
                percent.Text = ((int)Math.Floor(share * 100)).ToString() + "%";
            }
            else
            {
                bar.Set(-1);
                percent.Text = "";
            }
        }
    }

    // The settings while playing (F1).
    // The keyboard and mouse controls: %LOCALAPPDATA%\dilih\controls.txt. The game reads it
    // (DILIH_CONTROLS_FILE) when it starts and again within half a second of every change.
    // Lines "<function> <key> <key>" (virtual keys in hex, 0 for none), "mouse 0|1",
    // "sensitivity <x>", "invert_y 0|1", "deadzone <x>". A gamepad works beside them.
    class ControlSet
    {
        public static readonly string FilePath = Path.Combine(Store.Dir, "controls.txt");
        public static readonly string[] Names = {
            "menu", "view", "a", "b", "x", "y", "up", "down", "left", "right", "lb", "rb",
            "ls", "rs", "lt", "rt", "move_up", "move_down", "move_left", "move_right",
            "look_up", "look_down", "look_left", "look_right",
        };
        public static readonly string[] Labels = {
            "Menu (Start)", "View (Back)", "A", "B", "X", "Y", "D-pad up", "D-pad down", "D-pad left", "D-pad right",
            "Left bumper (LB)", "Right bumper (RB)", "Left stick click (LS)", "Right stick click (RS)",
            "Left trigger (LT)", "Right trigger (RT)", "Move forward", "Move back", "Move left", "Move right",
            "Look up", "Look down", "Look left", "Look right",
        };
        // The same as the game's own defaults (gameinput.rs, FUNCTIONS).
        static readonly int[] Defaults = {
            0x1B, 0, 0x09, 0, 0x0D, 0x20, 0x08, 0, 0x58, 0, 0x59, 0, 0x26, 0, 0x28, 0, 0x25, 0, 0x27, 0,
            0x51, 0, 0x45, 0, 0x46, 0x10, 0x48, 0x04, 0x5A, 0x02, 0x43, 0x01,
            0x57, 0, 0x53, 0, 0x41, 0, 0x44, 0, 0x49, 0, 0x4B, 0, 0x4A, 0, 0x4C, 0,
        };
        public readonly int[] Keys = new int[48];
        public bool Mouse = true;
        public double Sensitivity = 1.0;
        public bool InvertY;
        public double Deadzone = 0.2;

        public ControlSet() { Reset(); }

        public void Reset()
        {
            Array.Copy(Defaults, Keys, Keys.Length);
            Mouse = true; Sensitivity = 1.0; InvertY = false; Deadzone = 0.2;
        }

        public static ControlSet Load()
        {
            ControlSet c = new ControlSet();
            if (!File.Exists(FilePath)) return c;
            try
            {
                foreach (string line in File.ReadAllLines(FilePath))
                {
                    string[] w = line.Split(new char[] { ' ', '\t' }, StringSplitOptions.RemoveEmptyEntries);
                    if (w.Length < 2) continue;
                    double v;
                    if (w[0] == "mouse") c.Mouse = w[1] != "0";
                    else if (w[0] == "invert_y") c.InvertY = w[1] == "1";
                    else if (w[0] == "sensitivity" && double.TryParse(w[1], NumberStyles.Float, CultureInfo.InvariantCulture, out v)) c.Sensitivity = v;
                    else if (w[0] == "deadzone" && double.TryParse(w[1], NumberStyles.Float, CultureInfo.InvariantCulture, out v)) c.Deadzone = v;
                    else
                    {
                        int i = Array.IndexOf(Names, w[0]);
                        if (i < 0) continue;
                        for (int k = 0; k < 2; k++)
                        {
                            int key = 0;
                            if (k + 1 < w.Length) int.TryParse(w[k + 1], NumberStyles.HexNumber, CultureInfo.InvariantCulture, out key);
                            c.Keys[2 * i + k] = key & 0xFF;
                        }
                    }
                }
            }
            catch (IOException) { }
            return c;
        }

        public void Save()
        {
            StringBuilder b = new StringBuilder();
            for (int i = 0; i < Names.Length; i++)
                b.AppendFormat(CultureInfo.InvariantCulture, "{0} {1:X2} {2:X2}\n", Names[i], Keys[2 * i], Keys[2 * i + 1]);
            b.AppendFormat(CultureInfo.InvariantCulture, "mouse {0}\nsensitivity {1:0.##}\ninvert_y {2}\ndeadzone {3:0.##}\n",
                Mouse ? 1 : 0, Sensitivity, InvertY ? 1 : 0, Deadzone);
            try { Directory.CreateDirectory(Store.Dir); File.WriteAllText(FilePath, b.ToString()); }
            catch (IOException) { }
        }

        public static string KeyName(int vk)
        {
            switch (vk)
            {
                case 0: return "-";
                case 0x01: return "Mouse left";
                case 0x02: return "Mouse right";
                case 0x04: return "Mouse middle";
                case 0x05: return "Mouse side 1";
                case 0x06: return "Mouse side 2";
                case 0x08: return "Backspace";
                case 0x09: return "Tab";
                case 0x0D: return "Enter";
                case 0x10: return "Shift";
                case 0x11: return "Ctrl";
                case 0x12: return "Alt";
                case 0x14: return "Caps Lock";
                case 0x1B: return "Esc";
                case 0x20: return "Space";
                case 0x21: return "Page Up";
                case 0x22: return "Page Down";
                case 0x23: return "End";
                case 0x24: return "Home";
                case 0x25: return "Left";
                case 0x26: return "Up";
                case 0x27: return "Right";
                case 0x28: return "Down";
                case 0x2D: return "Insert";
                case 0x2E: return "Delete";
            }
            if ((vk >= 0x30 && vk <= 0x39) || (vk >= 0x41 && vk <= 0x5A)) return ((char)vk).ToString();
            if (vk >= 0x60 && vk <= 0x69) return "Num " + (vk - 0x60);
            if (vk >= 0x70 && vk <= 0x87) return "F" + (vk - 0x6F);
            return ((Keys)vk).ToString();
        }
    }

    // Keys and mouse buttons for each pad function, and the mouse's camera settings. Each change
    // is saved at once (a running game takes it within half a second).
    class ControlsForm : ScaledForm
    {
        readonly ControlSet set = ControlSet.Load();
        readonly Button[] cells = new Button[48];
        readonly Label hint;
        readonly CheckBox mouse, invert;
        readonly NumericUpDown sensitivity;
        Button listening;
        bool justBound;
        bool filling;   // (setting the boxes saves nothing)

        public ControlsForm(bool overGame)
        {
            Text = "DILIH controls";
            FormBorderStyle = FormBorderStyle.FixedDialog; MaximizeBox = false; MinimizeBox = false;
            ShowInTaskbar = false; TopMost = overGame; KeyPreview = true;
            StartPosition = FormStartPosition.CenterParent;
            BackColor = Theme.Back; ForeColor = Theme.Text; Font = Theme.Body;
            AutoScaleMode = AutoScaleMode.None;
            Label head = Theme.Label("Controls: keyboard and mouse", Theme.Head, Theme.Text);
            head.Location = new Point(24, 16);
            hint = Theme.Label("Click a key, then press a key or a mouse button for it. Delete clears it. A gamepad works beside these.", Theme.Small, Theme.Dim);
            hint.Location = new Point(26, 54);
            Controls.AddRange(new Control[] { head, hint });
            for (int i = 0; i < 24; i++)
            {
                int col = i / 12, row = i % 12;
                int x = 24 + col * 440, y = 84 + row * 32;
                Label l = Theme.Label(ControlSet.Labels[i], Theme.Body, Theme.Text);
                l.Location = new Point(x, y + 6);
                Controls.Add(l);
                for (int k = 0; k < 2; k++)
                {
                    Button b = Theme.Button("", false);
                    b.Height = 28; b.Width = 118;
                    b.Location = new Point(x + 170 + k * 126, y);
                    b.Tag = 2 * i + k;
                    b.Click += delegate(object sender, EventArgs e) { Clicked((Button)sender); };
                    b.MouseDown += delegate(object sender, MouseEventArgs e) { Pressed((Button)sender, e); };
                    cells[2 * i + k] = b;
                    Controls.Add(b);
                }
            }
            int my = 84 + 12 * 32 + 14;
            mouse = new CheckBox(); mouse.Text = "The mouse turns the camera (the cursor is hidden over the game)";
            mouse.AutoSize = true; mouse.ForeColor = Theme.Text; mouse.Location = new Point(26, my);
            mouse.CheckedChanged += delegate { if (filling) return; set.Mouse = mouse.Checked; set.Save(); };
            Label sl = Theme.Label("Sensitivity", Theme.Body, Theme.Text);
            sl.Location = new Point(26, my + 34);
            sensitivity = new NumericUpDown();
            sensitivity.DecimalPlaces = 1; sensitivity.Increment = 0.1m; sensitivity.Minimum = 0.1m; sensitivity.Maximum = 5m;
            sensitivity.Width = 70; sensitivity.Location = new Point(110, my + 31);
            sensitivity.BackColor = Theme.Panel; sensitivity.ForeColor = Theme.Text; sensitivity.BorderStyle = BorderStyle.FixedSingle;
            sensitivity.ValueChanged += delegate { if (filling) return; set.Sensitivity = (double)sensitivity.Value; set.Save(); };
            invert = new CheckBox(); invert.Text = "Invert vertical"; invert.AutoSize = true; invert.ForeColor = Theme.Text;
            invert.Location = new Point(210, my + 33);
            invert.CheckedChanged += delegate { if (filling) return; set.InvertY = invert.Checked; set.Save(); };
            Button defaults = Theme.Button("Defaults", false);
            defaults.Width = 120; defaults.Location = new Point(24 + 880 - 254, my + 26);
            defaults.Click += delegate { set.Reset(); set.Save(); Fill(); };
            Button done = Theme.Button("Done", true);
            done.Width = 120; done.Location = new Point(24 + 880 - 120, my + 26);
            done.Click += delegate { Close(); };
            Controls.AddRange(new Control[] { mouse, sl, sensitivity, invert, defaults, done });
            ClientSize = new Size(24 + 880 + 24, my + 26 + 34 + 20);
            Fill();
        }

        void Fill()
        {
            filling = true;
            for (int n = 0; n < 48; n++) cells[n].Text = ControlSet.KeyName(set.Keys[n]);
            mouse.Checked = set.Mouse;
            sensitivity.Value = Math.Max(sensitivity.Minimum, Math.Min(sensitivity.Maximum, (decimal)set.Sensitivity));
            invert.Checked = set.InvertY;
            filling = false;
        }

        void Clicked(Button b)
        {
            if (justBound) { justBound = false; return; }
            if (listening != null) listening.Text = ControlSet.KeyName(set.Keys[(int)listening.Tag]);
            listening = b;
            b.Text = "press a key...";
        }

        // While a key is being chosen, a mouse button pressed over it is the choice.
        void Pressed(Button b, MouseEventArgs e)
        {
            if (listening == null) return;
            int vk = e.Button == MouseButtons.Left ? 0x01 : e.Button == MouseButtons.Right ? 0x02 : e.Button == MouseButtons.Middle ? 0x04
                : e.Button == MouseButtons.XButton1 ? 0x05 : e.Button == MouseButtons.XButton2 ? 0x06 : 0;
            if (vk == 0) return;
            justBound = e.Button == MouseButtons.Left;
            Bind(vk);
        }

        void Bind(int vk)
        {
            int n = (int)listening.Tag;
            set.Keys[n] = vk;
            set.Save();
            listening.Text = ControlSet.KeyName(vk);
            listening = null;
            string also = "";
            for (int m = 0; m < 48; m++)
                if (vk != 0 && m != n && set.Keys[m] == vk) also += (also.Length > 0 ? ", " : "") + ControlSet.Labels[m / 2];
            hint.Text = also.Length > 0 ? ControlSet.KeyName(vk) + " is also: " + also + "." : "Saved.";
        }

        protected override bool ProcessCmdKey(ref Message msg, Keys keyData)
        {
            if (listening != null)
            {
                Keys k = keyData & System.Windows.Forms.Keys.KeyCode;
                if (k == System.Windows.Forms.Keys.F1 || k == System.Windows.Forms.Keys.F2)
                {
                    hint.Text = "F1 and F2 belong to the launcher (settings, frame capture).";
                    return true;
                }
                Bind(k == System.Windows.Forms.Keys.Delete ? 0 : (int)k & 0xFF);
                return true;
            }
            return base.ProcessCmdKey(ref msg, keyData);
        }
    }

    class MenuForm : ScaledForm
    {
        readonly OptionsPanel panel;
        readonly Label waiting;
        public event Action Back, Restart, Quit;
        public event Action<Opt> Changed;

        public MenuForm(Store store, Card card)
        {
            Text = "DILIH settings";
            FormBorderStyle = FormBorderStyle.None;
            ShowInTaskbar = false; TopMost = true; KeyPreview = true;
            StartPosition = FormStartPosition.Manual;
            BackColor = Theme.Back;
            AutoScaleMode = AutoScaleMode.None;
            const int m = 26, pad = 18, leftW = 560, gap = 12, helpW = 300, full = leftW + gap + helpW, top = 80;
            ClientSize = new Size(full + 2 * m, 520);
            Padding = new Padding(1);
            Theme.Header(this, m, 22, "Settings", "F1 or Esc: back to the game. The game keeps running behind this menu.");
            Section rows = new Section("Settings");
            panel = new OptionsPanel(store, card, true, leftW - 2 * pad);
            panel.Location = new Point(pad, 38);
            panel.Changed += delegate(Opt o) { Count(); if (Changed != null) Changed(o); };
            rows.Controls.Add(panel);
            rows.SetBounds(m, top, leftW, 38 + panel.Height + 18);
            panel.Help.Place(m + leftW + gap, top, helpW, rows.Height);
            int y = top + rows.Height + 12;
            waiting = Theme.Label("", Theme.Small, Theme.Accent);
            waiting.Location = new Point(m + 1, y);
            Label other = Theme.Label("Folders and extra switches: on the launcher's Advanced page, after quitting.", Theme.Small, Theme.Dim);
            other.Location = new Point(m + 1, y + 20);
            int by = y + 50;
            Button back = Theme.Button("Back to the game", true);
            back.SetBounds(m, by, 176, 40);
            back.Click += delegate { if (Back != null) Back(); };
            Button restart = Theme.Button("Restart the game", false);
            restart.SetBounds(m + full - 144 - 8 - 150, by + 4, 150, 32);
            restart.Click += delegate
            {
                if (Ask("Restart the game now?\n\nSettings marked \"after restart\" take effect. Progress since the title's last save is lost.") && Restart != null) Restart();
            };
            Button quit = Theme.Button("Quit the game", false);
            quit.SetBounds(m + full - 144, by + 4, 144, 32);
            quit.Click += delegate
            {
                if (Ask("Quit the game?\n\nProgress since the title's last save is lost.") && Quit != null) Quit();
            };
            Controls.AddRange(new Control[] { rows, panel.Help, waiting, other, back, restart, quit });
            ClientSize = new Size(full + 2 * m, by + 40 + 24);
            KeyDown += delegate(object sender, KeyEventArgs e) { if ((e.KeyCode == Keys.Escape || e.KeyCode == Keys.F1) && Back != null) Back(); };
            Paint += delegate(object sender, PaintEventArgs e)
            {
                using (Pen p = new Pen(Theme.Accent)) e.Graphics.DrawRectangle(p, 0, 0, Width - 1, Height - 1);
            };
            Count();
        }

        bool Ask(string text)
        {
            return MessageBox.Show(this, text, "DILIH", MessageBoxButtons.YesNo, MessageBoxIcon.Question, MessageBoxDefaultButton.Button2) == DialogResult.Yes;
        }

        void Count()
        {
            int n = panel.WaitingForRestart();
            waiting.Text = n == 0 ? "" : n == 1 ? "1 changed setting takes effect after a restart of the game." : n + " changed settings take effect after a restart of the game.";
        }

        public void Refill() { panel.Fill(); Count(); }
    }

    class MainForm : ScaledForm
    {
        readonly Store store = Store.Load();
        readonly Card card = Card.Detect();
        readonly string here = Path.GetDirectoryName(Application.ExecutablePath);
        readonly TextBox gameBox, streamlineBox, cacheBox, saveBox, extraBox;
        readonly Label status;
        // The home page (ShowNotice): the preset's name, what the next start uses, this PC and the game folder,
        // then what is wrong ("Problem:", in the problem colour) and what is worth knowing ("Note:").
        readonly Label presetName, machine, problems, notes;
        readonly Chips chips = new Chips();
        readonly Button rtOff, play, back;
        readonly ToolTip noticeTip = new ToolTip();
        // The two pages, of one size: only one is shown.
        readonly Panel home = new Panel(), advanced = new Panel();
        // The Advanced page's cards of lists, and the help card they share.
        readonly List<OptionsPanel> panels = new List<OptionsPanel>();
        readonly HelpPane help = new HelpPane();
        const int Pad = 18, GroupW = 536;
        public Store Store_ { get { return store; } }
        public Card Card_ { get { return card; } }
        readonly System.Windows.Forms.Timer watch = new System.Windows.Forms.Timer();

        LoadingForm loading;
        MenuForm menu;
        Process game;          // the running title
        Process tool;          // a preparing tool
        volatile bool cancelled;
        StreamWriter log;
        string logPath = "";
        IntPtr window = IntPtr.Zero;
        bool quitting;

        string DILIH { get { return Path.Combine(here, Settings.Diag(store) ? "dilih-diag.exe" : "dilih.exe"); } }

        readonly bool playAtOnce;
        readonly bool prepareOnly;

        // Arguments: --game <folder or executable> sets the game folder; --play starts at once
        // with the saved settings (for a shortcut that skips this window); --prepare translates the
        // shaders and compiles the pipelines with the saved settings, then closes without starting
        // the game.
        public MainForm(string[] args)
        {
            for (int n = 0; n < args.Length; n++)
            {
                if (args[n] == "--play") playAtOnce = true;
                else if (args[n] == "--prepare") { playAtOnce = true; prepareOnly = true; }
                else if (args[n] == "--game" && n + 1 < args.Length)
                {
                    string given = args[++n];
                    string exe = File.Exists(given) ? given : Directory.Exists(given) ? Settings.FindExecutable(given) : null;
                    if (exe != null) { store.Set("game_exe", Path.GetFullPath(exe)); store.Save(); }
                }
            }
            Text = "DILIH";
            FormBorderStyle = FormBorderStyle.FixedSingle;
            MaximizeBox = false;
            StartPosition = FormStartPosition.CenterScreen;
            BackColor = Theme.Back;
            AutoScaleMode = AutoScaleMode.None;
            // The layout, in pixels of a 96-DPI screen: a head, then one of two pages of the same size. Home: what
            // the next start uses, what is wrong or worth knowing, and Play. Advanced: every setting, in cards that
            // scroll, with the help card beside them.
            const int m = 24, w = GroupW - 2 * Pad, bar = 18, gap = 10, helpW = 284, full = GroupW + bar + gap + helpW, top = 76, pageH = 560;
            Theme.Header(this, m, 20, "DILIH", "Runs your own copy of the game. No game files are included.");
            Button logs = Theme.Button("Logs", ButtonKind.Ghost);
            logs.SetBounds(m + full - 56, 24, 56, 32);
            logs.Click += delegate { Directory.CreateDirectory(Store.LogDir); Process.Start("explorer.exe", "\"" + Store.LogDir + "\""); };
            Button shortcut = Theme.Button("Desktop shortcut", ButtonKind.Ghost);
            shortcut.SetBounds(logs.Left - 2 - 126, 24, 126, 32);
            // (A tester package's package.ini beside the launcher: its settings, once per package.)
            PackageDefaults.Apply(store, here, Settings.TinyCard(card));
            // (Legacy DXR is no longer a choice: a "legacy" saved by an earlier launcher or package is ray tracing on.)
            if (store.Get("raytracing", "") == "legacy") store.Set("raytracing", "on");
            // (The title's own output is never recommended: one auto-apply set itself goes back to the 1440p default.)
            if (store.Get("resolution", "") == "4k" && Recommended.Unchosen(store, "resolution")) Recommended.SetAuto(store, "resolution", "1440");
            // (An install the first auto-apply launcher set up: which of its values were auto-apply's.)
            if (store.Has("hw_signature") && !store.Has("auto_values") && store.Get("hw_signature", "") == Recommended.Signature(card))
                Recommended.AdoptMatching(store, card);
            // (The launcher's own first value on a card under 12 GB, a 1440p picture too: auto-apply may change it.)
            if (!store.Has("resolution") && card.Gb > 0 && card.Gb < 12) Recommended.SetAuto(store, "resolution", "1440s");
            if (!store.Has("dlss") && Settings.StreamlineDir(store).Length == 0) FindStreamline();

            // The Advanced page.
            advanced.BackColor = Theme.Back;
            advanced.SetBounds(m, top, full, pageH);
            advanced.Visible = false;
            Panel scroll = new Panel();
            scroll.BackColor = Theme.Back;
            scroll.AutoScroll = true;
            scroll.SetBounds(0, 0, GroupW + bar, pageH - 50);
            scroll.HandleCreated += delegate { Theme.DarkScroll(scroll); };
            help.Set("Advanced", "Every setting, in groups. Select one to read what it does. \"changed\" beside a list: it no longer holds this PC's default.");
            int y = Group(scroll, 0, "Picture", 0, "resolution", "raytracing", "dlss", "rr", "sharpen", "aniso", "lodbias", "reflect", "shade", "screen").Bottom + 12;
            y = Group(scroll, y, "Smoothness", 0, "fps", "framegen").Bottom + 12;
            y = Group(scroll, y, "Mouse and profile", 0, "mouse_sens", "mouse_invert", "profile").Bottom + 12;
            Section folders = new Section("Folders");
            gameBox = PathRow(folders, "Game", Pad, 38, w, delegate { PickGame(); });
            streamlineBox = PathRow(folders, "NVIDIA DLSS files", Pad, 38 + 34, w, delegate { PickStreamline(); });
            cacheBox = PathRow(folders, "Shader cache", Pad, 38 + 68, w, PickCache);
            saveBox = PathRow(folders, "Game saves", Pad, 38 + 102, w, PickSave);
            folders.SetBounds(0, y, GroupW, 38 + 102 + 28 + 18);
            scroll.Controls.Add(folders);
            y = folders.Bottom + 12;
            const int extraH = 50;
            Section testing = Group(scroll, y, "For testing (only if we ask)", extraH + 6, "ambient", "water", "textures", "log", "priority", "build");
            int ey = testing.Height - 18 - extraH;
            Label extraLabel = Theme.Label("Extra switches", Theme.Body, Theme.Text);
            extraLabel.Location = new Point(Pad, ey + 5);
            FieldBox extraField = new FieldBox(true);
            extraBox = extraField.Box;
            extraBox.ScrollBars = ScrollBars.Vertical;
            extraBox.Font = Theme.Mono;
            extraField.SetBounds(Pad + OptionsPanel.LabelWidth, ey, w - OptionsPanel.LabelWidth, extraH);
            extraBox.Text = store.Get("extra", "").Replace("\n", "\r\n");
            extraBox.Enter += delegate { help.Set("Extra switches", "One NAME=value a line, for example AMBIENT=0.6 (DILIH_ is put in front). The switches are described in the README and in the code where each is read. They override the lists above."); };
            extraBox.Leave += delegate { store.Set("extra", extraBox.Text.Replace("\r", "")); store.Save(); };
            testing.Controls.AddRange(new Control[] { extraLabel, extraField });
            help.Place(GroupW + bar + gap, 0, helpW, pageH - 50);
            // Looks at the card, the monitor, the RAM and the processor, and sets the lists (after asking).
            Button recommend = Theme.Button("This PC's defaults...", false);
            recommend.SetBounds(0, pageH - 36, 170, 32);
            recommend.Enter += delegate { help.Set("This PC's defaults", "Checks this PC (graphics card and its memory, monitor, RAM, processor threads) and proposes its defaults for the lists: a 1440p picture, ray tracing where the card has the hardware and the memory for it, DLSS Quality with Ray Reconstruction, frame generation off. Nothing changes before you agree. Rules from a few test PCs, not measurements on yours."); };
            recommend.Click += delegate
            {
                if (Recommended.Ask(this, store, card, false)) { FillAll(); ShowNotice(); status.Text = "This PC's defaults are set."; }
            };
            back = Theme.Button("Back", true);
            back.SetBounds(full - 140, pageH - 38, 140, 36);
            back.Click += delegate { ShowPage(false); };
            advanced.Controls.AddRange(new Control[] { scroll, help, recommend, back });

            // The home page.
            home.BackColor = Theme.Back;
            home.SetBounds(m, top, full, pageH);
            Section uses = new Section("This start uses");
            uses.SetBounds(0, 0, full, 152);
            presetName = Theme.Label("", Theme.Strong, Theme.Text);
            presetName.Location = new Point(Pad, 36);
            chips.SetBounds(Pad, 66, full - 2 * Pad, 58);
            machine = Theme.Label("", Theme.Small, Theme.Faint);
            machine.Location = new Point(Pad, 126);
            uses.Controls.AddRange(new Control[] { presetName, chips, machine });
            const int offW = 170;
            problems = NoticeLabel(Theme.Problem);
            problems.SetBounds(1, 164, full - offW - 14, 104);
            notes = NoticeLabel(Theme.Dim);
            notes.SetBounds(1, 276, full - offW - 14, 220);
            // Ray tracing off in one click, beside what may be wrong with it.
            rtOff = Theme.Button("Turn ray tracing off", false);
            rtOff.SetBounds(full - offW, 166, offW, 30);
            rtOff.Click += delegate
            {
                store.Set("raytracing", "off");
                store.Save();
                FillAll();
                ShowNotice();
                status.Text = "Ray tracing is off from the next start of the game. Change settings turns it on again.";
            };
            Button change = Theme.Button("Change settings", false);
            change.SetBounds(0, pageH - 40, 140, 34);
            change.Click += delegate
            {
                using (SetupForm f = new SetupForm(this, store, card, true))
                    if (f.ShowDialog(this) == DialogResult.OK) { FillAll(); ShowNotice(); status.Text = ""; }
            };
            Button more = Theme.Button("Advanced", ButtonKind.Ghost);
            more.SetBounds(change.Right + 6, pageH - 40, 92, 34);
            more.Click += delegate { ShowPage(true); };
            play = Theme.Button("Play", true);
            ((FlatButton)play).PlayMark = true;
            play.SetBounds(full - 180, pageH - 46, 180, 44);
            play.Click += delegate { Play(); };
            Button quit = Theme.Button("Close", ButtonKind.Ghost);
            quit.SetBounds(play.Left - 8 - 72, pageH - 40, 72, 32);
            quit.Click += delegate { Close(); };
            status = new Label();
            status.Font = Theme.Small; status.ForeColor = Theme.Dim; status.UseMnemonic = false;
            status.TextAlign = ContentAlignment.MiddleLeft; status.AutoEllipsis = true;
            status.SetBounds(more.Right + 12, pageH - 46, quit.Left - 12 - more.Right - 12, 44);
            // (A long status is cut with dots; the mouse over it shows all of it.)
            ToolTip whole = new ToolTip();
            status.TextChanged += delegate { whole.SetToolTip(status, status.Text); };
            shortcut.Click += delegate { status.Text = MakeShortcut() ? "A shortcut to this launcher is on the desktop." : "The shortcut could not be made."; };
            home.Controls.AddRange(new Control[] { uses, problems, notes, rtOff, change, more, status, quit, play });
            Controls.AddRange(new Control[] { home, advanced, shortcut, logs });
            ClientSize = new Size(full + 2 * m, top + pageH + 18);
            AcceptButton = play;
            ActiveControl = play;
            watch.Interval = 40;
            watch.Tick += delegate { Watch(); };
            Shown += delegate { FirstStart(); };
            FormClosing += delegate(object sender, FormClosingEventArgs e)
            {
                store.Set("extra", extraBox.Text.Replace("\r", ""));
                store.Save();
                if (game != null && !quitting) { e.Cancel = true; Hide(); }
            };
            ShowPaths();
            FillAll();
            ShowNotice();
            if (SelfTest.Quiet) return;
            // Desktop RAM under its speed, the game's archives and the update check (Checks.cs), in the background.
            string gameExe = store.Get("game_exe", "");
            bool updateCheck = store.Get("update_check", "1") != "0" && Environment.GetEnvironmentVariable("DILIH_UPDATE_CHECK") != "0"
                && !Regex.IsMatch(store.Get("extra", ""), @"(?m)^\s*DILIH_UPDATE_CHECK\s*=\s*0\s*$");
            StartChecks.Begin(DILIH, here, gameExe.Length > 0 ? Path.GetDirectoryName(gameExe) : "", updateCheck, delegate { Ui(ShowNotice); });
            Shown += delegate { ShowNotice(); };
        }

        // A card of the Advanced page: the lists of `keys`, with the shared help card. `more`: room under them.
        Section Group(Control host, int y, string title, int more, params string[] keys)
        {
            Section s = new Section(title);
            OptionsPanel p = new OptionsPanel(store, card, false, GroupW - 2 * Pad, Settings.Pick(card, keys), help);
            p.Location = new Point(Pad, 38);
            p.Changed += delegate(Opt o) { FillAll(); ShowNotice(); };
            panels.Add(p);
            s.Controls.Add(p);
            s.SetBounds(0, y, GroupW, 38 + p.Height + 18 + more);
            host.Controls.Add(s);
            return s;
        }

        // Every card's lists from the settings (a list of one card can grey a list of another).
        void FillAll()
        {
            foreach (OptionsPanel p in panels) p.Fill();
        }

        // Home, or Advanced.
        public void ShowPage(bool all)
        {
            if (!all)
            {
                store.Set("extra", extraBox.Text.Replace("\r", ""));
                ShowNotice();
            }
            advanced.Visible = all;
            home.Visible = !all;
            AcceptButton = all ? back : play;
        }

        static Label NoticeLabel(Color ink)
        {
            Label l = new Label();
            l.Font = Theme.Small; l.ForeColor = ink; l.BackColor = Color.Transparent; l.UseMnemonic = false;
            l.AutoEllipsis = true;
            return l;
        }

        // The home page for the settings now: the preset's name and what the next start uses (Settings.Summary),
        // then what is wrong on this PC with them, each line with "Problem:" in front and in the problem colour
        // (ray tracing with its one-click fix beside it), then what is worth knowing, "Note:". Nothing here
        // blocks Play.
        void ShowNotice()
        {
            string preset = Presets.Current(store, card);
            presetName.Text = Presets.Title(preset) + (preset == "custom" || preset == Presets.For(card) ? "" : "   (this PC's default: " + Presets.Title(Presets.For(card)) + ")");
            chips.Set(Settings.Summary(store, card));
            string exe = store.Get("game_exe", "");
            machine.Text = (card.Gb > 0 ? string.Format("{0}, {1:0.#} GB", card.Name, card.Gb) : "Graphics card not found")
                + "     " + (exe.Length > 0 ? Path.GetDirectoryName(exe) : "No game folder yet");
            bool rt = store.Get("raytracing", Settings.RtDefault(card)) != "off";
            List<string> wrong = MemoryCheck.Notices(rt), known = new List<string>();
            // (#48) Ray tracing on a card under 10 GB: the card's memory runs out, the driver pages it, a few fps.
            // On a 6 GB card there is no room for it at all.
            if (rt && Settings.TinyCard(card))
                wrong.Insert(0, string.Format("Ray tracing with {0:0} GB of card memory: this card has no room for it (a few fps once its memory runs out). Turn it off.", card.Gb));
            else if (rt && Settings.SmallCard(card))
                wrong.Insert(0, string.Format("Ray tracing with {0:0} GB of card memory: once the card's memory runs out it falls to 2-3 fps. Off is the default for cards under 10 GB.", card.Gb));
            // DLSS Frame Generation chosen: what it needs that this PC or these settings lack.
            string fg = store.Get("framegen", "0");
            if (fg == "1" || fg == "3" || fg == "4")
            {
                if (Recommended.GpuScheduling() == 0)
                    wrong.Add("Frame generation needs Windows' hardware-accelerated GPU scheduling, which is off: Settings, System, Display, Graphics, Change default graphics settings, turn it on and restart Windows.");
                if (store.Get("dlss", "quality") == "off" || !Settings.DlssUsable(store, card))
                    wrong.Add("Frame generation needs DLSS on and NVIDIA's DLSS files set up; without them it stays off.");
            }
            if (rt) known.Add("Ray tracing can drop to a few fps in some areas on some PCs (being fixed). If it does, turn it off.");
            if (card.Rtx && Settings.StreamlineDir(store).Length == 0)
                known.Add("DLSS is not set up, so the game's own upscaling is used: Advanced, Folders, NVIDIA DLSS files (one download from NVIDIA).");
            // A card without mesh shaders: the layer's mesh fallback draws the world.
            if (Dxr.NoMeshShaders())
                known.Add("This card has no mesh shaders: the world is drawn another way (the mesh fallback: slower, not yet tested on such a card).");
            known.AddRange(StartChecks.Lines());
            problems.Text = Said("Problem: ", wrong);
            notes.Text = Said("Note: ", known);
            // (No problem: the notes move up into its place.)
            problems.Visible = wrong.Count > 0;
            notes.Top = wrong.Count > 0 ? problems.Bottom + Theme.S(8) : problems.Top;
            rtOff.Visible = rt;
            noticeTip.SetToolTip(problems, problems.Text);
            noticeTip.SetToolTip(notes, notes.Text);
        }

        static string Said(string before, List<string> lines)
        {
            StringBuilder text = new StringBuilder();
            foreach (string line in lines) text.Append(before).Append(line).Append("\n\n");
            return text.ToString().TrimEnd();
        }

        public static TextBox PathRow(Control host, string label, int x, int y, int w, Action pick)
        {
            Label l = Theme.Label(label, Theme.Body, Theme.Text);
            l.Location = new Point(x, y + 5);
            FieldBox field = new FieldBox(false);
            field.Box.ReadOnly = true;
            field.SetBounds(x + OptionsPanel.LabelWidth, y, w - OptionsPanel.LabelWidth - 92, 28);
            Button b = Theme.Button("Change...", false);
            b.SetBounds(x + w - 84, y, 84, 28);
            b.Click += delegate { pick(); };
            host.Controls.AddRange(new Control[] { l, field, b });
            return field.Box;
        }

        void ShowPaths()
        {
            string exe = store.Get("game_exe", "");
            gameBox.Text = exe.Length > 0 ? Path.GetDirectoryName(exe) : "(not set)";
            string sl = Settings.StreamlineDir(store);
            streamlineBox.Text = sl.Length > 0 ? sl : "(not set up: no DLSS)";
            string cache = Settings.CacheDir(store);
            cacheBox.Text = cache.Length > 0 ? cache : "(default: " + Settings.DefaultCacheDir + ")";
            string save = Settings.SaveDir(store);
            saveBox.Text = save.Length > 0 ? save : "(the profile's own saves)";
        }

        // A folder of game saves to play from (a copy of a save kept for a scene, another player's): the game
        // reads and writes its saves and settings there. Cancel, then Yes, goes back to the profile's own.
        void PickSave()
        {
            using (FolderBrowserDialog d = new FolderBrowserDialog())
            {
                d.Description = "A game save folder to play from (the game's saves and settings are read from and written to it; keep a copy if it matters). Cancel to keep the current one or go back to the profile's own saves.";
                d.ShowNewFolderButton = false;
                string current = Settings.SaveDir(store);
                if (current.Length > 0) d.SelectedPath = current;
                if (d.ShowDialog(this) != DialogResult.OK)
                {
                    if (current.Length > 0 && MessageBox.Show(this, "Go back to the profile's own saves?", "DILIH", MessageBoxButtons.YesNo) == DialogResult.Yes)
                    {
                        store.Set("save_dir", "");
                        store.Save();
                        ShowPaths();
                    }
                    return;
                }
                store.Set("save_dir", Path.GetFullPath(d.SelectedPath));
                store.Save();
                ShowPaths();
            }
        }

        void FirstStart()
        {
            if (SelfTest.Quiet) return;
            if (!File.Exists(DILIH))
            {
                status.Text = "dilih.exe is not beside this launcher. Keep the files of the release together.";
                return;
            }
            string exe = store.Get("game_exe", "");
            if (exe.Length == 0 || !File.Exists(exe))
            {
                // The game folder, what this PC can do, a starting point. (Closed early: Play asks for the folder.)
                using (SetupForm f = new SetupForm(this, store, card, false)) f.ShowDialog(this);
                ShowPaths();
                FillAll();
                ShowNotice();
            }
            if (store.Get("shortcut_made", "0") != "1" && File.Exists(store.Get("game_exe", "")))
            {
                if (MakeShortcut()) status.Text = "A shortcut to this launcher was put on the desktop.";
                store.Set("shortcut_made", "1");
                store.Save();
            }
            // At the first start that has a game folder, and again whenever the hardware changed (a new card,
            // more RAM, another monitor): the settings for this PC are set by themselves, no question asked
            // (owner, 2026-12-02: "auto apply based on specs"), but only the settings nobody chose
            // (Recommended.Unchosen): what a package's Apply-<card>-Settings.cmd wrote, what was picked in the lists
            // and what an older launcher kept stays, also on new hardware. "Recommended settings" shows the
            // reasons and sets them all, asking first.
            string signature = Recommended.Signature(card);
            string known = store.Get("hw_signature", "");
            if (!playAtOnce && File.Exists(store.Get("game_exe", "")) && known != signature)
            {
                store.Set("recommended_asked", "1");   // (older launchers: nothing to ask)
                store.Set("hw_signature", signature);
                int kept;
                string summary = Recommended.Apply(store, card, out kept);
                string yours = kept == 0 ? "" : string.Format(" {0} of your settings kept (Recommended settings shows the suggestions).", kept);
                if (summary != null)
                {
                    FillAll();
                    ShowNotice();
                    status.Text = (known.Length > 0 ? "New hardware: settings set for " : "Settings set for ") + summary + "." + yours;
                }
                else if (kept > 0) status.Text = yours.Trim();
            }
            if (playAtOnce && File.Exists(store.Get("game_exe", ""))) Play();
        }

        public void PickGame(IWin32Window over = null)
        {
            while (true)
            {
                using (FolderBrowserDialog d = new FolderBrowserDialog())
                {
                    d.Description = "The folder that holds your own copy of the title (the folder with its .exe).";
                    d.ShowNewFolderButton = false;
                    string now = store.Get("game_exe", "");
                    if (now.Length > 0) d.SelectedPath = Path.GetDirectoryName(now);
                    if (d.ShowDialog(over ?? this) != DialogResult.OK) return;
                    string exe = Settings.FindExecutable(d.SelectedPath);
                    if (exe != null)
                    {
                        store.Set("game_exe", exe);
                        store.Save();
                        ShowPaths();
                        ShowNotice();
                        status.Text = "";
                        return;
                    }
                    if (MessageBox.Show(over ?? this, "The title's executable was not found in\n" + d.SelectedPath + "\n(nor one folder below). Choose another folder?", "DILIH", MessageBoxButtons.RetryCancel, MessageBoxIcon.Warning) != DialogResult.Retry) return;
                }
            }
        }

        // The folder of sl.interposer.dll: the folder given, or below it (an SDK's bin\x64).
        static string InterposerFolder(string folder, int depth)
        {
            try
            {
                if (File.Exists(Path.Combine(folder, "sl.interposer.dll"))) return folder;
                if (depth == 0) return null;
                foreach (string sub in Directory.GetDirectories(folder))
                {
                    string name = Path.GetFileName(sub).ToLowerInvariant();
                    if (name == "development" || name == "arm64" || name == "x86") continue;   // unsigned or other builds
                    string found = InterposerFolder(sub, depth - 1);
                    if (found != null) return found;
                }
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
            return null;
        }

        void FindStreamline()
        {
            foreach (string guess in new string[] { Environment.GetEnvironmentVariable("DILIH_STREAMLINE_DIR"), Path.Combine(here, "streamline") })
            {
                if (string.IsNullOrEmpty(guess) || !Directory.Exists(guess)) continue;
                string found = InterposerFolder(guess, 3);
                if (found != null) { store.Set("streamline_dir", found); return; }
            }
        }

        // The folder of the translated shaders and pipelines (several GB): another drive when C: is full.
        void PickCache()
        {
            using (FolderBrowserDialog d = new FolderBrowserDialog())
            {
                d.Description = "A folder for DILIH's caches (translated shaders, pipelines: several GB). They are made again there on the next start (once). The old folder (" + Settings.DefaultCacheDir + " unless changed before) can then be deleted by hand. Choose the default folder to go back.";
                d.ShowNewFolderButton = true;
                if (d.ShowDialog(this) != DialogResult.OK) return;
                string chosen = Path.GetFullPath(d.SelectedPath);
                bool isDefault = string.Equals(chosen.TrimEnd(Path.DirectorySeparatorChar), Settings.DefaultCacheDir.TrimEnd(Path.DirectorySeparatorChar), StringComparison.OrdinalIgnoreCase);
                store.Set("cache_dir", isDefault ? "" : chosen);
                store.Save();
                ShowPaths();
            }
        }

        public void PickStreamline(IWin32Window over = null)
        {
            using (FolderBrowserDialog d = new FolderBrowserDialog())
            {
                d.Description = "The folder of NVIDIA's Streamline SDK (the one you downloaded from NVIDIA and unpacked; its bin\\x64 holds sl.interposer.dll).";
                d.ShowNewFolderButton = false;
                if (d.ShowDialog(over ?? this) != DialogResult.OK) return;
                string found = InterposerFolder(d.SelectedPath, 3);
                if (found == null)
                {
                    MessageBox.Show(over ?? this, "No sl.interposer.dll in that folder or below it.", "DILIH", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                    return;
                }
                store.Set("streamline_dir", found);
                if (store.Get("dlss", "off") == "off")
                {
                    // ("Off" only for want of the folder: the launcher's own value becomes this PC's recommendation.)
                    if (Recommended.Unchosen(store, "dlss")) Recommended.SetAuto(store, "dlss", Recommended.Pick(store, card, "dlss", "quality"));
                    else store.Set("dlss", "quality");
                }
                store.Save();
                ShowPaths();
                FillAll();
                ShowNotice();
            }
        }

        bool MakeShortcut()
        {
            try
            {
                string path = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory), "DILIH.lnk");
                IShellLinkW link = (IShellLinkW)new ShellLinkObject();
                link.SetPath(Application.ExecutablePath);
                link.SetWorkingDirectory(here);
                link.SetDescription("DILIH launcher");
                ((System.Runtime.InteropServices.ComTypes.IPersistFile)link).Save(path, false);
                return true;
            }
            catch (Exception) { return false; }
        }

        // ---- preparing and starting ----

        void Play()
        {
            if (game != null || loading != null) return;
            store.Set("extra", extraBox.Text.Replace("\r", ""));
            store.Save();
            if (!File.Exists(DILIH)) { status.Text = "dilih.exe is not beside this launcher."; return; }
            string exe = store.Get("game_exe", "");
            if (exe.Length == 0 || !File.Exists(exe)) { PickGame(); exe = store.Get("game_exe", ""); if (exe.Length == 0 || !File.Exists(exe)) return; }
            string memory = MemoryCheck.Warning();
            if (memory != null && MessageBox.Show(this, memory, "DILIH", MessageBoxButtons.YesNo, MessageBoxIcon.Warning, MessageBoxDefaultButton.Button2) != DialogResult.Yes) return;
            bool fetchD3d12 = D3d12Check.Missing(here);
            if (fetchD3d12 && MessageBox.Show(this, D3d12Check.Question, "DILIH", MessageBoxButtons.YesNo, MessageBoxIcon.Question) != DialogResult.Yes)
            {
                status.Text = "On Windows 10 the game needs Microsoft's Direct3D 12 runtime beside dilih.exe.";
                return;
            }
            Dictionary<string, string> env = Settings.Environment_(store, card);
            env["DILIH_GAME_DIR"] = Path.GetDirectoryName(exe);
            string console = Settings.SeriesS(store) ? "series-s" : "series-x";
            cancelled = false;
            loading = new LoadingForm();
            loading.Skipped += delegate { EndProcess(tool); };
            loading.Cancelled += delegate { cancelled = true; EndProcess(tool); EndProcess(game); };
            loading.Show();
            Hide();
            Thread t = new Thread(delegate() { Prepare(exe, console, env, fetchD3d12); });
            t.IsBackground = true;
            t.Start();
        }

        void Ui(Action a)
        {
            try { if (IsHandleCreated) BeginInvoke(a); }
            catch (InvalidOperationException) { }
        }

        void Stage(string stage, string detail, int done, int total)
        {
            Ui(delegate { if (loading != null) loading.Show_(stage, detail, done, total); });
        }

        // (Worker thread.) Shaders, pipelines, then the title.
        void Prepare(string exe, string console, Dictionary<string, string> env, bool fetchD3d12)
        {
            try
            {
                Directory.CreateDirectory(Store.LogDir);
                if (fetchD3d12)
                {
                    Stage("Fetching Microsoft's Direct3D 12 runtime", "Windows 10 needs it: about 20 MB from nuget.org, once.", -1, 0);
                    int got = RunTool("get-d3d12", env, Path.Combine(Store.LogDir, "get-d3d12.log"), delegate(string line) { });
                    if (cancelled) { Ui(delegate { BackToLauncher("Cancelled."); }); return; }
                    if (got != 0 || D3d12Check.Missing(here)) { Ui(delegate { BackToLauncher("Microsoft's Direct3D 12 runtime could not be fetched (see get-d3d12.log under Logs)."); }); return; }
                }
                Dictionary<string, string> toolEnv = new Dictionary<string, string>(env, StringComparer.OrdinalIgnoreCase);
                // The tools cannot ask the card as a run does: NVIDIA and Intel cards run waves of
                // 32 lanes, AMD cards the console's 64.
                if (!card.Amd) toolEnv["DILIH_HOST_WAVE"] = "32";
                // The loading window's CPU-load presets and Pause (Checks.cs).
                PreloadControls.Reset();
                toolEnv["DILIH_PRELOAD_GATE"] = PreloadControls.GateFile;
                FileInfo layer = new FileInfo(DILIH);
                List<string> parts = new List<string>();
                foreach (KeyValuePair<string, string> p in toolEnv)
                    if (Array.IndexOf(Settings.NotOfShaders, p.Key.ToUpperInvariant()) < 0) parts.Add(p.Key + "=" + p.Value);
                parts.Sort(StringComparer.Ordinal);
                string stamp = layer.Length + " " + layer.LastWriteTimeUtc.Ticks + " " + Path.GetDirectoryName(exe) + " " + string.Join(" ", parts.ToArray());
                string stampFile = Path.Combine(Store.Dir, "prepared.txt");
                string before = File.Exists(stampFile) ? File.ReadAllText(stampFile) : "";
                string prepLog = Path.Combine(Store.LogDir, "prepare.log");
                File.WriteAllText(prepLog, "");
                DateTime began = DateTime.Now;
                if (before != stamp)
                {
                    int total = 0;
                    int.TryParse(store.Get("shader_total", "0"), out total);
                    // The title 1.0.2.1 has 25,758 (before a first pass has counted them here).
                    if (total == 0) total = 25758;
                    int last = 0;
                    Stage("Translating the title's shaders", "Once per version of DILIH and set of switches: a few minutes.", -1, 0);
                    int code = RunTool("shaders \"" + Path.GetDirectoryName(exe) + "\"", toolEnv, prepLog, delegate(string line)
                    {
                        Match m = Regex.Match(line, @"^(\d+) shaders in the cache");
                        if (!m.Success) return;
                        last = int.Parse(m.Groups[1].Value);
                        Stage("Translating the title's shaders", string.Format("{0:N0} shaders done, {1:0} s. Once per version of DILIH and set of switches.", last, (DateTime.Now - began).TotalSeconds), last, total);
                    });
                    if (cancelled) { Ui(delegate { BackToLauncher("Cancelled."); }); return; }
                    if (code != 0) { Ui(delegate { BackToLauncher("The shaders could not be translated (see prepare.log under Logs). Is the game folder right?"); }); return; }
                    File.WriteAllText(stampFile, stamp);
                    // (A pass that left out files finished before counts fewer: the largest count stays.)
                    if (last > total) { int t = last; Ui(delegate { store.Set("shader_total", t.ToString()); store.Save(); }); }
                }
                began = DateTime.Now;
                Stage("Compiling pipelines", "Every pipeline the title created, those earlier runs drew with first. Seconds; much longer after an update of DILIH or of the graphics driver.", -1, 0);
                int known = -1;
                Ui(delegate { if (loading != null) loading.CanSkip(true); });
                // DILIH_WARM_USED_ONLY=1: only the pipelines earlier runs drew with (else every one the title created).
                string usedOnly;
                string ahead = "";
                RunTool(toolEnv.TryGetValue("DILIH_WARM_USED_ONLY", out usedOnly) && usedOnly == "1" ? "warm --used" : "warm", toolEnv, prepLog, delegate(string line)
                {
                    Match k = Regex.Match(line, @"^(\d+) pipelines known");
                    if (k.Success) known = int.Parse(k.Groups[1].Value);
                    // (Said by `dilih warm` before it starts: a stopped warm-up it goes on from, its estimate.)
                    if (line.StartsWith("resuming: ", StringComparison.Ordinal)) ahead = "Going on where the last warm-up stopped. " + ahead;
                    Match est = Regex.Match(line, @"^estimate: about (\d+) min on \d+ processes and about ([\d.]+) GB");
                    if (est.Success)
                    {
                        ahead += string.Format("Estimate: about {0} min, {1} GB of disk. ", est.Groups[1].Value, est.Groups[2].Value);
                        Stage("Compiling pipelines", ahead, -1, 0);
                    }
                    Match m = Regex.Match(line, @"^(\d+) of (\d+), ");
                    if (!m.Success) return;
                    int done = int.Parse(m.Groups[1].Value), all = int.Parse(m.Groups[2].Value);
                    double spent = (DateTime.Now - began).TotalSeconds;
                    double left = done > 0 ? spent * (all - done) / done : 0;
                    string rest = left >= 90 ? string.Format("about {0:0} minutes left", left / 60) : string.Format("about {0:0} s left", left);
                    string slow = left >= 600 ? " The graphics driver is compiling them anew (after an update, or the first time from this folder). Skip starts the game now; they are then compiled as scenes need them, with a slow picture at first." : "";
                    Stage("Compiling pipelines", ahead + string.Format("{0:N0} of {1:N0}, {2}.", done, all, rest) + slow, done, all);
                });
                Ui(delegate { if (loading != null) loading.CanSkip(false); });
                if (cancelled) { Ui(delegate { BackToLauncher("Cancelled."); }); return; }
                if (prepareOnly)
                {
                    Ui(delegate { if (loading != null) { loading.Close(); loading = null; } Application.Exit(); });
                    return;
                }
                Stage("Starting the title", known == 0
                    ? "First run on this PC: every scene compiles its pipelines the first time it is shown. The first scene keeps the loading picture while they are made (up to two minutes); later ones can be slow and miss objects for about a minute. This is remembered; the next start compiles them here, ahead. F1 in the game (or View and Menu held a second on a pad): DILIH's settings menu."
                    : "The window appears in about half a minute. F1 in the game (or View and Menu held a second on a pad): what is on, DILIH's settings and a report bundle. F3: the stats on the screen.", -1, 0);
                Ui(delegate { Start(exe, console, env); });
            }
            catch (Exception e)
            {
                string text = Friendly.Explain(e);
                Ui(delegate { BackToLauncher("Could not prepare: " + text); });
            }
        }

        static ProcessStartInfo Info(string exe, string arguments, string folder, Dictionary<string, string> env)
        {
            ProcessStartInfo i = new ProcessStartInfo(exe, arguments);
            i.UseShellExecute = false; i.CreateNoWindow = true;
            i.RedirectStandardOutput = true; i.RedirectStandardError = true;
            i.StandardOutputEncoding = Encoding.UTF8; i.StandardErrorEncoding = Encoding.UTF8;
            i.WorkingDirectory = folder;
            // Switches left over in this session do not reach the run.
            List<string> old = new List<string>();
            foreach (System.Collections.DictionaryEntry e in i.EnvironmentVariables)
                if (e.Key.ToString().StartsWith("DILIH_", StringComparison.OrdinalIgnoreCase)) old.Add(e.Key.ToString());
            foreach (string k in old) i.EnvironmentVariables.Remove(k);
            foreach (KeyValuePair<string, string> p in env) i.EnvironmentVariables[p.Key] = p.Value;
            return i;
        }

        int RunTool(string arguments, Dictionary<string, string> env, string logFile, Action<string> line)
        {
            object gate = new object();
            using (StreamWriter w = new StreamWriter(logFile, true, new UTF8Encoding(false)))
            using (Process p = new Process())
            {
                w.AutoFlush = true;
                p.StartInfo = Info(DILIH, arguments, here, env);
                DataReceivedEventHandler on = delegate(object sender, DataReceivedEventArgs e)
                {
                    if (e.Data == null) return;
                    lock (gate) { w.WriteLine(e.Data); }
                    line(e.Data);
                };
                p.OutputDataReceived += on;
                p.ErrorDataReceived += on;
                lock (gate) { w.WriteLine("> dilih.exe " + arguments); }
                p.Start();
                tool = p;
                p.BeginOutputReadLine(); p.BeginErrorReadLine();
                p.WaitForExit();
                tool = null;
                return p.ExitCode;
            }
        }

        // Ends a tool or the game. The processes `dilih warm` starts end by themselves at their
        // next line once the one that started them is gone.
        static void EndProcess(Process p)
        {
            if (p == null) return;
            try
            {
                if (p.HasExited) return;
                p.Kill();
                p.WaitForExit(5000);
            }
            catch (Exception) { }
        }

        void Start(string exe, string console, Dictionary<string, string> env)
        {
            if (cancelled) { BackToLauncher("Cancelled."); return; }
            try
            {
                // The last 8 logs are kept.
                string[] old = Directory.GetFiles(Store.LogDir, "dilih-*.log");
                Array.Sort(old, StringComparer.Ordinal);
                for (int n = 0; n < old.Length - 7; n++) { try { File.Delete(old[n]); } catch (IOException) { } }
                // A capture trigger left by an earlier run (the layer watches the file and does not remove it) would
                // capture this run's first frame, and a run takes one capture: F2 then did nothing (2026-11-29).
                try { File.Delete(Path.Combine(Settings.CaptureDir, "go")); } catch (IOException) { } catch (UnauthorizedAccessException) { }
                logPath = Path.Combine(Store.LogDir, "dilih-" + DateTime.Now.ToString("yyyyMMdd-HHmmss") + ".log");
                log = new StreamWriter(logPath, false, new UTF8Encoding(false));
                log.AutoFlush = true;
                List<string> parts = new List<string>();
                foreach (KeyValuePair<string, string> p in env) if (p.Key != "DILIH_GAME_DIR") parts.Add(p.Key + "=" + p.Value);
                parts.Sort(StringComparer.Ordinal);
                log.WriteLine("# launcher " + Application.ProductVersion + PackageDefaults.LogText(here) + "; card: " + card.Name + string.Format(" {0:0.#} GB", card.Gb) + "; console=" + console + "; display=" + store.Get("display", "fullscreen") + "; switches: " + string.Join(" ", parts.ToArray()));
                Process p2 = new Process();
                p2.StartInfo = Info(DILIH, "run \"" + exe + "\" --console " + console + " --execute", here, env);
                StreamWriter w = log;
                DataReceivedEventHandler on = delegate(object sender, DataReceivedEventArgs e)
                {
                    if (e.Data == null) return;
                    if (e.Data.StartsWith("dilih-key ", StringComparison.Ordinal))
                    {
                        string key = e.Data.Substring(12).Trim();
                        Ui(delegate { GameKey(key); });
                    }
                    lock (w) { try { w.WriteLine(e.Data); } catch (ObjectDisposedException) { } }
                };
                p2.OutputDataReceived += on;
                p2.ErrorDataReceived += on;
                p2.Start();
                p2.BeginOutputReadLine(); p2.BeginErrorReadLine();
                game = p2;
                SetPriority();
                window = IntPtr.Zero;
                watch.Start();
            }
            catch (Exception e)
            {
                BackToLauncher("The title could not be started: " + Friendly.Explain(e));
            }
        }

        void BackToLauncher(string text)
        {
            watch.Stop();
            if (loading != null) { loading.Close(); loading = null; }
            if (menu != null) { menu.Close(); menu = null; }
            if (game != null) { try { game.Dispose(); } catch (Exception) { } game = null; }
            if (log != null) { lock (log) { log.Dispose(); } log = null; }
            window = IntPtr.Zero;
            status.Text = text;
            // What the game's F1 menu saved while it ran: shown here, and used by the next start.
            store.Reload();
            extraBox.Text = store.Get("extra", "").Replace("\n", "\r\n");
            FillAll();
            ShowNotice();
            Show();
            Activate();
        }

        // The last "Error: ..." line the game wrote, with a space in front; "" if none.
        string LastError()
        {
            try
            {
                // The game's output is read to its end first.
                if (game != null) game.WaitForExit();
                string found = "";
                using (FileStream f = new FileStream(logPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
                using (StreamReader r = new StreamReader(f))
                {
                    string line;
                    while ((line = r.ReadLine()) != null)
                        if (line.StartsWith("Error: ", StringComparison.Ordinal)) found = line.Substring(7);
                }
                return found.Length > 0 ? "\n\n" + found + "\n\n" : "";
            }
            catch (Exception) { return ""; }
        }

        // ---- while the title runs (every 40 ms) ----

        void Watch()
        {
            if (game == null) return;
            if (game.HasExited)
            {
                int code = 0;
                try { code = game.ExitCode; } catch (InvalidOperationException) { }
                if (quitting) { Application.Exit(); return; }
                BackToLauncher(window == IntPtr.Zero
                    ? "The title ended before its window appeared (code " + code + ")." + LastError() + " The rest is at the end of the newest log (Logs)."
                    : "The title ended (code " + code + "). Log: " + Path.GetFileName(logPath));
                return;
            }
            if (window == IntPtr.Zero)
            {
                game.Refresh();
                IntPtr h = game.MainWindowHandle;
                if (h == IntPtr.Zero) return;
                window = h;
                if (loading != null) { loading.Close(); loading = null; }
            }
        }

        // A key the game's window was given (its line "dilih-key F1" on standard output).
        void GameKey(string key)
        {
            if (game == null) return;
            if (key == "F1")
            {
                if (menu != null && menu.Visible) CloseMenu();
                else OpenMenu();
            }
            // F2 (diagnostics build): the frame being drawn is saved.
            else if (key == "F2" && Settings.Diag(store))
            {
                try
                {
                    Directory.CreateDirectory(Settings.CaptureDir);
                    File.WriteAllText(Path.Combine(Settings.CaptureDir, "go"), "go");
                    File.AppendAllText(Path.Combine(Settings.CaptureDir, "notes.txt"), DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss") + " F2, log " + Path.GetFileName(logPath) + "\r\n");
                }
                catch (IOException) { }
            }
        }

        void SetPriority()
        {
            if (game == null) return;
            try
            {
                string p = store.Get("priority", "normal");
                game.PriorityClass = p == "high" ? ProcessPriorityClass.High : p == "above" ? ProcessPriorityClass.AboveNormal : ProcessPriorityClass.Normal;
            }
            catch (Exception) { }
        }

        void OpenMenu()
        {
            if (menu == null)
            {
                menu = new MenuForm(store, card);
                menu.Back += CloseMenu;
                menu.Changed += delegate(Opt o)
                {
                    if (o.Key == "priority") SetPriority();
                };
                menu.Restart += delegate { RestartGame(); };
                menu.Quit += delegate { quitting = true; EndGame(); };
            }
            menu.Refill();
            PlaceMenu();
            menu.Show();
            menu.Activate();
        }

        void PlaceMenu()
        {
            Rectangle m = window != IntPtr.Zero ? Screen.FromHandle(window).Bounds : Screen.PrimaryScreen.Bounds;
            menu.Location = new Point(m.Left + (m.Width - menu.Width) / 2, m.Top + (m.Height - menu.Height) / 2);
        }

        void CloseMenu()
        {
            if (menu != null) menu.Hide();
            if (window != IntPtr.Zero) Native.SetForegroundWindow(window);
        }

        // Asks the window to close, then ends the process (the title has no way out of its own).
        void EndGame()
        {
            if (menu != null) menu.Hide();
            Process p = game;
            if (p == null) return;
            try
            {
                if (!p.HasExited) { p.CloseMainWindow(); if (!p.WaitForExit(2500)) EndProcess(p); p.WaitForExit(5000); }
            }
            catch (Exception) { }
        }

        void RestartGame()
        {
            EndGame();
            BackToLauncher("");
            Play();
        }
    }

    // A tester package (scripts\package-testers.ps1) puts package.ini beside the launcher: key=value lines of
    // launcher.ini settings (raytracing=on, log=full, ...), its package_id, and extra_drop, switch names taken out
    // of "Further switches" (a DILIH_LOW_VRAM=0 left there would turn the low-VRAM profile off). Applied once per
    // package_id, at the start, as the player's own choices (auto-apply does not change them; the lists do).
    static class PackageDefaults
    {
        static Dictionary<string, string> Read(string here)
        {
            Dictionary<string, string> d = new Dictionary<string, string>(StringComparer.Ordinal);
            try
            {
                string file = Path.Combine(here, "package.ini");
                if (!File.Exists(file)) return d;
                foreach (string raw in File.ReadAllLines(file, Encoding.UTF8))
                {
                    string line = raw.Trim();
                    int eq = line.IndexOf('=');
                    if (eq > 0 && !line.StartsWith("#")) d[line.Substring(0, eq).Trim()] = line.Substring(eq + 1).Trim();
                }
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
            return d;
        }

        // "; package <id>" for the log's first line ("" without a package.ini).
        public static string LogText(string here)
        {
            string id;
            return Read(here).TryGetValue("package_id", out id) && id.Length > 0 ? "; package " + id : "";
        }

        // `tinyCard`: a 6 GB card or less (Settings.TinyCard), which has no room for ray tracing: a package's
        // ray tracing setting is not put in place there (RTX Off stays the default; the player can still choose).
        public static void Apply(Store store, string here, bool tinyCard)
        {
            Dictionary<string, string> d = Read(here);
            string id;
            if (!d.TryGetValue("package_id", out id) || id.Length == 0 || store.Get("package_applied", "") == id) return;
            foreach (KeyValuePair<string, string> p in d)
            {
                if (p.Key == "package_id" || p.Key == "extra_drop") continue;
                if (tinyCard && p.Key == "raytracing" && p.Value != "off") continue;
                store.Set(p.Key, p.Value);
            }
            string drop;
            if (d.TryGetValue("extra_drop", out drop) && drop.Length > 0)
            {
                List<string> names = new List<string>();
                foreach (string n in drop.Split(',')) if (n.Trim().Length > 0) names.Add(n.Trim().ToUpperInvariant());
                List<string> kept = new List<string>();
                foreach (string raw in store.Get("extra", "").Split('\n'))
                {
                    string line = raw.Trim();
                    int eq = line.IndexOf('=');
                    string name = eq > 0 ? line.Substring(0, eq).Trim().ToUpperInvariant() : "";
                    if (name.Length > 0 && !name.StartsWith("DILIH_")) name = "DILIH_" + name;
                    if (line.Length > 0 && !names.Contains(name)) kept.Add(raw);
                }
                store.Set("extra", string.Join("\n", kept.ToArray()));
            }
            store.Set("package_applied", id);
            store.Save();
        }
    }

    static class Program
    {
        [STAThread]
        static void Main(string[] args)
        {
            Native.SetProcessDPIAware();
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            if (args.Length == 2 && args[0] == "--selftest") { Environment.Exit(SelfTest.Run(args[1])); return; }
            if (args.Length == 2 && args[0] == "--shots") { SelfTest.Shots(args[1]); return; }
            bool first;
            using (Mutex one = new Mutex(true, "DilihLauncher-7c1e", out first))
            {
                if (!first)
                {
                    MessageBox.Show("DILIH is running already (press F1 in the game for its settings menu).", "DILIH", MessageBoxButtons.OK, MessageBoxIcon.Information);
                    return;
                }
                Application.Run(new MainForm(args));
            }
        }
    }
}
