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
[assembly: AssemblyVersion("1.2.3.0")]
[assembly: AssemblyFileVersion("1.2.3.0")]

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
        // Upscaler quality's names for an output size: the share, and the render size larp makes of it
        // (crates\larp-gpu\src\dlss.rs render_size: each side to the nearest 16 pixels, not above the output).
        public static string[] QualityNames(string resolution)
        {
            string[] names = { "DLAA", "Ultra quality", "Quality", "Balanced", "Performance", "Ultra performance" };
            double[] scales = { 1, 0.77, 2.0 / 3, 0.58, 0.5, 1.0 / 3 };
            for (int n = 0; n < names.Length; n++)
            {
                List<string> sides = new List<string>();
                foreach (string side in resolution.Split('x'))
                    sides.Add((Math.Max(1, Math.Min((int)Math.Floor(int.Parse(side) * scales[n] / 16 + 0.5), int.Parse(side) / 16)) * 16).ToString());
                names[n] += string.Format(" {0:0}% · {1}", scales[n] * 100, string.Join("x", sides.ToArray()));
            }
            return names;
        }

        // "21:9" or "32:9" for a size wider than 16:9 (ultrawide), null for the others.
        public static string Shape(string size)
        {
            string[] side = size.Split('x');
            double wide = double.Parse(side[0]) / double.Parse(side[1]);
            return wide <= 16.0 / 9 + 0.01 ? null : wide > 3 ? "32:9" : "21:9";
        }

        // Every row. A new one is one entry here: its group says where it is shown, Ini or Env where larp
        // reads it (launcher\tests check both against larp's source). Two values make segments, more a list,
        // unless Kind says otherwise; Notes are a line about each value in the open list, Tags a word beside it.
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
            // larp's 16:9 sizes, then the 21:9 and 32:9 ones and the size of a monitor here that is wider than
            // 16:9 (up to 1600 lines: never 4K); the main display's own size first.
            string own = Screen.PrimaryScreen.Bounds.Width + "x" + Screen.PrimaryScreen.Bounds.Height;
            List<string> sizes = new List<string>(new string[] { "2560x1440", "3840x2160", "1920x1080", "1664x936", "1280x720", "2560x1080", "3440x1440", "5120x1440" });
            foreach (Screen screen in all)
            {
                Rectangle b = screen.Bounds;
                if (Shape(b.Width + "x" + b.Height) != null && b.Height >= 720 && b.Height <= 1600 && !sizes.Contains(b.Width + "x" + b.Height)) sizes.Add(b.Width + "x" + b.Height);
            }
            if (sizes.Remove(own)) sizes.Insert(0, own);
            const string f10 = " Also in the game's F10 menu: a change made there shows here.";
            List<Opt> list = new List<Opt>();

            // ---- the main window: Game ----
            Opt resolution = new Opt(Group.Main, "resolution", "Resolution", "2560x1440", sizes.ToArray(), sizes.ToArray(),
                "The game's output size: its window and everything sized from it. The game takes it once, at its start, so it is set here and not in the F10 menu. A 21:9 or 32:9 size is for an ultrawide monitor of that size with Borderless fullscreen; the HUD stays a centered 16:9 (the HUD rows in Advanced move the radar). A 16:9 size on a wider monitor is shown with black bars at the sides.")
                { Env = "LARP_RESOLUTION", Tags = sizes.ConvertAll(v => v != own ? Shape(v) : Shape(v) == null ? "this display" : Shape(v) + ", this display").ToArray() };
            list.Add(resolution);
            list.Add(new Opt(Group.Main, "window", "Display mode", "borderless",
                new string[] { "borderless", "window" },
                new string[] { "Borderless fullscreen", "Windowed" },
                "Borderless fullscreen: about 3 seconds after the game's window appears the launcher gives it Alt+Enter, which makes it a borderless window over its display. Alt+Enter in the game switches back and forth at any time. larp has no exclusive fullscreen."));
            // Only with a second display: once the game's window appears, it is moved there.
            if (all.Length > 1)
                list.Add(new Opt(Group.Main, "display", "Display", Screen.PrimaryScreen.DeviceName, screens.ToArray(), screenNames.ToArray(),
                    "The monitor or TV the game is shown on. Once the game's window appears, it is moved there. Choose a resolution of that display's size for a sharp picture (1920x1080 for a 1080p TV)."));
            list.Add(new Opt(Group.Main, "hdr", "HDR", "off",
                new string[] { "off", "on" },
                new string[] { "Off (SDR)", "HDR10" },
                "HDR10 output: with Windows' HDR on for the display, the game renders HDR and larp shows it in HDR10 at the display's own brightness; with Windows' HDR off it stays SDR. The HUD's white: HDR_PAPER_WHITE (80 to 500 nits, 150) in Further switches; the peak: HDR_MAX_NITS.") { Env = "LARP_HDR", Sets = new string[] { null, "1" } });
            list.Add(new Opt(Group.Main, "upscaler", "Upscaler", "dlss",
                new string[] { "dlss", "fsr", "dittosr", "off" },
                new string[] { "NVIDIA DLSS", "AMD FSR", "DittoSR", "Off" },
                "What upscales the picture: NVIDIA DLSS (RTX cards), AMD FSR (FSR 4 on the AMD cards that have it, else 3.1), or the game's own, which renders at two thirds of the output size. On AMD and Intel cards DLSS gives FSR. Ray Reconstruction is the row below." + f10)
                { Ini = "upscaler", Notes = new string[] { "RTX cards.", "Any card. FSR 4 on the AMD cards that have it, else 3.1.", "Not shipped with larp: its dittosr folder beside larp.exe.", "The game's own upscaling, from two thirds of the size." } });
            // Owner 2026-12-06: Ray Reconstruction a row of its own under DLSS, with its model. settings.ini keeps
            // one key for both (upscaler = dlss-rr): Pull and Push turn it into these two rows and back.
            list.Add(new Opt(Group.Main, "rr", "Ray Reconstruction", "off",
                new string[] { "off", "on" },
                new string[] { "Off", "On" },
                "With NVIDIA DLSS only: DLSS Ray Reconstruction denoises the ray tracing as it upscales, for cleaner reflections, shadows and bounce light, at about 2 ms more card time a frame (RTX 5080). Its render size is the Upscaler quality row's. With another upscaler, or on an AMD or Intel card, it does nothing." + f10)
                { Notes = new string[] { "Plain DLSS.", "Cleaner ray tracing, a little slower. RTX cards." } });
            list.Add(new Opt(Group.Main, "rr_model", "RR model", "default",
                new string[] { "default", "d", "e", "f" },
                new string[] { "Default", "D", "E", "F" },
                "Which of NVIDIA's Ray Reconstruction models runs, when Ray Reconstruction is on. Default lets the driver choose. D, E and F are NVIDIA's other models, not yet compared in larp: try one if fire, smoke or water looks smeared.")
                { Env = "LARP_DLSS_RR_PRESET", Sets = new string[] { null, "d", "e", "f" },
                  Notes = new string[] { "The driver's choice.", "NVIDIA's model D.", "NVIDIA's model E.", "NVIDIA's model F." } });
            list.Add(new Opt(Group.Main, "upscaler_mode", "Upscaler quality", "performance",
                new string[] { "dlaa", "ultra quality", "quality", "balanced", "performance", "ultra performance" }, QualityNames("2560x1440"),
                "The render size while DLSS or FSR upscales, each side as a part of the output's (shown for the Resolution chosen). A smaller scene is less work for the card; where the processor is the limit it changes nothing." + f10)
                { Ini = "upscaler_mode", NamesFor = s => QualityNames(resolution.Of(s)),
                  Notes = new string[] { "The full size, anti-aliasing only: sharpest, heaviest.", "Between DLAA and Quality.", "Sharper, more work for the card.", "Between Quality and Performance.", "Less work for the card.", "The softest picture, the least work." } });
            list.Add(new Opt(Group.Main, "framegen", "Frame generation", "off",
                new string[] { "off", "2x", "3x", "4x" },
                new string[] { "Off", "2x", "3x", "4x" },
                "Pictures generated between the game's frames: smoother, not more responsive. Needs DLSS or FSR upscaling. DLSS frame generation is larp's own through the driver (no Streamline needed): 2x on RTX 40 and 50 cards, 3x and 4x on RTX 50; a larger request than the card can do gives what it can. FSR makes 2x on any card. The generator and its backend are in Advanced." + f10)
                { Ini = "frame_generation", Kind = Kind.Segments, Tags = new string[] { null, null, "RTX 50", "RTX 50" } });
            list.Add(new Opt(Group.Main, "fps", "Frame rate cap", "60",
                new string[] { "30", "40", "60" },
                new string[] { "30 fps", "40 fps", "60 fps" },
                "The frames a second the game aims for: its frame interval and the least step of its game clock." + f10)
                { Ini = "frame_rate", Kind = Kind.Segments });
            list.Add(new Opt(Group.Main, "raytracing", "Ray tracing", "auto",
                new string[] { "auto", "ultra", "high", "medium", "low", "custom" },
                new string[] { "Auto", "Ultra", "High", "Medium", "Low", "Custom (set in F10)" },
                "The game's ray-traced shadows: the sun's, the lamps' and those of moving things and distant lights, and the detail of the structures the rays are traced through. Soft shadows are a separate setting (in the F10 menu), Low by default." + f10)
                {
                    Inis = new string[] { "rt_directional_shadows", "rt_local_shadows", "bvh_quality", "rt_dynamic_shadows", "rt_lod_light_shadows" },
                    Presets = new string[][] {
                        new string[] { "default", "default", "default", "default", "default" },
                        new string[] { "ultra", "ultra", "ultra", "on", "on" },
                        new string[] { "high", "high", "high", "on", "on" },
                        new string[] { "medium", "medium", "medium", "default", "default" },
                        // The sun stays Medium (its Low gave blocky tiles); lamp shadows Low drew clean with the 1.2.3 shadow fixes (N12-sb-lo).
                        new string[] { "medium", "low", "low", "default", "off" },
                        null },
                    Notes = new string[] { "The game's own for the console chosen, with structures and soft shadows at Low and sun shadows Medium at least.", "Slowest: the most detailed sun and lamp shadows.", "More detailed shadows than Medium, more work for the card.", "What larp is tested with.",
                        "Fastest: less detailed lamp shadows and structures, no distant-light shadows; the sun's stay Medium (its Low gives blocky tiles).", "A mix chosen in the F10 menu: Play leaves it as it is." }
                });
            list.Add(new Opt(Group.Main, "console", "Console", "series-x",
                new string[] { "series-x", "series-s" },
                new string[] { "Xbox Series X", "Xbox Series S (lighter)" },
                "The console the game is told it runs on. Series S sets the game's lighter settings and a smaller budget for streamed textures."));

            list.Add(new Opt(Group.Main, "first_person", "First person", "off",
                new string[] { "off", "on" },
                new string[] { "Off", "On" },
                "The view from the character's eyes, on foot and driving (game build 1.0.2.1). F7 in the game switches it at any time." + f10) { Ini = "first_person" });

            // ---- the main window: Picture ----
            list.Add(new Opt(Group.Picture, "vignette", "Vignette", "off",
                new string[] { "off", "on" },
                new string[] { "Off", "On (the game's)" },
                "The game's darkening toward the screen's edges. Nothing else in the picture changes.") { Env = "LARP_NO_VIGNETTE", Sets = new string[] { "1", null } });
            // The game's own effects: Off leaves one out (LARP_NO_...=1).
            string[] effects = {
                "gradient", "Screen gradient", "LARP_NO_SCREEN_GRADIENT", "The game's dark screen edges: the colour gradients down and across the screen that darken the top, bottom and sides, most at night.",
                "overlay", "Screen overlay", "LARP_NO_SCREEN_OVERLAY", "The full-screen texture the game blends over the picture.",
                "flare", "Lens flare", "LARP_NO_LENS_FLARE", "The game's lens flares: the ghosts and halos of bright light and the star streaks of bright points.",
                "dof", "Depth of field", "LARP_NO_DOF", "The blur of what is nearer or farther than the focus. Off: everything in focus." };
            for (int n = 0; n < effects.Length; n += 4)
                list.Add(new Opt(Group.Picture, effects[n], effects[n + 1], "on", new string[] { "off", "on" }, new string[] { "Off", "On (the game's)" }, effects[n + 3])
                    { Env = effects[n + 2], Sets = new string[] { "1", null } });
            list.Add(new Opt(Group.Picture, "sharpening", "Sharpening", "off",
                new string[] { "off", "0.1", "0.2", "0.3", "0.4", "0.5", "0.6", "0.7", "0.8", "0.9", "1" },
                new string[] { "Off", "0.1", "0.2", "0.3 (light)", "0.4", "0.5 (medium)", "0.6", "0.7", "0.8 (strong)", "0.9", "1.0" },
                "Sharpening of the upscaled picture: FSR's own under FSR, NVIDIA Image Scaling's or AMD CAS's under DLSS (DLSS sharpener, in Advanced), none with the game's own upscaler." + f10) { Ini = "upscaler_sharpening", Kind = Kind.Slider });
            list.Add(new Opt(Group.Picture, "lumasharpen", "Luma sharpen", "0",
                new string[] { "0", "0.2", "0.4", "0.65", "0.8", "1.0" },
                new string[] { "Off", "0.2", "0.4 (light)", "0.65 (medium)", "0.8", "1.0 (strong)" },
                "Sharpening of the finished picture's brightness after the game's colour grading, before the HUD. Works with any upscaler.") { Env = "LARP_LUMASHARPEN", Kind = Kind.Slider });
            list.Add(new Opt(Group.Picture, "vibrance", "Vibrance", "0",
                new string[] { "-0.3", "-0.15", "0", "0.15", "0.3", "0.5" },
                new string[] { "-0.3 (less colour)", "-0.15", "Off", "0.15 (light)", "0.3 (medium)", "0.5 (strong)" },
                "More colour in dull colours than in vivid ones, after the game's colour grading, before the HUD. Greys stay grey. Left of Off: less colour.") { Env = "LARP_VIBRANCE", Kind = Kind.Slider });
            list.Add(new Opt(Group.Picture, "exposure", "Exposure", "0.0",
                new string[] { "-2.0", "-1.5", "-1.0", "-0.75", "-0.5", "-0.25", "0.0", "+0.25", "+0.5", "+0.75", "+1.0", "+1.5", "+2.0" },
                new string[] { "-2.0 EV", "-1.5 EV", "-1.0 EV", "-0.75 EV", "-0.5 EV", "-0.25 EV", "Off", "+0.25 EV", "+0.5 EV", "+0.75 EV", "+1.0 EV", "+1.5 EV", "+2.0 EV" },
                "The finished picture's brightness, in EV: left darker, right brighter." + f10) { Ini = "exposure", Kind = Kind.Slider });
            list.Add(new Opt(Group.Picture, "textures", "Texture detail", "full",
                new string[] { "full", "1 level down", "2 levels down" },
                new string[] { "Full", "1 level down", "2 levels down" },
                "Streamed textures one or two levels coarser than the game asks for: for a card whose memory fills. Each level down takes about three quarters off the nearest textures' memory." + f10)
                { Ini = "texture_detail", Kind = Kind.Segments });

            // ---- the Advanced window ----
            list.Add(new Opt(Group.Advanced, "hud_placement", "HUD placement", "centered",
                new string[] { "centered", "screen edges" },
                new string[] { "Centered", "Radar at the screen's edge" },
                "With a 21:9 or 32:9 resolution: the radar stays with the rest of the HUD in the centered 16:9, or goes to the screen's left edge. Nothing changes at a 16:9 resolution." + f10) { Ini = "hud_placement" });
            list.Add(new Opt(Group.Advanced, "hud_scale", "HUD scale", "100%",
                new string[] { "50%", "75%", "100%", "125%", "150%" },
                new string[] { "50%", "75%", "100%", "125%", "150%" },
                "With a 21:9 or 32:9 resolution: the radar's size, anchored at the bottom left. Nothing changes at a 16:9 resolution." + f10) { Ini = "hud_scale", Kind = Kind.Segments });
            list.Add(new Opt(Group.Advanced, "perf_position", "Performance panel", "top left",
                new string[] { "top left", "top centre", "top right", "bottom left", "bottom centre", "bottom right" },
                new string[] { "Top left", "Top centre", "Top right", "Bottom left", "Bottom centre", "Bottom right" },
                "Where the performance panel (F9 in the game) sits on the picture. Its layout and background are in the F10 menu's Performance overlay page." + f10) { Ini = "perf_position" });
            list.Add(new Opt(Group.Advanced, "perf_size", "Panel size", "100%",
                new string[] { "75%", "100%", "125%", "150%", "175%", "200%" },
                new string[] { "75%", "100%", "125%", "150%", "175%", "200%" },
                "The performance panel's size; its text is drawn at that size, sharp at every one." + f10) { Ini = "perf_size", Kind = Kind.Segments });
            list.Add(new Opt(Group.Advanced, "intro", "Intro", "skip",
                new string[] { "skip", "play" },
                new string[] { "Skip, straight to the menu", "Play" },
                "Skip: the game starts with -skipToIIS, past the intro. Play: without it, so the game's own intro plays first."));
            list.Add(new Opt(Group.Advanced, "movies", "Movies", "play",
                new string[] { "play", "1", "all" },
                new string[] { "Play", "Skip logos and intros", "Skip all" },
                "The game's Bink movies: those that play once (logos, intros) can be skipped, or all of them, the looping menu backgrounds too.")
                { Env = "LARP_SKIP_BINK", Sets = new string[] { null, "1", "all" }, Notes = new string[] { "As the game plays them.", "The movies that play once.", "The menu backgrounds too: they stay dark." } });
            list.Add(new Opt(Group.Advanced, "prompts", "Button prompts", "auto",
                new string[] { "auto", "xbox", "playstation", "keys" },
                new string[] { "Automatic", "Xbox", "PlayStation", "Keyboard key caps" },
                "The button pictures in the game's prompts, set at the start.")
                { Env = "LARP_PROMPTS", Sets = new string[] { null, "xbox", "playstation", "keys" },
                  Notes = new string[] { "PlayStation with a DualSense or DS4, else Xbox.", null, null, "The keys and mouse buttons controls.ini binds." } });
            list.Add(new Opt(Group.Advanced, "mouse_mode", "Mouse look", "direct",
                new string[] { "direct", "stick" },
                new string[] { "1:1 camera", "Right stick" },
                "Keyboard and mouse: the mouse turns the camera 1:1 like a PC game (no dead zone, no acceleration; menus, the map and the weapon wheel keep the stick, as does holding Alt), or it moves the right stick everywhere as before 1.2. controls.ini's mouse_mode wins.")
                { Env = "LARP_MOUSE_MODE", Sets = new string[] { null, "stick" } });
            list.Add(new Opt(Group.Advanced, "mouse_sens", "Mouse sensitivity", "1",
                new string[] { "0.25", "0.5", "0.75", "1", "1.25", "1.5", "2", "3" },
                new string[] { "0.25", "0.5", "0.75", "1.0", "1.25", "1.5", "2.0", "3.0" },
                "How far the camera turns for a mouse movement: 1.0 is 0.086 degrees a mouse count. controls.ini's sensitivity wins.")
                { Env = "LARP_MOUSE_SENS", Sets = new string[] { "0.25", "0.5", "0.75", null, "1.25", "1.5", "2", "3" }, Kind = Kind.Slider });
            list.Add(new Opt(Group.Advanced, "mouse_invert", "Invert mouse Y", "off",
                new string[] { "off", "on" },
                new string[] { "Off", "On" },
                "On: moving the mouse up looks down. controls.ini's invert_y wins.")
                { Env = "LARP_MOUSE_INVERT_Y", Sets = new string[] { null, "1" } });
            list.Add(new Opt(Group.Advanced, "vehicle_auto_center", "Vehicle camera", "auto",
                new string[] { "auto", "off", "on" },
                new string[] { "Centre after 1.5 s", "Stay where turned", "The game's" },
                "In a vehicle with the 1:1 mouse: the camera stays where the mouse turned it and centres behind the vehicle once the mouse is still 1.5 s, stays there, or centres as the game does with a pad. controls.ini's vehicle_auto_center wins.")
                { Env = "LARP_VEHICLE_AUTO_CENTER", Sets = new string[] { null, "off", "on" } });
            list.Add(new Opt(Group.Advanced, "cvv", "NVIDIA CVV", "off",
                new string[] { "off", "on" },
                new string[] { "Off", "On" },
                "NVIDIA CPU-visible VRAM, for cards with Resizable BAR where Windows offers no GPU upload heaps (RTX 20; Windows 10 or before 24H2): larp maps card memory for the processor through NVAPI. Does nothing where those heaps are there or BAR1 is 256 MB.") { Env = "LARP_CVV", Sets = new string[] { null, "1" } });
            list.Add(new Opt(Group.Advanced, "framegen_by", "Frame generator", "default",
                new string[] { "default", "dlss", "fsr", "mvfg", "ditto", "skodar" },
                new string[] { "Automatic", "NVIDIA DLSS", "AMD FSR", "MVFG", "Ditto", "Skodar" },
                "What generates the pictures of Frame generation. Either works with either upscaler; DLSS on an AMD or Intel card gives FSR's." + f10)
                { Ini = "frame_generator", Notes = new string[] { "RTX 40/50: Skodar (DLSS frame generation through the Streamline files the package ships); other RTX: DLSS; else FSR.", "RTX 40 and 50 cards; 3x and 4x on RTX 50.", "Any card; 2x only.", "larp's own, from the game's motion vectors: any card, up to 4x.", null, "DLSS frame generation through NVIDIA Streamline, which shows and paces the frames. RTX 40 and 50 cards; Streamline's files in the streamline folder. Taken at the next start." } });
            list.Add(new Opt(Group.Advanced, "fg_backend", "Frame gen. backend", "native",
                new string[] { "native", "streamline" },
                new string[] { "Native", "NVIDIA Streamline" },
                "How DLSS frame generation runs. Native: larp's own through the driver, shown and paced by larp. NVIDIA Streamline: through the Streamline SDK (the Streamline folder below, or a streamline folder beside larp.exe).") { Env = "LARP_FG_BACKEND", Sets = new string[] { null, "streamline" } });
            list.Add(new Opt(Group.Advanced, "mfg_unlocker", "MFG Unlocker", "off",
                new string[] { "off", "on" },
                new string[] { "Off", "On" },
                "Loads the MFG Unlocker mod you put in bin\\mfg\\ or beside larp.exe (its winmm.dll; not part of larp): it unlocks DLSS frame generation on cards NVIDIA doesn't enable it for. Off leaves a winmm.dll beside larp.exe unloaded.") { Env = "LARP_MFG_UNLOCKER", Sets = new string[] { "0", "1" } });
            list.Add(new Opt(Group.Advanced, "sharpen_mode", "DLSS sharpener", "nis",
                new string[] { "nis", "cas" },
                new string[] { "NVIDIA Image Scaling", "AMD FidelityFX CAS" },
                "Which sharpener runs on DLSS's picture at the Sharpening row's strength. FSR always uses its own.") { Env = "LARP_SHARPEN_MODE" });
            list.Add(new Opt(Group.Advanced, "priority", "Process priority", "normal",
                new string[] { "normal", "above", "high" },
                new string[] { "Normal", "Above normal", "High" },
                "The priority Windows gives larp's process. Higher can steady frame times when other programs are busy.") { Kind = Kind.Segments });
            list.Add(new Opt(Group.Advanced, "precompile", "Precompile", "auto",
                new string[] { "auto", "off" },
                new string[] { "Before Play, when needed", "Skip" },
                "Before the game starts, larp translates the game's shaders and makes the pipelines earlier runs used, in a window of its own with a progress bar. It does so only when something changed (a new larp, other settings, new pipelines), and a run cut short goes on where it stopped. Skip: the game makes what is missing at its menu and while it plays."));
            list.Add(new Opt(Group.Advanced, "log", "Log", "info",
                new string[] { "info", "warn" },
                new string[] { "Full (for bug reports)", "Warnings only" },
                "What a run writes to its log file. The last 8 logs are kept.") { Env = "LARP_LOG", Sets = new string[] { null, "warn" } });
            // Only where larp would find the preview runtime and the 6.10 shaders (never in the tester package).
            if (PosFetch.Present(LarpExe()))
                list.Add(new Opt(Group.Advanced, "posfetch", "RT position fetch", "off",
                    new string[] { "off", "on" },
                    new string[] { "Off", "On" },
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
            // Ray Reconstruction (a row of its own since 1.2.3): a store's or the file's dlss-rr is DLSS with it on.
            if (s.Get("upscaler", "") == "dlss-rr") { s.Set("upscaler", "dlss"); s.Set("rr", "on"); }
            string upscaler;
            if (file.TryGetValue("upscaler", out upscaler) && (upscaler == "dlss-rr" || upscaler == "dlss"))
            {
                s.Set("rr", upscaler == "dlss-rr" ? "on" : "off");
                file["upscaler"] = "dlss";
            }
            foreach (Opt o in opts)
            {
                string v;
                if (o.Ini == null || !file.TryGetValue(o.Ini, out v) || Array.IndexOf(o.Values, v) < 0) continue;
                if (first && Array.IndexOf(o.Values, s.Get(o.Key, "")) >= 0) continue;
                s.Set(o.Key, v);
            }
            // A row over several keys: the value whose texts the file holds (a key it lacks is default), else custom.
            foreach (Opt o in opts)
            {
                if (o.Inis == null) continue;
                int at = Array.FindIndex(o.Presets, p => p != null && Array.TrueForAll(o.Inis, k => (file.ContainsKey(k) ? file[k] : "default") == p[Array.IndexOf(o.Inis, k)]));
                s.Set(o.Key, at < 0 ? "custom" : o.Values[at]);
            }
        }

        // The rows that have a key in settings.ini, written there.
        public static void Push(Store s, Opt[] opts, string ini)
        {
            Dictionary<string, string> set = new Dictionary<string, string>();
            foreach (Opt o in opts) if (o.Ini != null) set[o.Ini] = o.Of(s);
            if (set.ContainsKey("upscaler") && set["upscaler"] == "dlss" && Value(s, opts, "rr") == "on") set["upscaler"] = "dlss-rr";
            // A row over several keys: each key's text for the row's value. "default" is not written for a key
            // the file does not hold; custom writes nothing.
            Dictionary<string, string> file = GameIni.Read(ini);
            foreach (Opt o in opts)
            {
                string[] texts = o.Inis == null ? null : o.Presets[Array.IndexOf(o.Values, o.Of(s))];
                for (int k = 0; texts != null && k < texts.Length; k++)
                    if (texts[k] != "default" || file.ContainsKey(o.Inis[k])) set[o.Inis[k]] = texts[k];
            }
            GameIni.Write(ini, set);
        }

        // The folder to show for a log path: the path's own folder if it is a file, else the path, made if missing.
        public static string LogFolder(string path)
        {
            if (File.Exists(path)) return Path.GetDirectoryName(path);
            Directory.CreateDirectory(path);
            return path;
        }

        // larp.exe's arguments for a run.
        public static string Arguments(Store s, Opt[] opts)
        {
            return "run \"" + s.Get("game_exe", "") + "\" --console " + Value(s, opts, "console") + " --execute" + (Value(s, opts, "intro") == "play" ? "" : " -- -skipToIIS");
        }

        // The variables of a run: the folders, the rows that have a variable, then Further switches (which win).
        public static Dictionary<string, string> Environment_(Store s, Opt[] opts, string larp)
        {
            Dictionary<string, string> env = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            string root = Root(larp), bin = Path.GetDirectoryName(larp);
            env["LARP_CACHE_DIR"] = Folder(s, "cache_dir", Path.Combine(root, "cache"));
            env["LARP_DATA_DIR"] = Folder(s, "data_dir", Path.Combine(root, "data"));
            // The F10 menu's About page: this version, and its "open the log folder".
            env["LARP_VERSION"] = Assembly.GetExecutingAssembly().GetName().Version.ToString(3);
            env["LARP_LOG_DIR"] = Store.LogDir;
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
            foreach (string item in ExtraItems(s.Get("extra", "")))
            {
                int eq = item.IndexOf('=');
                string name = item.Substring(0, eq).Trim().ToUpperInvariant();
                if (!name.StartsWith("LARP_")) name = "LARP_" + name;
                env[name] = item.Substring(eq + 1).Trim();
            }
            return env;
        }

        // Further switches: one NAME=value a line, or several on one line separated by spaces
        // ("LARP_A=0 LARP_B=0" was read as one value in 1.2) when every word of it is NAME=value;
        // a line with a value holding spaces (a folder) stays one switch.
        public static List<string> ExtraItems(string text)
        {
            List<string> items = new List<string>();
            foreach (string raw in text.Split('\n'))
            {
                string line = raw.Trim();
                if (line.Length == 0 || line.StartsWith("#") || line.IndexOf('=') <= 0) continue;
                string[] words = line.Split(new char[] { ' ', '\t' }, StringSplitOptions.RemoveEmptyEntries);
                bool each = words.Length > 1;
                foreach (string w in words) if (w.IndexOf('=') <= 0) { each = false; break; }
                if (each) items.AddRange(words); else items.Add(line);
            }
            return items;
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
            foreach (Opt o in opts)
                if (o.Inis != null) b.AppendLine(string.Join(", ", o.Inis) + " = " + (o.Presets[Array.IndexOf(o.Values, o.Of(s))] == null ? "(left alone)" : string.Join(", ", o.Presets[Array.IndexOf(o.Values, o.Of(s))])));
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
            Text = "larp-dilih 1.2.3";
            FormBorderStyle = FormBorderStyle.FixedSingle;
            MaximizeBox = false;
            StartPosition = FormStartPosition.CenterScreen;
            BackColor = Theme.Back;
            AutoScaleMode = AutoScaleMode.None;
            Pull();
            string set = Recommended.ApplyIfNew(store);
            const int m = 24, pad = 18, leftW = 536, gap = 12, helpW = 300, w = leftW - 2 * pad, full = leftW + gap + helpW, top = 76;
            Theme.Header(this, m, 20, "larp-dilih 1.2.3", "Runs your own copy of the game. No game files are included.");
            advanced = Theme.Button("Advanced...", ButtonKind.Ghost);
            advanced.SetBounds(m + full - 96, 24, 96, 32);
            advanced.Click += delegate
            {
                using (AdvancedForm d = new AdvancedForm(this, store, opts)) d.ShowDialog(this);
                Pull();   // the data folder may be another one now
                Fill();
            };
            HelpPane help = new HelpPane();
            // Under Play, where a player looks after a run that went wrong.
            Button logs = Theme.Button("Open logs folder", false);
            logs.Click += delegate
            {
                try { Process.Start("explorer.exe", "\"" + Settings.LogFolder(Store.LogDir) + "\""); }
                catch (Exception e) { status.Text = "The logs folder could not be opened: " + e.Message; }
            };
            logs.Enter += delegate { help.Set("Open logs folder", "Opens the folder of larp's logs in Explorer: one file a run, the last 8 kept. Send the newest with a bug report."); };
            Section gameCard = new Section("Game");
            gameBox = PathRow(gameCard, "Game", pad, 38, w, PickGame);
            main = new OptionsPanel(store, help, w, Settings.In(opts, Group.Main), delegate { Push(); main.Fill(); });   // the render sizes follow the resolution
            main.Location = new Point(pad, 38 + 34);
            gameCard.Controls.Add(main);
            gameCard.SetBounds(m, top, leftW, main.Bottom + 18);
            Section pictureCard = new Section("Picture");
            picture = new OptionsPanel(store, help, w, Settings.In(opts, Group.Picture), Push);
            picture.Location = new Point(pad, 38);
            pictureCard.Controls.Add(picture);
            pictureCard.SetBounds(m, gameCard.Bottom + gap, leftW, picture.Bottom + 18);
            play = Theme.Button("Play", true);
            ((FlatButton)play).PlayMark = true;
            play.Font = Theme.Head;
            play.SetBounds(m + leftW + gap, pictureCard.Bottom - 56, helpW, 56);
            play.Click += delegate { Play(); };
            help.Place(m + leftW + gap, top, helpW, play.Top - gap - top);
            status = new Label();
            status.Font = Theme.Small; status.ForeColor = Theme.Accent; status.UseMnemonic = false;
            status.TextAlign = ContentAlignment.MiddleLeft; status.AutoEllipsis = true;
            logs.SetBounds(m + full - 150, pictureCard.Bottom + 8, 150, 30);
            status.SetBounds(m + 1, pictureCard.Bottom + 6, full - 150 - 12, 32);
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
        public void Push() { string larp = Settings.LarpExe(); if (larp != null) Settings.Push(store, opts, Settings.IniFile(store, larp)); }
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

        // `larp nvprofile` (exit 0 set, 1 failed, 2 needs administrator rights, 3 nothing to do here; -1 not run,
        // also when Windows' question about the rights was cancelled), off this thread so the window stays
        // alive (it can take a minute); then `then` with the code, on this thread.
        void Nvprofile(string larp, bool elevated, Action<int> then)
        {
            Busy(true);
            status.Text = "Setting NVIDIA shader heap\u2026";
            ThreadPool.QueueUserWorkItem(delegate
            {
                int code = -1;
                try
                {
                    ProcessStartInfo i = new ProcessStartInfo(larp, "nvprofile");
                    i.UseShellExecute = elevated; i.CreateNoWindow = true; i.WindowStyle = ProcessWindowStyle.Hidden;
                    if (elevated) i.Verb = "runas";
                    using (Process p = Process.Start(i)) { p.WaitForExit(60000); if (p.HasExited) code = p.ExitCode; }
                }
                catch (System.ComponentModel.Win32Exception) { }   // 1223: the rights were refused
                try { BeginInvoke((MethodInvoker)delegate { Busy(false); status.Text = ""; then(code); }); }
                catch (InvalidOperationException) { }   // the window closed meanwhile
            });
        }

        // nvprofile, and where it needs administrator rights (2) the question `ask`, then nvprofile with them.
        // `then` gets the last code and whether the player was asked.
        void NvprofileAsking(string larp, string ask, Action<int, bool> then)
        {
            Nvprofile(larp, false, delegate(int code)
            {
                if (code != 2) { then(code, false); return; }
                if (MessageBox.Show(this, ask, "Shader heap", MessageBoxButtons.YesNo, MessageBoxIcon.Question) != DialogResult.Yes) { then(code, true); return; }
                Nvprofile(larp, true, delegate(int with) { then(with, true); });
            });
        }

        // The Shader heap button.
        public void ShaderHeap()
        {
            string larp = Settings.LarpExe();
            if (larp == null) { status.Text = "larp.exe is not beside this launcher."; return; }
            NvprofileAsking(larp, "Writing larp's NVIDIA driver profile (the larger shader heap) needs administrator rights once. Windows will ask for them. Go on?", delegate(int code, bool asked)
            {
                status.Text = code == 0 ? "Shader heap: larp's driver profile is set (from the next start of the game)."
                    : code == 3 ? "Shader heap: nothing to do here (not an NVIDIA driver)."
                    : "Shader heap: not set (code " + code + ").";
            });
        }

        // Whether the first Play's shader heap step is over for good: the profile is set (0), there is nothing to
        // do on this card (3), or the player was asked for the rights, whatever the answer: No, Windows'
        // own question cancelled (-1) or a failure after Yes are not asked again at every Play (the Shader heap
        // button under Advanced stays). A failure before any question (1, -1) is tried again, silently.
        public static bool HeapSettled(int code, bool asked) { return asked || code == 0 || code == 3; }

        // Once per PC, at the first Play: larp's NVIDIA profile (the larger shader heap) is set without asking
        // where it can be; where it needs administrator rights the player is asked once (a 3090 without it lost
        // its device, 2026-12-06). Then `then`.
        void HeapOnce(Action then)
        {
            string larp = Settings.LarpExe();
            if (larp == null || store.Get("heap_checked", "") == "1") { then(); return; }
            NvprofileAsking(larp, "larp works best on NVIDIA cards with its driver profile (a larger shader heap). Setting it needs administrator rights once; Windows will ask. Set it now?", delegate(int code, bool asked)
            {
                if (HeapSettled(code, asked)) { store.Set("heap_checked", "1"); store.Save(); }
                then();
            });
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
            if (game != null || precompiling != null || !play.Enabled) return;
            HeapOnce(delegate
            {
                if (Settings.Value(store, opts, "precompile") == "auto" && File.Exists(store.Get("game_exe", ""))) Precompile(true, Launch);
                else Launch();
            });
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
                // WM_SYSKEYDOWN, VK_RETURN, with the Alt bit (29) and Enter's scan code; bit 25 (reserved, no
                // keyboard sets it) asks larp for borderless only, never a toggle back (larp_gpu host/window_mode.rs).
                // Sent once: placed stays 2.
                if (Settings.Value(store, opts, "window") == "borderless")
                    Native.PostMessage(window, 0x0104, (IntPtr)0x0D, (IntPtr)(1 | (0x1C << 16) | (1 << 25) | (1 << 29)));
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
            OptionsPanel panel = new OptionsPanel(store, help, w, Settings.In(opts, Group.Advanced), main.Push);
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
