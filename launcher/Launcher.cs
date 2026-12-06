// The larp launcher: a window with Play and the settings players change (the rest under Advanced). Play starts
// `larp.exe run "<game.exe>" --execute -- -skipToIIS` and writes larp's output to a log file. A setting the
// game's F10 menu also has is kept in the game's settings.ini, which both change (GameIni); the others are
// given as LARP_* variables (Settings.Options says which row goes where). The look and most of the code are DILIH's launcher's
// (DropItLikeItsHot, launcher\Launcher.cs; Ui.cs here); the settings are larp's own
// (crates\larp-game\src\settings.rs, crates\larp-core\src\config.rs and the variables the layer reads).
//
// larp.exe is looked for beside this program or in a bin folder beside it. With larp.exe in a folder
// named bin (the package's layout) the game runs in the folder above it, with cache\ and data\ there
// by default, as the package's own scripts do.
//
// Built by scripts\build-launcher.ps1 with the C# compiler of the .NET Framework that every
// Windows 10/11 has (C# 5: no newer syntax here).
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;

[assembly: AssemblyTitle("larp-dilih launcher")]
[assembly: AssemblyProduct("larp-dilih")]
[assembly: AssemblyDescription("Settings and start for larp")]
[assembly: AssemblyCopyright("GPL-3.0-or-later")]
[assembly: AssemblyVersion("1.1.0.0")]
[assembly: AssemblyFileVersion("1.1.0.0")]

namespace Larp
{
    static class Native
    {
        [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
        [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
        [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
        [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint message, IntPtr wparam, IntPtr lparam);
    }

    // What the PC has, for the low-RAM / small-card warning and the Low-end preset.
    static class Machine
    {
        [StructLayout(LayoutKind.Sequential)]
        class MemoryStatus { public uint Length = 64, Load; public ulong Total, Avail, PageTotal, PageAvail, VirtualTotal, VirtualAvail, Extended; }
        [DllImport("kernel32.dll")] static extern bool GlobalMemoryStatusEx([In, Out] MemoryStatus m);

        // Installed RAM as Windows counts it, in GB (0: not told).
        public static double RamGB()
        {
            MemoryStatus m = new MemoryStatus();
            return GlobalMemoryStatusEx(m) ? m.Total / 1073741824.0 : 0;
        }

        // The card with the most memory of its own: its name and GB, from its driver's registry key (null: none found).
        public static string Card(out double gb)
        {
            gb = 0;
            string name = null;
            try
            {
                using (Microsoft.Win32.RegistryKey cls = Microsoft.Win32.Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}"))
                    foreach (string sub in cls == null ? new string[0] : cls.GetSubKeyNames())
                    {
                        Microsoft.Win32.RegistryKey k;
                        try { k = cls.OpenSubKey(sub); } catch (System.Security.SecurityException) { continue; }
                        if (k == null) continue;
                        using (k)
                        {
                            object q = k.GetValue("HardwareInformation.qwMemorySize"), d = k.GetValue("HardwareInformation.MemorySize");
                            double bytes = q is long ? (long)q : d is int ? (uint)(int)d : d is byte[] && ((byte[])d).Length >= 4 ? BitConverter.ToUInt32((byte[])d, 0) : 0;
                            if (bytes / 1073741824.0 > gb) { gb = bytes / 1073741824.0; name = (k.GetValue("DriverDesc") ?? "").ToString(); }
                        }
                    }
            }
            catch (Exception) { }
            return name;
        }

        // A plain warning when the PC has less than larp needs to run well ("" when it has enough). Measured on the
        // pans at Jason's house (feat/larp-lowend, 2026-12-05, 1440p DLSS Quality): larp's working set 15-17 GB (22 GB
        // committed), 9.2-9.5 GB of the card's own memory in use.
        public static string Warning()
        {
            double ram = RamGB(), vram;
            string card = Card(out vram);
            List<string> low = new List<string>();
            if (ram > 0 && ram < 20) low.Add(string.Format("{0:0} GB of RAM", ram));
            if (card != null && vram > 0 && vram < 10) low.Add(string.Format("a {0:0} GB card", vram));
            if (low.Count == 0) return "";
            return "This PC has " + string.Join(" and ", low.ToArray()) + ": less than larp needs to run smoothly. Low-end (under Advanced) sets lighter settings; close other programs (browsers too) while you play.";
        }
    }

    // Settings for this PC, set by themselves (DILIH's launcher, 3ad4fec76 and d8464af6e; its recommended-settings
    // rules, eca53c52e and 4caeda24b, for larp's lists): at the first start and whenever the card, the monitor, the
    // RAM or the processor changed. Only settings nobody chose are set: never set, or still the value set here
    // (kept in "auto_values"); what the player picked in the lists stays, also on new hardware. Never 4K.
    static class Recommended
    {
        // (list key, value) for this PC, and what it is: card, memory, threads, monitor.
        public static List<KeyValuePair<string, string>> For(out string pc)
        {
            double vram, ram = Machine.RamGB();
            string card = Machine.Card(out vram);
            int threads = Environment.ProcessorCount;
            pc = (card != null ? string.Format("{0} ({1:0} GB)", card, vram) : "no card found") + string.Format(", {0:0} GB RAM, {1} threads", Math.Ceiling(ram), threads);
            return For(card, vram, ram, threads, Screen.PrimaryScreen.Bounds.Height);
        }

        // The rules, for a card (null: none found) with `vram` GB, `ram` GB, `threads` and a monitor `height` lines tall.
        public static List<KeyValuePair<string, string>> For(string card, double vram, double ram, int threads, int height)
        {
            bool small = card != null && vram > 0 && vram < 10;
            List<KeyValuePair<string, string>> picks = new List<KeyValuePair<string, string>>();
            Action<string, string> pick = delegate(string k, string v) { picks.Add(new KeyValuePair<string, string>(k, v)); };
            // Under 10 GB of card memory: the Series S profile and 1080p, the lightest on memory (DILIH's rule);
            // a monitor under 1440 lines gets 1080p too. Otherwise larp's default, 1440p.
            if (small) pick("console", "series-s");
            pick("resolution", small || (height > 0 && height < 1440) ? "1920x1080" : "2560x1440");
            if (card != null)
            {
                pick("upscaler", card.IndexOf("RTX", StringComparison.OrdinalIgnoreCase) >= 0 ? "dlss" : "fsr");
                // Under 10 GB: Performance; 10 to 19 GB: Balanced; 20 GB and more: Quality.
                pick("upscaler_mode", small ? "performance" : vram >= 19.5 ? "quality" : "balanced");
            }
            if (small) pick("textures", "1 level down");
            // Frame generation only for a game that already renders a steady 30 (eca53c52e): off.
            pick("framegen", "off");
            // 60 needs the memory and the threads for it (DILIH: 30 GB of RAM and 12 threads); else a steady 30.
            pick("fps", ram >= 30 && threads >= 12 ? "60" : "30");
            return picks;
        }

        // What the settings depend on: when it changes (a new card, more RAM), they are set again.
        public static string Signature()
        {
            double vram;
            string card = Machine.Card(out vram);
            return string.Format("{0}|{1:0.#}|{2}|{3:0}|{4}", card, vram, Screen.PrimaryScreen.Bounds.Height, Math.Ceiling(Machine.RamGB()), Environment.ProcessorCount);
        }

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

        // On a new PC (or the first start): sets the recommendations nobody chose; the status line's text, or null
        // when nothing changed.
        public static string ApplyIfNew(Store store)
        {
            string signature = Signature();
            if (store.Get("hw_signature", "") == signature) return null;
            store.Set("hw_signature", signature);
            string pc;
            List<KeyValuePair<string, string>> picks = For(out pc);
            Dictionary<string, string> auto = AutoValues(store);
            int set = 0, kept = 0;
            foreach (KeyValuePair<string, string> p in picks)
            {
                string was;
                bool free = !store.Has(p.Key) || (auto.TryGetValue(p.Key, out was) && was == store.Get(p.Key, ""));
                if (!free) { if (store.Get(p.Key, "") != p.Value) kept++; continue; }
                if (store.Get(p.Key, "") != p.Value) set++;
                store.Set(p.Key, p.Value);
                auto[p.Key] = p.Value;
            }
            List<string> parts = new List<string>();
            foreach (KeyValuePair<string, string> p in auto) parts.Add(p.Key + ":" + p.Value);
            parts.Sort(StringComparer.Ordinal);
            store.Set("auto_values", string.Join(",", parts.ToArray()));
            store.Save();
            if (set == 0) return null;
            return "Settings for this PC set (" + pc + ")" + (kept > 0 ? string.Format("; {0} of your own kept", kept) : "") + ".";
        }
    }


    // LARP_RT_POSITION_FETCH (crates/larp-gpu/src/posfetch.rs, shader_replace.rs), by larp's own rules.
    static class PosFetch
    {
        // The preview runtime in D3D12-sm610\ beside larp.exe, or where larp copies it from (LARP_SM610_SDK, else
        // %LOCALAPPDATA%\dilih\sm610-preview\...), and the 6.10 replacement shaders: the replacement folder's
        // name with -610 (LARP_SHADER_REPLACE, else shader-replace beside larp.exe or two folders up).
        // shortcut: variables given in Further switches are not looked at, only the launcher's own environment.
        public static bool Present(string larp)
        {
            if (larp == null) return false;
            string bin = Path.GetDirectoryName(larp);
            string sdk = Environment.GetEnvironmentVariable("LARP_SM610_SDK");
            string local = Environment.GetEnvironmentVariable("LOCALAPPDATA");
            if (string.IsNullOrEmpty(sdk) && !string.IsNullOrEmpty(local))
                sdk = Path.Combine(local, @"dilih\sm610-preview\agility\build\native\bin\x64");
            foreach (string dll in new string[] { "D3D12Core.dll", "d3d12SDKLayers.dll" })
                if (!File.Exists(Path.Combine(Path.Combine(bin, "D3D12-sm610"), dll))
                    && (string.IsNullOrEmpty(sdk) || !File.Exists(Path.Combine(sdk, dll))))
                    return false;
            string replace = Environment.GetEnvironmentVariable("LARP_SHADER_REPLACE");
            if (replace == "0" || replace == "off" || replace == "none") return false;
            if (string.IsNullOrEmpty(replace))
            {
                replace = Path.Combine(bin, "shader-replace");
                string up = Path.GetDirectoryName(bin);
                up = up == null ? null : Path.GetDirectoryName(up);
                if (!Directory.Exists(replace) && up != null) replace = Path.Combine(up, "shader-replace");
            }
            return Directory.Exists(replace.TrimEnd(Path.DirectorySeparatorChar, '/') + "-610");
        }

        // Windows Developer Mode, which the preview runtime needs (SetSDKVersion is refused without it).
        public static bool DeveloperMode()
        {
            try
            {
                using (Microsoft.Win32.RegistryKey k = Microsoft.Win32.Registry.LocalMachine.OpenSubKey(@"SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock"))
                {
                    object v = k == null ? null : k.GetValue("AllowDevelopmentWithoutDevLicense");
                    return v is int && (int)v == 1;
                }
            }
            catch (Exception) { return false; }
        }
    }

    // The game's settings.ini in its data folder: the file larp reads at every start and its F10 menu changes
    // (crates\larp-hle\src\settings\file.rs: `key = value` lines, `;` or `#` comments, [section] headers).
    // The launcher's rows with an Ini key are read from it and written to it, so a change made in the game
    // shows here and one made here can be changed again in the game.
    static class GameIni
    {
        // A line's key and value, or null if it is not a `key = value` line.
        static string[] Entry(string line)
        {
            string t = line.Trim();
            int eq = t.IndexOf('=');
            if (eq <= 0 || t[0] == ';' || t[0] == '#' || t[0] == '[') return null;
            string v = t.Substring(eq + 1);
            int c = v.IndexOfAny(new char[] { ';', '#' });
            return new string[] { t.Substring(0, eq).Trim(), (c < 0 ? v : v.Substring(0, c)).Trim() };
        }

        public static Dictionary<string, string> Read(string file)
        {
            Dictionary<string, string> d = new Dictionary<string, string>();
            try
            {
                foreach (string line in File.ReadAllLines(file))
                {
                    string[] e = Entry(line);
                    if (e != null) d[e[0]] = e[1];
                }
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
            return d;
        }

        // Each of `set` in place of its key's last line (a key the file lacks: under [picture]); every other
        // line stays. Nothing is written when nothing changes.
        public static void Write(string file, Dictionary<string, string> set)
        {
            try
            {
                List<string> lines = File.Exists(file) ? new List<string>(File.ReadAllLines(file)) : new List<string>();
                bool changed = false;
                foreach (KeyValuePair<string, string> p in set)
                {
                    string key = p.Key;
                    int at = lines.FindLastIndex(l => { string[] e = Entry(l); return e != null && e[0] == key; });
                    if (at >= 0 && Entry(lines[at])[1] == p.Value) continue;
                    if (at >= 0) lines[at] = key + " = " + p.Value;
                    else
                    {
                        int head = lines.FindIndex(l => l.Trim() == "[picture]");
                        if (head < 0) { lines.Add("[picture]"); head = lines.Count - 1; }
                        lines.Insert(head + 1, key + " = " + p.Value);
                    }
                    changed = true;
                }
                if (!changed) return;
                Directory.CreateDirectory(Path.GetDirectoryName(file));
                File.WriteAllLines(file, lines.ToArray(), new UTF8Encoding(false));
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
    }

    static class Settings
    {
        // Every row. A new one is one entry here: its group says where it is shown, Ini or Env where larp
        // reads it (launcher\tests check both against larp's source).
        public static Opt[] Options()
        {
            List<string> screens = new List<string>(), screenNames = new List<string>();
            Screen[] all = Screen.AllScreens;
            for (int n = 0; n < all.Length; n++)
            {
                Rectangle b = all[n].Bounds;
                screens.Add(all[n].DeviceName);
                screenNames.Add(string.Format("{0}: {1}x{2} at {3},{4}{5}", n + 1, b.Width, b.Height, b.X, b.Y, all[n].Primary ? " (main)" : ""));
            }
            double vram;
            // 3x and 4x are the RTX 50 cards': said in the list on any other card (they can still be chosen).
            string rtx50 = (Machine.Card(out vram) ?? "").IndexOf("RTX 50", StringComparison.OrdinalIgnoreCase) >= 0 ? "" : " (needs an RTX 50 card)";
            const string f10 = " Also in the game's F10 menu: a change made there shows here.";
            List<Opt> list = new List<Opt>();

            // ---- the main window: Game ----
            list.Add(new Opt(Group.Main, "resolution", "Resolution", "2560x1440",
                new string[] { "2560x1440", "1920x1080", "1664x936", "1280x720" },
                new string[] { "2560x1440 (default)", "1920x1080", "1664x936", "1280x720" },
                "The game's output size: its window and everything sized from it. The game takes it once, at its start, so it is set here and not in the F10 menu.") { Env = "LARP_RESOLUTION" });
            list.Add(new Opt(Group.Main, "window", "Display mode", "borderless",
                new string[] { "borderless", "window" },
                new string[] { "Borderless fullscreen (default)", "Windowed" },
                "Borderless fullscreen: about 3 seconds after the game's window appears the launcher gives it Alt+Enter, which makes it a borderless window over its display. Alt+Enter in the game switches back and forth at any time. larp has no exclusive fullscreen."));
            // Only with a second display: once the game's window appears, it is moved there.
            if (all.Length > 1)
                list.Add(new Opt(Group.Main, "display", "Display", Screen.PrimaryScreen.DeviceName, screens.ToArray(), screenNames.ToArray(),
                    "The monitor or TV the game is shown on. Once the game's window appears, it is moved there. Choose a resolution of that display's size for a sharp picture (1920x1080 for a 1080p TV)."));
            list.Add(new Opt(Group.Main, "upscaler", "Upscaler", "dlss",
                new string[] { "dlss", "dlss-rr", "fsr", "off" },
                new string[] { "NVIDIA DLSS", "NVIDIA DLSS + Ray Reconstruction", "AMD FSR", "Off (the game's own)" },
                "What upscales the picture: NVIDIA DLSS (RTX cards), DLSS with Ray Reconstruction, AMD FSR (FSR 4 on the AMD cards that have it, else 3.1), or the game's own, which renders at two thirds of the output size. On AMD and Intel cards the DLSS choices give FSR." + f10) { Ini = "upscaler" });
            list.Add(new Opt(Group.Main, "upscaler_mode", "Upscaler quality", "performance",
                new string[] { "dlaa", "quality", "balanced", "performance", "ultra performance" },
                new string[] { "DLAA (100%)", "Quality (67%)", "Balanced (58%)", "Performance (50%, default)", "Ultra performance (33%)" },
                "The render size while DLSS or FSR upscales, each side as a part of the output's. A smaller scene is less work for the card; where the processor is the limit it changes nothing. DLAA renders at the full size: the sharpest and the heaviest." + f10) { Ini = "upscaler_mode" });
            list.Add(new Opt(Group.Main, "framegen", "Frame generation", "off",
                new string[] { "off", "2x", "3x", "4x" },
                new string[] { "Off (default)", "2x", "3x" + rtx50, "4x" + rtx50 },
                "Pictures generated between the game's frames: smoother, not more responsive. Needs DLSS or FSR upscaling. 2x: RTX 40 and 50 cards with DLSS, any card with FSR. 3x and 4x: RTX 50 cards only. Which one generates them is in Advanced." + f10) { Ini = "frame_generation" });
            list.Add(new Opt(Group.Main, "fps", "Frame rate cap", "60",
                new string[] { "30", "40", "60" },
                new string[] { "30 fps (the game's own)", "40 fps", "60 fps (default)" },
                "The frames a second the game aims for: its frame interval and the least step of its game clock." + f10) { Ini = "frame_rate" });
            list.Add(new Opt(Group.Main, "console", "Console", "series-x",
                new string[] { "series-x", "series-s" },
                new string[] { "Xbox Series X (default)", "Xbox Series S (lighter)" },
                "The console the game is told it runs on. Series S sets the game's lighter settings and a smaller budget for streamed textures."));

            // ---- the main window: Picture ----
            list.Add(new Opt(Group.Picture, "vignette", "Vignette", "off",
                new string[] { "on", "off" },
                new string[] { "On (the game's)", "Off (default)" },
                "The game's darkening toward the screen's edges. Nothing else in the picture changes.") { Env = "LARP_NO_VIGNETTE", Sets = new string[] { null, "1" } });
            list.Add(new Opt(Group.Picture, "sharpening", "Sharpening", "off",
                new string[] { "off", "0.1", "0.2", "0.3", "0.4", "0.5", "0.6", "0.7", "0.8", "0.9", "1" },
                new string[] { "Off (default)", "0.1", "0.2", "0.3 (light)", "0.4", "0.5 (medium)", "0.6", "0.7", "0.8 (strong)", "0.9", "1.0" },
                "Sharpening of the upscaled picture: FSR's own under FSR, NVIDIA Image Scaling's or AMD CAS's under DLSS (DLSS sharpener, in Advanced), none with the game's own upscaler." + f10) { Ini = "upscaler_sharpening" });
            list.Add(new Opt(Group.Picture, "lumasharpen", "Luma sharpen", "0",
                new string[] { "0", "0.4", "0.65", "1.0" },
                new string[] { "Off (default)", "Light (0.4)", "Medium (0.65)", "Strong (1.0)" },
                "Sharpening of the finished picture's brightness after the game's colour grading, before the HUD. Works with any upscaler.") { Env = "LARP_LUMASHARPEN" });
            list.Add(new Opt(Group.Picture, "vibrance", "Vibrance", "0",
                new string[] { "0", "0.15", "0.3", "0.5", "-0.3" },
                new string[] { "Off (default)", "Light (0.15)", "Medium (0.3)", "Strong (0.5)", "Less colour (-0.3)" },
                "More colour in dull colours than in vivid ones, after the game's colour grading, before the HUD. Greys stay grey.") { Env = "LARP_VIBRANCE" });
            list.Add(new Opt(Group.Picture, "textures", "Texture detail", "full",
                new string[] { "full", "1 level down", "2 levels down" },
                new string[] { "Full (default)", "1 level down (less card memory)", "2 levels down" },
                "Streamed textures one or two levels coarser than the game asks for: for a card whose memory fills." + f10) { Ini = "texture_detail" });

            // ---- the Advanced window ----
            list.Add(new Opt(Group.Advanced, "framegen_by", "Frame generator", "default",
                new string[] { "default", "dlss", "fsr" },
                new string[] { "Automatic (DLSS where the card has it, else FSR)", "NVIDIA DLSS (RTX 40 and 50)", "AMD FSR (any card, 2x)" },
                "What generates the pictures of Frame generation. Either works with either upscaler; DLSS on an AMD or Intel card gives FSR's." + f10) { Ini = "frame_generator" });
            list.Add(new Opt(Group.Advanced, "sharpen_mode", "DLSS sharpener", "nis",
                new string[] { "nis", "cas" },
                new string[] { "NVIDIA Image Scaling (default)", "AMD FidelityFX CAS" },
                "Which sharpener runs on DLSS's picture at the Sharpening row's strength. FSR always uses its own.") { Env = "LARP_SHARPEN_MODE" });
            list.Add(new Opt(Group.Advanced, "priority", "Process priority", "normal",
                new string[] { "normal", "above", "high" },
                new string[] { "Normal", "Above normal", "High" },
                "The priority Windows gives larp's process. Higher can steady frame times when other programs are busy."));
            list.Add(new Opt(Group.Advanced, "precompile", "Precompile", "auto",
                new string[] { "auto", "off" },
                new string[] { "Before play, when needed (default)", "Skip" },
                "Before the game starts, larp translates the game's shaders and makes the pipelines earlier runs used, in a window of its own with a progress bar. It does so only when something changed (a new larp, other settings, new pipelines), and a run cut short goes on where it stopped. Skip: the game makes what is missing at its menu and while it plays."));
            list.Add(new Opt(Group.Advanced, "log", "Log", "info",
                new string[] { "info", "warn" },
                new string[] { "Full (for bug reports)", "Warnings only" },
                "What a run writes to its log file. The last 8 logs are kept.") { Env = "LARP_LOG", Sets = new string[] { null, "warn" } });
            // Only where larp would find the preview runtime and the 6.10 shaders (never in the tester package).
            if (PosFetch.Present(LarpExe()))
                list.Add(new Opt(Group.Advanced, "posfetch", "RT position fetch", "off",
                    new string[] { "off", "on" },
                    new string[] { "Off (default)", "On" },
                    "Ray tracing reads hit positions from the card's structures: +~3 fps on RTX 50 (preview feature; dev only). Needs the Agility 1.722.0-preview runtime, the 6.10 replacement shaders and Windows Developer Mode.")
                    { Env = "LARP_RT_POSITION_FETCH", Sets = new string[] { null, "1" }, Disabled = PosFetch.DeveloperMode() ? null : "needs Windows Developer Mode" });
            return list.ToArray();
        }

        public static Opt[] In(Opt[] opts, Group group) { return Array.FindAll(opts, o => o.Group == group); }

        // The value of the row `key` (null: this PC has no such row).
        public static string Value(Store s, Opt[] opts, string key)
        {
            Opt o = Array.Find(opts, x => x.Key == key);
            return o == null ? null : o.Of(s);
        }

        // The Low-end preset: DLSS (RTX cards) or FSR at Performance, textures a level down, 30 fps, no frame
        // generation. Returns what it set, for the status line.
        public static string LowEnd(Store s)
        {
            double vram;
            string card = Machine.Card(out vram) ?? "";
            string upscaler = card.IndexOf("RTX", StringComparison.OrdinalIgnoreCase) >= 0 ? "dlss" : "fsr";
            s.Set("upscaler", upscaler);
            s.Set("upscaler_mode", "performance");
            s.Set("textures", "1 level down");
            s.Set("fps", "30");
            s.Set("framegen", "off");
            s.Save();
            return "Low-end settings: " + (upscaler == "dlss" ? "DLSS" : "FSR") + " Performance, textures 1 level down, 30 fps, no frame generation.";
        }

        // larp.exe beside this program, or in a bin folder beside it (null: none).
        public static string LarpExe()
        {
            string here = Path.GetDirectoryName(Application.ExecutablePath);
            foreach (string p in new string[] { Path.Combine(here, "larp.exe"), Path.Combine(here, Path.Combine("bin", "larp.exe")) })
                if (File.Exists(p)) return p;
            return null;
        }

        // Where a run works and keeps cache\ and data\ by default: the folder above larp.exe's bin folder, else
        // larp.exe's own folder.
        public static string Root(string larp)
        {
            string dir = Path.GetDirectoryName(larp);
            return string.Equals(Path.GetFileName(dir), "bin", StringComparison.OrdinalIgnoreCase) ? Path.GetDirectoryName(dir) : dir;
        }

        // A folder chosen in the launcher, if it is still there, else `otherwise`.
        public static string Folder(Store s, string key, string otherwise)
        {
            string dir = s.Get(key, "");
            return dir.Length > 0 && Directory.Exists(dir) ? dir : otherwise;
        }

        // The game's settings.ini: in its title's folder (its title id) of the data folder.
        // shortcut: the title id is written here, not read from the game's MicrosoftGame.config; read it when larp-dilih runs a second game.
        public static string IniFile(Store s, string larp)
        {
            return Path.Combine(Path.Combine(Folder(s, "data_dir", Path.Combine(Root(larp), "data")), "7952987A"), "settings.ini");
        }

        // settings.ini's values into the rows that have a key there (what the F10 menu saved). A value the
        // row's list does not have ("default", a number typed by hand) leaves the row as it is.
        // shortcut: such a value is replaced by the row's at the next Play; list it in the row to keep it.
        public static void Pull(Store s, Opt[] opts, string ini)
        {
            Dictionary<string, string> file = GameIni.Read(ini);
            // Once, after a launcher that gave these rows as variables (which fixed them in the F10 menu, so
            // the file never had them): what was chosen there stays, spelled as settings.ini spells it.
            bool first = s.Get("synced", "") != "1";
            if (first)
            {
                string[] old = { "upscaler_mode", "0.6666667", "quality", "upscaler_mode", "0.58", "balanced", "upscaler_mode", "0.5", "performance",
                    "upscaler_mode", "0.3333333", "ultra performance", "textures", "0", "full", "textures", "1", "1 level down", "textures", "2", "2 levels down",
                    "framegen", "dlss-2x", "2x", "framegen", "dlss-3x", "3x", "framegen", "dlss-4x", "4x", "framegen", "fsr-2x", "2x" };
                if (s.Get("framegen", "").IndexOf('-') > 0) s.Set("framegen_by", s.Get("framegen", "").Split('-')[0]);
                for (int n = 0; n < old.Length; n += 3)
                    if (s.Get(old[n], "") == old[n + 1]) s.Set(old[n], old[n + 2]);
                s.Set("synced", "1");
            }
            foreach (Opt o in opts)
            {
                string v;
                if (o.Ini == null || !file.TryGetValue(o.Ini, out v) || Array.IndexOf(o.Values, v) < 0) continue;
                if (first && Array.IndexOf(o.Values, s.Get(o.Key, "")) >= 0) continue;
                s.Set(o.Key, v);
            }
        }

        // The rows that have a key in settings.ini, written there.
        public static void Push(Store s, Opt[] opts, string ini)
        {
            Dictionary<string, string> set = new Dictionary<string, string>();
            foreach (Opt o in opts) if (o.Ini != null) set[o.Ini] = o.Of(s);
            GameIni.Write(ini, set);
        }

        // larp.exe's arguments for a run.
        public static string Arguments(Store s, Opt[] opts)
        {
            return "run \"" + s.Get("game_exe", "") + "\" --console " + Value(s, opts, "console") + " --execute -- -skipToIIS";
        }

        // The variables of a run: the folders, the rows that have a variable, then Further switches (which win).
        public static Dictionary<string, string> Environment_(Store s, Opt[] opts, string larp)
        {
            Dictionary<string, string> env = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            string root = Root(larp), bin = Path.GetDirectoryName(larp);
            env["LARP_CACHE_DIR"] = Folder(s, "cache_dir", Path.Combine(root, "cache"));
            env["LARP_DATA_DIR"] = Folder(s, "data_dir", Path.Combine(root, "data"));
            // NVIDIA's and AMD's runtime files, never shipped in the repository: in dlss\ and fsr\ beside larp.exe.
            if (Directory.Exists(Path.Combine(bin, "dlss"))) env["LARP_DLSS_PATH"] = Path.Combine(bin, "dlss");
            if (Directory.Exists(Path.Combine(bin, "fsr"))) env["LARP_FSR_PATH"] = Path.Combine(bin, "fsr");
            string streamline = Folder(s, "streamline_dir", "");
            if (streamline.Length > 0) env["LARP_STREAMLINE_DIR"] = streamline;
            string bindings = s.Get("bindings", "");
            if (bindings.Length > 0 && File.Exists(bindings)) env["LARP_MNK_BINDINGS"] = bindings;
            foreach (Opt o in opts)
            {
                if (o.Env == null || o.Disabled != null) continue;
                string v = o.Of(s);
                if (o.Sets != null) v = o.Sets[Array.IndexOf(o.Values, v)];
                if (v != null) env[o.Env] = v;
            }
            foreach (string raw in s.Get("extra", "").Split('\n'))
            {
                string line = raw.Trim();
                int eq = line.IndexOf('=');
                if (eq <= 0 || line.StartsWith("#")) continue;
                string name = line.Substring(0, eq).Trim().ToUpperInvariant();
                if (!name.StartsWith("LARP_")) name = "LARP_" + name;
                env[name] = line.Substring(eq + 1).Trim();
            }
            return env;
        }

        // What Play would do, as text (larp-launcher.exe --print-env): nothing is started or written.
        public static string Describe(Store s, Opt[] opts, string larp)
        {
            Pull(s, opts, IniFile(s, larp));
            StringBuilder b = new StringBuilder();
            b.AppendLine("> \"" + larp + "\" " + Arguments(s, opts));
            List<string> lines = new List<string>();
            foreach (KeyValuePair<string, string> p in Environment_(s, opts, larp)) lines.Add(p.Key + "=" + p.Value);
            lines.Sort(StringComparer.Ordinal);
            foreach (string l in lines) b.AppendLine(l);
            b.AppendLine("# " + IniFile(s, larp));
            foreach (Opt o in opts) if (o.Ini != null) b.AppendLine(o.Ini + " = " + o.Of(s));
            b.AppendLine("# the launcher's own");
            foreach (Opt o in opts) if (o.Ini == null && o.Env == null) b.AppendLine(o.Key + " = " + o.Of(s));
            return b.ToString();
        }
    }

    class MainForm : ScaledForm
    {
        readonly Store store = Store.Load();
        readonly Opt[] opts = Settings.Options();
        readonly TextBox gameBox;
        readonly Label status;
        readonly Button play, advanced;
        readonly OptionsPanel main, picture;
        readonly System.Windows.Forms.Timer watch = new System.Windows.Forms.Timer();

        Process game;
        StreamWriter log;
        string logPath = "";
        IntPtr window = IntPtr.Zero;
        DateTime windowSeen;
        int placed;        // 0: not yet, 1: moved, 2: Alt+Enter given (or not wanted)
        bool quitting;     // closed while the game runs: end with it

        public MainForm()
        {
            Text = "larp-dilih 1.1";
            FormBorderStyle = FormBorderStyle.FixedSingle;
            MaximizeBox = false;
            StartPosition = FormStartPosition.CenterScreen;
            BackColor = Theme.Back;
            AutoScaleMode = AutoScaleMode.None;
            Pull();
            string set = Recommended.ApplyIfNew(store);
            const int m = 24, pad = 18, leftW = 536, gap = 12, helpW = 300, w = leftW - 2 * pad, full = leftW + gap + helpW, top = 76;
            Theme.Header(this, m, 20, "larp-dilih 1.1", "Runs your own copy of the game. No game files are included.");
            Button logs = Theme.Button("Logs", ButtonKind.Ghost);
            logs.SetBounds(m + full - 56, 24, 56, 32);
            logs.Click += delegate { Directory.CreateDirectory(Store.LogDir); Process.Start("explorer.exe", "\"" + Store.LogDir + "\""); };
            advanced = Theme.Button("Advanced...", ButtonKind.Ghost);
            advanced.SetBounds(logs.Left - 2 - 96, 24, 96, 32);
            advanced.Click += delegate
            {
                using (AdvancedForm d = new AdvancedForm(this, store, opts)) d.ShowDialog(this);
                Pull();   // the data folder may be another one now
                Fill();
            };
            HelpPane help = new HelpPane();
            Section gameCard = new Section("Game");
            gameBox = PathRow(gameCard, "Game", pad, 38, w, PickGame);
            main = new OptionsPanel(store, help, w, Settings.In(opts, Group.Main));
            main.Location = new Point(pad, 38 + 34);
            gameCard.Controls.Add(main);
            gameCard.SetBounds(m, top, leftW, main.Bottom + 18);
            Section pictureCard = new Section("Picture");
            picture = new OptionsPanel(store, help, w, Settings.In(opts, Group.Picture));
            picture.Location = new Point(pad, 38);
            pictureCard.Controls.Add(picture);
            pictureCard.SetBounds(m, gameCard.Bottom + gap, leftW, picture.Bottom + 18);
            main.Changed += delegate { Push(); };
            picture.Changed += delegate { Push(); };
            play = Theme.Button("Play", true);
            ((FlatButton)play).PlayMark = true;
            play.Font = Theme.Head;
            play.SetBounds(m + leftW + gap, pictureCard.Bottom - 56, helpW, 56);
            play.Click += delegate { Play(); };
            help.Place(m + leftW + gap, top, helpW, play.Top - gap - top);
            status = new Label();
            status.Font = Theme.Small; status.ForeColor = Theme.Accent; status.UseMnemonic = false;
            status.TextAlign = ContentAlignment.MiddleLeft; status.AutoEllipsis = true;
            status.SetBounds(m + 1, pictureCard.Bottom + 6, full, 32);
            ToolTip whole = new ToolTip();
            status.TextChanged += delegate { whole.SetToolTip(status, status.Text); };
            Controls.AddRange(new Control[] { gameCard, pictureCard, help, status, play, advanced, logs });
            ClientSize = new Size(full + 2 * m, status.Bottom + 8);
            AcceptButton = play;
            ActiveControl = play;
            watch.Interval = 250;
            watch.Tick += delegate { Watch(); };
            FormClosing += delegate(object sender, FormClosingEventArgs e)
            {
                store.Save();
                // larp writes to this launcher's pipe: the launcher stays (hidden) until the game ends.
                if (game != null) { e.Cancel = true; quitting = true; Hide(); }
            };
            ShowGame();
            Shown += delegate
            {
                if (Settings.LarpExe() == null) status.Text = "larp.exe is not beside this launcher (nor in a bin folder beside it).";
                else if (!File.Exists(store.Get("game_exe", ""))) PickGame();
                string warning = Machine.Warning();
                if (status.Text.Length == 0) status.Text = set != null && warning.Length > 0 ? set + " " + warning : set ?? warning;
            };
        }

        // The game's settings.ini, read into the rows / written from them (nothing without larp.exe).
        void Pull() { string larp = Settings.LarpExe(); if (larp != null) Settings.Pull(store, opts, Settings.IniFile(store, larp)); }
        void Push() { string larp = Settings.LarpExe(); if (larp != null) Settings.Push(store, opts, Settings.IniFile(store, larp)); }
        void Fill() { main.Fill(); picture.Fill(); }

        // While larp runs (the game or a precompile) nothing is changed here: the game's F10 menu owns settings.ini.
        void Busy(bool on) { play.Enabled = advanced.Enabled = main.Enabled = picture.Enabled = !on; }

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

        void ShowGame()
        {
            string exe = store.Get("game_exe", "");
            gameBox.Text = exe.Length > 0 ? exe : "(not set)";
        }

        // The game's executable itself (larp is given the file: game.exe or game_scarlett_master.exe).
        void PickGame()
        {
            using (OpenFileDialog d = new OpenFileDialog())
            {
                d.Title = "Your own copy of the game: its .exe";
                d.Filter = "Programs (*.exe)|*.exe";
                string now = store.Get("game_exe", "");
                if (now.Length > 0 && Directory.Exists(Path.GetDirectoryName(now))) d.InitialDirectory = Path.GetDirectoryName(now);
                if (d.ShowDialog(this) != DialogResult.OK) return;
                store.Set("game_exe", d.FileName);
                store.Save();
                ShowGame();
            }
        }

        public void LowEnd() { status.Text = Settings.LowEnd(store); Push(); Fill(); }

        // `larp nvprofile`: exit 0 set, 1 failed, 2 needs administrator rights, 3 nothing to do here.
        public void ShaderHeap()
        {
            string larp = Settings.LarpExe();
            if (larp == null) { status.Text = "larp.exe is not beside this launcher."; return; }
            int code = RunNvprofile(larp, false);
            if (code == 2)
            {
                if (MessageBox.Show(this, "Writing larp's NVIDIA driver profile (the larger shader heap) needs administrator rights once. Windows will ask for them. Go on?",
                    "Shader heap", MessageBoxButtons.YesNo, MessageBoxIcon.Question) != DialogResult.Yes) return;
                code = RunNvprofile(larp, true);
            }
            status.Text = code == 0 ? "Shader heap: larp's driver profile is set (from the next start of the game)."
                : code == 3 ? "Shader heap: nothing to do here (not an NVIDIA driver)."
                : "Shader heap: not set (code " + code + ").";
        }

        // Once per PC, at the first Play: larp's NVIDIA profile (the larger shader heap) is set without asking
        // where it can be; where it needs administrator rights the player is asked once (a 3090 without it lost
        // its device, 2026-12-06). Nothing on other cards (exit 3).
        void HeapOnce()
        {
            if (store.Get("heap_checked", "") == "1") return;
            string larp = Settings.LarpExe();
            if (larp == null) return;
            int code = RunNvprofile(larp, false);
            if (code == 2 && MessageBox.Show(this, "larp works best on NVIDIA cards with its driver profile (a larger shader heap). " +
                    "Setting it needs administrator rights once; Windows will ask. Set it now?",
                    "Shader heap", MessageBoxButtons.YesNo, MessageBoxIcon.Question) == DialogResult.Yes)
                code = RunNvprofile(larp, true);
            if (code == 0 || code == 3 || code == 2) { store.Set("heap_checked", "1"); store.Save(); }
        }

        static int RunNvprofile(string larp, bool elevated)
        {
            try
            {
                ProcessStartInfo i = new ProcessStartInfo(larp, "nvprofile");
                i.UseShellExecute = elevated; i.CreateNoWindow = true; i.WindowStyle = ProcessWindowStyle.Hidden;
                if (elevated) i.Verb = "runas";
                using (Process p = Process.Start(i)) { p.WaitForExit(60000); return p.HasExited ? p.ExitCode : -1; }
            }
            catch (System.ComponentModel.Win32Exception) { return -1; }
        }

        // larp.exe with `arguments` and a run's variables: only those, none taken over from the session this
        // was started in.
        static ProcessStartInfo Start(string larp, string arguments, Dictionary<string, string> env)
        {
            ProcessStartInfo i = new ProcessStartInfo(larp, arguments);
            i.UseShellExecute = false;
            i.WorkingDirectory = Settings.Root(larp);
            List<string> inherited = new List<string>();
            foreach (System.Collections.DictionaryEntry e in i.EnvironmentVariables)
                if (e.Key.ToString().StartsWith("LARP_", StringComparison.OrdinalIgnoreCase)) inherited.Add(e.Key.ToString());
            foreach (string k in inherited) i.EnvironmentVariables.Remove(k);
            foreach (KeyValuePair<string, string> p in env) i.EnvironmentVariables[p.Key] = p.Value;
            return i;
        }

        // ---- precompiling ----

        Process precompiling;

        // `larp precompile` with the game's switches, in a console window of its own (its progress bar); then
        // `then` (null: nothing). With `ifNeeded` it returns at once when nothing changed since the last one.
        public void Precompile(bool ifNeeded, Action then)
        {
            if (game != null || precompiling != null) return;
            string larp = Settings.LarpExe();
            if (larp == null) { status.Text = "larp.exe is not beside this launcher (nor in a bin folder beside it)."; return; }
            string exe = store.Get("game_exe", "");
            Dictionary<string, string> env = Settings.Environment_(store, opts, larp);
            StringBuilder args = new StringBuilder("precompile");
            if (ifNeeded) args.Append(" --if-needed");
            // The game's own shaders: read here and translated, nothing of them leaves this PC.
            if (File.Exists(exe))
                foreach (string name in new string[] { "shaders.rpf", Path.GetFileName(exe), "XboxBvhBuilder.dll", "amd_fidelityfx_upscaler_xbox.dll" })
                {
                    string f = Path.Combine(Path.GetDirectoryName(exe), name);
                    if (File.Exists(f)) args.Append(" \"").Append(f).Append("\"");
                }
            try
            {
                Directory.CreateDirectory(env["LARP_CACHE_DIR"]);
                Process p2 = new Process();
                p2.StartInfo = Start(larp, args.ToString(), env);
                p2.EnableRaisingEvents = true;
                p2.Exited += delegate
                {
                    BeginInvoke((MethodInvoker)delegate
                    {
                        int code = p2.ExitCode;
                        p2.Dispose();
                        precompiling = null;
                        Busy(false);
                        status.Text = code == 0 ? "Shaders precompiled." : "Precompile ended with code " + code + " (the game makes what is missing itself).";
                        if (then != null) then();
                    });
                };
                p2.Start();
                precompiling = p2;
                Busy(true);
                status.Text = "Precompiling shaders: the console window shows the progress. Closing it stops (the next one goes on).";
            }
            catch (Exception e)
            {
                status.Text = "larp precompile could not be started: " + e.Message;
                if (then != null) then();
            }
        }

        // ---- starting ----

        void Play()
        {
            if (game != null || precompiling != null) return;
            HeapOnce();
            if (Settings.Value(store, opts, "precompile") == "auto" && File.Exists(store.Get("game_exe", ""))) Precompile(true, Launch);
            else Launch();
        }

        void Launch()
        {
            if (game != null) return;
            string larp = Settings.LarpExe();
            if (larp == null) { status.Text = "larp.exe is not beside this launcher (nor in a bin folder beside it)."; return; }
            if (!File.Exists(store.Get("game_exe", ""))) { PickGame(); if (!File.Exists(store.Get("game_exe", ""))) return; }
            Dictionary<string, string> env = Settings.Environment_(store, opts, larp);
            try
            {
                Directory.CreateDirectory(env["LARP_CACHE_DIR"]);
                Directory.CreateDirectory(env["LARP_DATA_DIR"]);
                Directory.CreateDirectory(Store.LogDir);
                Push();
                // The last 8 logs are kept.
                string[] old = Directory.GetFiles(Store.LogDir, "larp-*.log");
                Array.Sort(old, StringComparer.Ordinal);
                for (int n = 0; n < old.Length - 7; n++) { try { File.Delete(old[n]); } catch (IOException) { } }
                logPath = Path.Combine(Store.LogDir, "larp-" + DateTime.Now.ToString("yyyyMMdd-HHmmss") + ".log");
                log = new StreamWriter(logPath, false, new UTF8Encoding(false));
                log.AutoFlush = true;
                string arguments = Settings.Arguments(store, opts);
                List<string> parts = new List<string>();
                foreach (KeyValuePair<string, string> p in env) parts.Add(p.Key + "=" + p.Value);
                parts.Sort(StringComparer.Ordinal);
                log.WriteLine("# launcher " + Application.ProductVersion + "; display=" + Settings.Value(store, opts, "display") + " " + Settings.Value(store, opts, "window") + "; " + string.Join(" ", parts.ToArray()));
                log.WriteLine("> larp.exe " + arguments);
                Process p2 = new Process();
                ProcessStartInfo i = Start(larp, arguments, env);
                i.CreateNoWindow = true;
                i.RedirectStandardOutput = true; i.RedirectStandardError = true;
                i.StandardOutputEncoding = Encoding.UTF8; i.StandardErrorEncoding = Encoding.UTF8;
                p2.StartInfo = i;
                StreamWriter w = log;
                DataReceivedEventHandler on = delegate(object sender, DataReceivedEventArgs e)
                {
                    if (e.Data == null) return;
                    lock (w) { try { w.WriteLine(e.Data); } catch (ObjectDisposedException) { } }
                };
                p2.OutputDataReceived += on;
                p2.ErrorDataReceived += on;
                p2.Start();
                p2.BeginOutputReadLine(); p2.BeginErrorReadLine();
                game = p2;
                try
                {
                    string pr = Settings.Value(store, opts, "priority");
                    game.PriorityClass = pr == "high" ? ProcessPriorityClass.High : pr == "above" ? ProcessPriorityClass.AboveNormal : ProcessPriorityClass.Normal;
                }
                catch (Exception) { }
                window = IntPtr.Zero;
                placed = 0;
                Busy(true);
                status.Text = "larp-dilih is starting (the first start compiles shaders, about 15-20 minutes). Log: " + logPath;
                watch.Start();
            }
            catch (Exception e)
            {
                Ended("larp could not be started: " + e.Message);
            }
        }

        void Ended(string text)
        {
            watch.Stop();
            if (game != null) { try { game.Dispose(); } catch (Exception) { } game = null; }
            if (log != null) { lock (log) { log.Dispose(); } log = null; }
            window = IntPtr.Zero;
            if (quitting) { Application.Exit(); return; }
            // What the F10 menu changed in this run shows in the rows.
            Pull();
            store.Save();
            Fill();
            Busy(false);
            status.Text = text;
            WindowState = FormWindowState.Normal;
            Activate();
        }

        // The last "Error: ..." line larp wrote, with a space in front; "" if none.
        string LastError()
        {
            try
            {
                game.WaitForExit();   // its output read to the end
                string found = "";
                using (FileStream f = new FileStream(logPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
                using (StreamReader r = new StreamReader(f))
                {
                    string line;
                    while ((line = r.ReadLine()) != null)
                        if (line.StartsWith("Error: ", StringComparison.Ordinal)) found = line.Substring(7);
                }
                return found.Length > 0 ? " " + found : "";
            }
            catch (Exception) { return ""; }
        }

        // ---- while the game runs (every 250 ms) ----

        void Watch()
        {
            if (game == null) return;
            if (game.HasExited)
            {
                int code = 0;
                try { code = game.ExitCode; } catch (InvalidOperationException) { }
                Ended("larp ended (code " + code + ")." + (code != 0 ? LastError() : "") + " Log: " + Path.GetFileName(logPath));
                return;
            }
            if (window == IntPtr.Zero)
            {
                game.Refresh();
                if (game.MainWindowHandle == IntPtr.Zero) return;
                window = game.MainWindowHandle;
                windowSeen = DateTime.Now;
                WindowState = FormWindowState.Minimized;
                return;
            }
            // As the owner's TV script did: 2 s after the window appears it is restored and moved onto the chosen
            // display, at that display's size; a second later Alt+Enter, which larp answers with a borderless window
            // over the display the window is on (larp_gpu::host alt_enter).
            double since = (DateTime.Now - windowSeen).TotalSeconds;
            if (placed == 0 && since >= 2)
            {
                placed = 1;
                Screen target = null;
                foreach (Screen s in Screen.AllScreens) if (s.DeviceName == Settings.Value(store, opts, "display")) target = s;
                if (target != null && Screen.FromHandle(window).DeviceName != target.DeviceName)
                {
                    Native.ShowWindow(window, 9);   // SW_RESTORE
                    Rectangle b = target.Bounds;
                    Native.SetWindowPos(window, IntPtr.Zero, b.X, b.Y, b.Width, b.Height, 0x0040);   // SWP_SHOWWINDOW
                }
            }
            else if (placed == 1 && since >= 3)
            {
                placed = 2;
                // WM_SYSKEYDOWN, VK_RETURN, with the Alt bit (29) and Enter's scan code.
                if (Settings.Value(store, opts, "window") == "borderless")
                    Native.PostMessage(window, 0x0104, (IntPtr)0x0D, (IntPtr)(1 | (0x1C << 16) | (1 << 29)));
            }
        }
    }

    // What few players change, in a window of its own: the rows of Group.Advanced, Further switches, the
    // folders, and the buttons for what Play otherwise does by itself.
    class AdvancedForm : ScaledForm
    {
        readonly Store store;
        readonly TextBox cacheBox, dataBox, streamlineBox, bindingsBox, extraBox;

        public AdvancedForm(MainForm main, Store store, Opt[] opts)
        {
            this.store = store;
            Text = "Advanced";
            FormBorderStyle = FormBorderStyle.FixedDialog;
            MaximizeBox = false; MinimizeBox = false; ShowInTaskbar = false;
            StartPosition = FormStartPosition.CenterParent;
            BackColor = Theme.Back;
            AutoScaleMode = AutoScaleMode.None;
            const int m = 24, pad = 18, leftW = 536, gap = 12, helpW = 300, w = leftW - 2 * pad, top = 20;
            HelpPane help = new HelpPane();
            Section rows = new Section("Advanced");
            OptionsPanel panel = new OptionsPanel(store, help, w, Settings.In(opts, Group.Advanced));
            panel.Location = new Point(pad, 38);
            int y = panel.Bottom + (OptionsPanel.RowPitch - 28);
            Label extraLabel = Theme.Label("Further switches", Theme.Body, Theme.Text);
            extraLabel.Location = new Point(pad, y + 5);
            FieldBox extraField = new FieldBox(true);
            extraBox = extraField.Box;
            extraBox.ScrollBars = ScrollBars.Vertical;
            extraBox.Font = Theme.Mono;
            extraField.SetBounds(pad + OptionsPanel.LabelWidth, y, w - OptionsPanel.LabelWidth, 50);
            extraBox.Text = store.Get("extra", "").Replace("\n", "\r\n");
            extraBox.Enter += delegate { help.Set("Further switches", "One NAME=value a line, for example REFLEX=boost (LARP_ is put in front). They override the lists. A setting given here is fixed for the run: the F10 menu cannot change it."); };
            rows.Controls.AddRange(new Control[] { panel, extraLabel, extraField });
            rows.SetBounds(m, top, leftW, y + 50 + 18);
            Section folders = new Section("Folders");
            cacheBox = MainForm.PathRow(folders, "Cache folder", pad, 38, w, delegate { PickFolder("cache_dir", "A folder for larp's caches (translated shaders and pipelines: several GB). Cancel to go back to the default."); });
            dataBox = MainForm.PathRow(folders, "Data folder", pad, 38 + 34, w, delegate { PickFolder("data_dir", "The folder of the game's saves and settings (the F10 menu's too). Cancel to go back to the default."); });
            streamlineBox = MainForm.PathRow(folders, "Streamline folder", pad, 38 + 68, w, PickStreamline);
            bindingsBox = MainForm.PathRow(folders, "Mouse and keys", pad, 38 + 102, w, PickBindings);
            folders.SetBounds(m, rows.Bottom + gap, leftW, 38 + 102 + 28 + 18);
            help.Place(m + leftW + gap, top, helpW, folders.Bottom - top);
            y = folders.Bottom + 14;
            int x = m;
            // Each closes this window and is done by the main one, whose status line says how it went.
            Controls.Add(Do(help, ref x, y, 150, "Precompile shaders", delegate { main.Precompile(false, null); },
                "Translates the game's shaders and makes the pipelines now, in a console window with a progress bar. Play does this by itself when something changed."));
            Controls.Add(Do(help, ref x, y, 104, "Shader heap", main.ShaderHeap,
                "NVIDIA cards: larp puts the driver's larger shader heap into its driver profile, which needs administrator rights once. The first Play does this; here it can be done again."));
            Controls.Add(Do(help, ref x, y, 84, "Low-end", main.LowEnd,
                "For a PC with 16 GB of RAM, a card with 8 GB or a 6-core processor: sets DLSS (RTX cards) or FSR at Performance, textures one level down, 30 fps and no frame generation. Each can be changed again in the lists."));
            Button close = Theme.Button("Close", false);
            close.SetBounds(m + leftW + gap + helpW - 84, y, 84, 32);
            close.Click += delegate { Close(); };
            Controls.AddRange(new Control[] { rows, folders, help, close });
            ClientSize = new Size(leftW + gap + helpW + 2 * m, y + 32 + 18);
            CancelButton = close;
            ActiveControl = close;
            FormClosing += delegate { store.Set("extra", extraBox.Text.Replace("\r", "")); store.Save(); };
            ShowPaths();
        }

        // A button at x (moved on past it): its text in the help card while the mouse or the keyboard is on it.
        Button Do(HelpPane help, ref int x, int y, int width, string text, Action act, string about)
        {
            Button b = Theme.Button(text, false);
            b.SetBounds(x, y, width, 32);
            x += width + 8;
            EventHandler say = delegate { help.Set(text, about); };
            b.MouseEnter += say;
            b.Enter += say;
            b.Click += delegate { Close(); act(); };
            return b;
        }

        void ShowPaths()
        {
            string larp = Settings.LarpExe();
            string root = larp != null ? Settings.Root(larp) : Path.GetDirectoryName(Application.ExecutablePath);
            cacheBox.Text = Settings.Folder(store, "cache_dir", "(default: " + Path.Combine(root, "cache") + ")");
            dataBox.Text = Settings.Folder(store, "data_dir", "(default: " + Path.Combine(root, "data") + ")");
            streamlineBox.Text = Settings.Folder(store, "streamline_dir", "(default: streamline beside larp.exe)");
            string bindings = store.Get("bindings", "");
            bindingsBox.Text = bindings.Length > 0 && File.Exists(bindings) ? bindings : "(not set: a pad only)";
        }

        // Cancel: back to the default.
        void PickFolder(string key, string about)
        {
            using (FolderBrowserDialog d = new FolderBrowserDialog())
            {
                d.Description = about;
                d.ShowNewFolderButton = true;
                store.Set(key, d.ShowDialog(this) == DialogResult.OK ? Path.GetFullPath(d.SelectedPath) : "");
                store.Save();
                ShowPaths();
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

        // Cancel: larp's own place (a streamline folder beside larp.exe).
        void PickStreamline()
        {
            using (FolderBrowserDialog d = new FolderBrowserDialog())
            {
                d.Description = "The folder of NVIDIA's Streamline SDK (its bin\\x64 holds sl.interposer.dll), for DLSS frame generation through Streamline. Cancel for larp's default: a streamline folder beside larp.exe.";
                d.ShowNewFolderButton = false;
                string found = "";
                if (d.ShowDialog(this) == DialogResult.OK)
                {
                    found = InterposerFolder(d.SelectedPath, 3);
                    if (found == null)
                    {
                        MessageBox.Show(this, "No sl.interposer.dll in that folder or below it.", "larp-dilih", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                        return;
                    }
                }
                store.Set("streamline_dir", found);
                store.Save();
                ShowPaths();
            }
        }

        // larp's bindings.ini (keys and mouse as a pad; mouse sensitivity and inverted Y are lines of it). Cancel: none.
        void PickBindings()
        {
            using (OpenFileDialog d = new OpenFileDialog())
            {
                d.Title = "larp's mouse and keyboard bindings (bindings.ini). Cancel: a pad only.";
                d.Filter = "Bindings (*.ini)|*.ini|All files (*.*)|*.*";
                store.Set("bindings", d.ShowDialog(this) == DialogResult.OK ? d.FileName : "");
                store.Save();
                ShowPaths();
            }
        }
    }

    static class Program
    {
        [STAThread]
        static void Main(string[] args)
        {
            // What Play would start, for a look and for the tests: `larp-launcher.exe --print-env > file`
            // (a window program: its text shows only where the output is redirected).
            if (args.Length > 0 && args[0] == "--print-env")
            {
                string larp = Settings.LarpExe();
                if (larp == null)
                {
                    Console.WriteLine("# larp.exe is not beside this launcher: as if it were in bin\\ beside it");
                    larp = Path.Combine(Path.Combine(Path.GetDirectoryName(Application.ExecutablePath), "bin"), "larp.exe");
                }
                Console.Write(Settings.Describe(Store.Load(), Settings.Options(), larp));
                return;
            }
            Native.SetProcessDPIAware();
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            bool first;
            using (Mutex one = new Mutex(true, "LarpLauncher-3f9a", out first))
            {
                if (!first)
                {
                    MessageBox.Show("The larp-dilih launcher is running already.", "larp-dilih", MessageBoxButtons.OK, MessageBoxIcon.Information);
                    return;
                }
                Application.Run(new MainForm());
            }
        }
    }
}
