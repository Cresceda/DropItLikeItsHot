// The larp launcher: one window for what is set before the game starts, then it starts
// `larp.exe run "<game.exe>" --execute -- -skipToIIS` with those settings as LARP_* variables and
// writes larp's output to a log file. The look and most of the code are DILIH's launcher's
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
            return "This PC has " + string.Join(" and ", low.ToArray()) + ": less than larp needs to run smoothly. Press Low-end for lighter settings, and close other programs (browsers too) while you play.";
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
                pick("upscaler_mode", small ? "0.5" : vram >= 19.5 ? "0.6666667" : "0.58");
            }
            if (small) pick("textures", "1");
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
    static class Settings
    {
        // "From the F10 menu": the variable is not set, so the choice saved by the game's own menu (F10, kept in
        // the data folder) applies; a variable set here wins over that menu at every start.
        const string Menu = "menu";
        const string MenuName = "As set in the game (F10 menu)";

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
            // larp's 16:9 sizes, the 21:9 and 32:9 ones (made the game's own display mode, after gamingwithhomie/larp
            // 8e0097f14), and the size of a monitor here that is wider than 16:9 (up to 1600 lines: never 4K).
            List<string> sizes = new List<string> { "2560x1440", "1920x1080", "1664x936", "1280x720", "2560x1080", "3440x1440", "5120x1440" };
            List<string> sizeNames = new List<string> { "2560x1440 (default)", "1920x1080", "1664x936", "1280x720", "2560x1080 (21:9)", "3440x1440 (21:9)", "5120x1440 (32:9)" };
            foreach (Screen screen in all)
            {
                Rectangle b = screen.Bounds;
                string size = b.Width + "x" + b.Height;
                if ((long)b.Width * 9 > (long)b.Height * 16 && b.Height >= 720 && b.Height <= 1600 && !sizes.Contains(size))
                {
                    sizes.Add(size);
                    sizeNames.Add(size + " (a monitor's own)");
                }
            }
            List<Opt> list = new List<Opt>(new Opt[] {
                new Opt("console", "Console", false, "series-x",
                    new string[] { "series-x", "series-s" },
                    new string[] { "Xbox Series X (default)", "Xbox Series S (lighter)" },
                    "The console the game is told it runs on (larp run --console): its device type and memory. Series S sets the game's lighter settings and a smaller budget for streamed textures."),
                new Opt("resolution", "Resolution", false, "2560x1440", sizes.ToArray(), sizeNames.ToArray(),
                    "The game's output size (LARP_RESOLUTION): its window, its back buffers and the targets sized from them. The game takes it once, at its start, so it is set here and not in the F10 menu. A 21:9 or 32:9 size (2560x1080, 3440x1440, 5120x1440, a monitor's own) becomes the game's own display mode, for an ultrawide monitor of that size with the window fullscreen borderless; the HUD stays a centered 16:9 (the HUD rows move the radar). A 16:9 size on a wider monitor is shown with black bars at the sides (LARP_STRETCH=1 in the extra box stretches it)."),
                new Opt("display", "Display", false, Screen.PrimaryScreen.DeviceName, screens.ToArray(), screenNames.ToArray(),
                    "The monitor or TV the game is shown on. Once the game's window appears, it is moved there. Choose a resolution of that display's size for a sharp picture (1920x1080 for a 1080p TV)."),
                new Opt("window", "Window", false, "borderless",
                    new string[] { "borderless", "window" },
                    new string[] { "Fullscreen borderless (default)", "With a caption" },
                    "Fullscreen borderless: once the window is on its display, the launcher gives it the Alt+Enter that larp answers by making it a borderless window over that display. Alt+Enter in the game switches back and forth at any time."),
                new Opt("hud_placement", "HUD placement", false, Menu,
                    new string[] { Menu, "centered", "screen edges" },
                    new string[] { MenuName, "Centered (larp's default)", "Radar at the screen's edge" },
                    "With a 21:9 or 32:9 resolution: the radar stays with the rest of the HUD in the centered 16:9, or goes to the screen's left edge (LARP_HUD_PLACEMENT; also live in the F10 menu). Nothing changes at a 16:9 resolution."),
                new Opt("hud_scale", "HUD scale", false, Menu,
                    new string[] { Menu, "50%", "75%", "100%", "125%", "150%" },
                    new string[] { MenuName, "50%", "75%", "100% (larp's default)", "125%", "150%" },
                    "With a 21:9 or 32:9 resolution: the radar's size, anchored at the bottom left (LARP_HUD_SCALE; also live in the F10 menu). Nothing changes at a 16:9 resolution."),
                new Opt("upscaler", "Upscaler", false, Menu,
                    new string[] { Menu, "dlss", "dlss-rr", "fsr", "off" },
                    new string[] { MenuName, "NVIDIA DLSS", "NVIDIA DLSS + Ray Reconstruction", "AMD FSR", "Off (the game's own)" },
                    "What upscales the picture (LARP_UPSCALER): NVIDIA DLSS (RTX cards; nvngx_dlss.dll in the dlss folder beside larp.exe), AMD FSR (FSR 4 on the AMD cards that have it, else 3.1; the fsr folder beside larp.exe), or the game's own, which renders at two thirds of the output size. dlss-rr: DLSS Ray Reconstruction (nvngx_dlssd.dll in the dlss folder). larp's default: DLSS where the card has it, else FSR. On AMD and Intel cards the DLSS choices give FSR."),
                new Opt("upscaler_mode", "Upscaler quality", false, Menu,
                    new string[] { Menu, "0.6666667", "0.58", "0.5", "0.3333333" },
                    new string[] { MenuName, "Quality (67%)", "Balanced (58%)", "Performance (50%)", "Ultra performance (33%)" },
                    "The render size while DLSS or FSR upscales, each side as a part of the output's (LARP_UPSCALER_SCALE). A smaller scene is less work for the card; where the processor is the limit it changes nothing. larp's default: Performance."),
                new Opt("sharpening", "Sharpening", false, Menu,
                    new string[] { Menu, "off", "0.3", "0.5", "0.8" },
                    new string[] { MenuName, "Off", "Light (0.3)", "Medium (0.5)", "Strong (0.8)" },
                    "Sharpening of the upscaled picture (LARP_SHARPENING): FSR's own under FSR, NVIDIA Image Scaling's or AMD CAS's under DLSS (the next row), none with the game's own upscaler."),
                new Opt("sharpen_mode", "DLSS sharpener", false, "nis",
                    new string[] { "nis", "cas" },
                    new string[] { "NVIDIA Image Scaling (default)", "AMD FidelityFX CAS" },
                    "Which sharpener runs on DLSS's picture at the Sharpening row's strength (LARP_SHARPEN_MODE). Off while Sharpening is Off; FSR always uses its own."),
                new Opt("lumasharpen", "Luma sharpen", false, "off",
                    new string[] { "off", "0.4", "0.65", "1.0" },
                    new string[] { "Off (default)", "Light (0.4)", "Medium (0.65)", "Strong (1.0)" },
                    "Sharpening of the finished picture's brightness after the game's colour grading, before the HUD (LARP_LUMASHARPEN; its limit LARP_LUMASHARPEN_CLAMP, 0.035). Works with any upscaler."),
                new Opt("vibrance", "Vibrance", false, "off",
                    new string[] { "off", "0.15", "0.3", "0.5", "-0.3" },
                    new string[] { "Off (default)", "Light (0.15)", "Medium (0.3)", "Strong (0.5)", "Less colour (-0.3)" },
                    "More colour in dull colours than in vivid ones, after the game's colour grading, before the HUD (LARP_VIBRANCE). Greys stay grey."),
                new Opt("framegen", "Frame generation", false, Menu,
                    new string[] { Menu, "off", "dlss-2x", "dlss-3x", "dlss-4x", "fsr-2x" },
                    new string[] { MenuName, "Off", "DLSS, 2x (RTX 40 and 50)", "DLSS, 3x (RTX 50)", "DLSS, 4x (RTX 50)", "AMD FSR, 2x (any card)" },
                    "Pictures generated between the game's frames (LARP_FRAME_GENERATION, LARP_FRAME_GENERATOR): smoother, not more responsive. Needs DLSS or FSR upscaling. DLSS frame generation goes through NVIDIA Streamline (the Streamline folder above, or a streamline folder beside larp.exe). On AMD and Intel cards the DLSS choices give FSR's."),
                new Opt("fps", "Frame rate", false, "60",
                    new string[] { "30", "40", "60" },
                    new string[] { "30 fps (the game's own)", "40 fps", "60 fps (default)" },
                    "The frames a second the game aims for (LARP_FRAME_RATE): its frame interval and the least step of its game clock."),
                new Opt("textures", "Texture detail", false, Menu,
                    new string[] { Menu, "0", "1", "2" },
                    new string[] { MenuName, "Full", "1 level down (less card memory)", "2 levels down" },
                    "The levels below the game's choice every streamed texture is asked for (LARP_TEXTURE_DETAIL): for a card whose memory fills."),
                new Opt("hdr", "HDR", false, "off",
                    new string[] { "off", "on" },
                    new string[] { "Off, SDR (default)", "HDR10 (Windows HDR on)" },
                    "HDR10 output (LARP_HDR=1): with Windows' HDR on for the display, the game renders HDR and larp presents it in HDR10 at the display's own brightness; with Windows' HDR off it stays SDR. The HUD's white: LARP_HDR_PAPER_WHITE (80 to 500 nits, 150) in the extra box; the peak: LARP_HDR_MAX_NITS."),
                new Opt("exposure", "Exposure", false, Menu,
                    new string[] { Menu, "-1.0", "-0.5", "0.0", "+0.5", "+1.0" },
                    new string[] { MenuName, "-1.0 EV (darker)", "-0.5 EV", "0.0 EV (larp's default)", "+0.5 EV", "+1.0 EV (brighter)" },
                    "The finished picture's brightness, in EV (LARP_EXPOSURE, -2.0 to +2.0; also live in the F10 menu, in quarter steps)."),
                new Opt("prompts", "Button prompts", false, "auto",
                    new string[] { "auto", "xbox", "playstation", "keys" },
                    new string[] { "PlayStation with a DualSense/DS4, else Xbox (default)", "Xbox", "PlayStation", "Keyboard key caps" },
                    "The button pictures in the game's prompts (LARP_PROMPTS), set at the start: Keyboard key caps show the keys and mouse buttons controls.ini binds (its defaults without one)."),
                new Opt("vignette", "Vignette", false, "off",
                    new string[] { "on", "off" },
                    new string[] { "On (the game's)", "Off (default)" },
                    "The game's darkening toward the screen's edges (LARP_NO_VIGNETTE=1 turns it off). Nothing else in the picture changes."),
                new Opt("first_person", "First person", false, Menu,
                    new string[] { Menu, "off", "on" },
                    new string[] { MenuName, "Off (larp's default)", "On" },
                    "The view from the character's eyes, on foot and driving (LARP_FIRST_PERSON; game build 1.0.2.1). F7 in the game switches it at any time (LARP_FIRST_PERSON_KEY=F8 in the extra box moves it, e.g. beside the Kerosene mod menu, which opens on F7 too), and the F10 menu has it; a choice here is set again at every start."),
                new Opt("priority", "Process priority", false, "normal",
                    new string[] { "normal", "above", "high" },
                    new string[] { "Normal", "Above normal", "High" },
                    "The priority Windows gives larp's process. Higher can steady frame times when other programs are busy."),
                new Opt("precompile", "Precompile shaders", false, "auto",
                    new string[] { "auto", "off" },
                    new string[] { "Before play, when needed (default)", "Skip" },
                    "Before the game starts, larp.exe precompile translates the game's shaders and makes the pipelines earlier runs used, on every processor, in a window of its own with a progress bar. It does so only when something changed (a new larp, other switches, new pipelines), and a run cut short goes on where it stopped. Skip: the game makes what is missing at its menu and while it plays."),
                new Opt("intro", "Intro", false, "skip",
                    new string[] { "skip", "play" },
                    new string[] { "Skip, straight to the menu (default)", "Play the intro" },
                    "Skip: the game starts with -skipToIIS, past the intro, as before. Play: without it, so the game's own intro plays first."),
                new Opt("movies", "Movies", false, "play",
                    new string[] { "play", "1", "all" },
                    new string[] { "Play them (default)", "Skip logos and intros", "Skip all (menu backgrounds stay dark)" },
                    "The game's Bink movies (LARP_SKIP_BINK): those that play once (logos, intros) can be skipped, or all of them, the looping menu backgrounds too."),
                new Opt("cvv", "NVIDIA CVV", false, "off",
                    new string[] { "off", "on" },
                    new string[] { "Off (default)", "On" },
                    "NVIDIA CPU-visible VRAM, for cards with Resizable BAR where Windows offers no GPU upload heaps (RTX 20; Windows 10 or before 24H2): larp maps card memory for the processor through NVAPI (LARP_CVV=1). Does nothing where those heaps are there or BAR1 is 256 MB."),
                new Opt("log", "Log", false, "info",
                    new string[] { "info", "warn" },
                    new string[] { "Full (for bug reports)", "Warnings only" },
                    "What a run writes to its log file (LARP_LOG). The last 8 logs are kept."),
            });
            // Only where larp would find the preview runtime and the 6.10 shaders (never in the tester package).
            if (PosFetch.Present(LarpExe()))
            {
                Opt fetch = new Opt("posfetch", "RT position fetch", false, "off",
                    new string[] { "off", "on" },
                    new string[] { "Off (default)", "On" },
                    "Ray tracing reads hit positions from the card's structures (LARP_RT_POSITION_FETCH=1): +~3 fps on RTX 50 (preview feature; dev only). Needs the Agility 1.722.0-preview runtime, the 6.10 replacement shaders and Windows Developer Mode.");
                fetch.Tip = "+~3 fps on RTX 50 (preview feature; dev only)";
                if (!PosFetch.DeveloperMode()) fetch.Disabled = "needs Windows Developer Mode";
                list.Insert(list.FindIndex(o => o.Key == "vignette") + 1, fetch);
            }
            return list.ToArray();
        }

        // The Low-end preset: DLSS (RTX cards) or FSR at Performance, textures a level down, 30 fps, no frame
        // generation. Returns what it set, for the status line.
        public static string LowEnd(Store s)
        {
            double vram;
            string card = Machine.Card(out vram) ?? "";
            string upscaler = card.IndexOf("RTX", StringComparison.OrdinalIgnoreCase) >= 0 ? "dlss" : "fsr";
            s.Set("upscaler", upscaler);
            s.Set("upscaler_mode", "0.5");
            s.Set("textures", "1");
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

        public static Dictionary<string, string> Environment_(Store s, string larp)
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
            env["LARP_RESOLUTION"] = s.Get("resolution", "2560x1440");
            env["LARP_FRAME_RATE"] = s.Get("fps", "60");
            string v = s.Get("upscaler", Menu);
            if (v != Menu) env["LARP_UPSCALER"] = v;
            v = s.Get("upscaler_mode", Menu);
            if (v != Menu) env["LARP_UPSCALER_SCALE"] = v;
            v = s.Get("sharpening", Menu);
            if (v != Menu) env["LARP_SHARPENING"] = v;
            if (s.Get("sharpen_mode", "nis") == "cas") env["LARP_SHARPEN_MODE"] = "cas";
            v = s.Get("lumasharpen", "off");
            if (v != "off") env["LARP_LUMASHARPEN"] = v;
            v = s.Get("vibrance", "off");
            if (v != "off") env["LARP_VIBRANCE"] = v;
            v = s.Get("textures", Menu);
            if (v != Menu) env["LARP_TEXTURE_DETAIL"] = v;
            v = s.Get("framegen", Menu);
            if (v == "off") env["LARP_FRAME_GENERATION"] = "off";
            else if (v != Menu)
            {
                // "dlss-3x": the generator, then the count.
                string[] parts = v.Split('-');
                env["LARP_FRAME_GENERATOR"] = parts[0];
                env["LARP_FRAME_GENERATION"] = parts[1];
            }
            if (s.Get("vignette", "off") == "off") env["LARP_NO_VIGNETTE"] = "1";
            if (s.Get("hdr", "off") == "on") env["LARP_HDR"] = "1";
            v = s.Get("exposure", Menu);
            if (v != Menu) env["LARP_EXPOSURE"] = v;
            v = s.Get("prompts", "auto");
            if (v != "auto") env["LARP_PROMPTS"] = v;
            v = s.Get("hud_placement", Menu);
            if (v != Menu) env["LARP_HUD_PLACEMENT"] = v;
            v = s.Get("hud_scale", Menu);
            if (v != Menu) env["LARP_HUD_SCALE"] = v;
            v = s.Get("first_person", Menu);
            if (v != Menu) env["LARP_FIRST_PERSON"] = v;
            v = s.Get("movies", "play");
            if (v != "play") env["LARP_SKIP_BINK"] = v;
            if (s.Get("cvv", "off") == "on") env["LARP_CVV"] = "1";
            if (s.Get("posfetch", "off") == "on" && PosFetch.Present(larp) && PosFetch.DeveloperMode()) env["LARP_RT_POSITION_FETCH"] = "1";
            if (s.Get("log", "info") == "warn") env["LARP_LOG"] = "warn";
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
    }

    class MainForm : ScaledForm
    {
        readonly Store store = Store.Load();
        readonly string here = Path.GetDirectoryName(Application.ExecutablePath);
        readonly TextBox gameBox, cacheBox, dataBox, streamlineBox, bindingsBox, extraBox;
        readonly Label status;
        readonly Button play;
        readonly OptionsPanel panel;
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
            const int m = 24, pad = 18, leftW = 536, gap = 12, helpW = 300, w = leftW - 2 * pad, full = leftW + gap + helpW, top = 76;
            Theme.Header(this, m, 20, "larp-dilih", "Runs your own copy of the game. No game files are included.");
            Button logs = Theme.Button("Logs", ButtonKind.Ghost);
            logs.SetBounds(m + full - 56, 24, 56, 32);
            logs.Click += delegate { Directory.CreateDirectory(Store.LogDir); Process.Start("explorer.exe", "\"" + Store.LogDir + "\""); };
            Button shortcut = Theme.Button("Desktop shortcut", ButtonKind.Ghost);
            shortcut.SetBounds(logs.Left - 2 - 126, 24, 126, 32);
            Button heap = Theme.Button("Shader heap", ButtonKind.Ghost);
            heap.SetBounds(shortcut.Left - 2 - 100, 24, 100, 32);
            Button lowEnd = Theme.Button("Low-end", ButtonKind.Ghost);
            lowEnd.SetBounds(heap.Left - 2 - 80, 24, 80, 32);
            Button precompile = Theme.Button("Precompile shaders", ButtonKind.Ghost);
            precompile.SetBounds(lowEnd.Left - 2 - 140, 24, 140, 32);
            precompile.Click += delegate { Precompile(false, null); };
            Section folders = new Section("Folders");
            gameBox = PathRow(folders, "Game", pad, 38, w, PickGame);
            cacheBox = PathRow(folders, "Cache folder", pad, 38 + 34, w, delegate { PickFolder("cache_dir", "A folder for larp's caches (translated shaders and pipelines: several GB). Cancel to go back to the default."); });
            dataBox = PathRow(folders, "Data folder", pad, 38 + 68, w, delegate { PickFolder("data_dir", "The folder of the game's saves and settings (the F10 menu's too). Cancel to go back to the default."); });
            streamlineBox = PathRow(folders, "Streamline folder", pad, 38 + 102, w, PickStreamline);
            bindingsBox = PathRow(folders, "Mouse and keys", pad, 38 + 136, w, PickBindings);
            folders.SetBounds(m, top, leftW, 38 + 136 + 28 + 18);
            Section rows = new Section("Settings");
            panel = new OptionsPanel(store, w, Settings.Options());
            panel.Location = new Point(pad, 38);
            int y = 38 + panel.Height + (OptionsPanel.RowPitch - 28);
            Label extraLabel = Theme.Label("Further switches", Theme.Body, Theme.Text);
            extraLabel.Location = new Point(pad, y + 5);
            FieldBox extraField = new FieldBox(true);
            extraBox = extraField.Box;
            extraBox.ScrollBars = ScrollBars.Vertical;
            extraBox.Font = Theme.Mono;
            extraField.SetBounds(pad + OptionsPanel.LabelWidth, y, w - OptionsPanel.LabelWidth, 50);
            extraBox.Text = store.Get("extra", "").Replace("\n", "\r\n");
            extraBox.Enter += delegate { panel.Help.Set("Further switches", "One NAME=value a line, for example REFLEX=boost (LARP_ is put in front). They override the lists above."); };
            extraBox.Leave += delegate { store.Set("extra", extraBox.Text.Replace("\r", "")); store.Save(); };
            rows.Controls.AddRange(new Control[] { panel, extraLabel, extraField });
            rows.SetBounds(m, folders.Bottom + gap, leftW, y + 50 + 18);
            panel.Help.Place(m + leftW + gap, top, helpW, rows.Bottom - top);
            y = rows.Bottom + 14;
            play = Theme.Button("Play", true);
            ((FlatButton)play).PlayMark = true;
            play.SetBounds(m + full - 180, y, 180, 44);
            play.Click += delegate { Play(); };
            Button quit = Theme.Button("Close", ButtonKind.Ghost);
            quit.SetBounds(play.Left - 8 - 72, y + 6, 72, 32);
            quit.Click += delegate { Close(); };
            status = new Label();
            status.Font = Theme.Small; status.ForeColor = Theme.Accent; status.UseMnemonic = false;
            status.TextAlign = ContentAlignment.MiddleLeft; status.AutoEllipsis = true;
            status.SetBounds(m + 1, y, quit.Left - 12 - m, 44);
            ToolTip whole = new ToolTip();
            status.TextChanged += delegate { whole.SetToolTip(status, status.Text); };
            shortcut.Click += delegate { status.Text = MakeShortcut() ? "A shortcut to this launcher is on the desktop." : "The shortcut could not be made."; };
            heap.Click += delegate { ShaderHeap(); };
            lowEnd.Click += delegate { status.Text = Settings.LowEnd(store); panel.Fill(); };
            lowEnd.Enter += delegate { panel.Help.Set("Low-end", "For a PC with 16 GB of RAM, a card with 8 GB or a 6-core processor: sets DLSS (RTX cards) or FSR at Performance, textures one level down, 30 fps and no frame generation. Each can be changed again in the lists."); };
            heap.Enter += delegate { panel.Help.Set("Shader heap", "NVIDIA cards: larp puts the driver's larger shader heap into its driver profile at every start, but writing the profile needs administrator rights once. This runs larp.exe nvprofile, and asks for those rights only if it needs them."); };
            Controls.AddRange(new Control[] { folders, rows, panel.Help, status, play, quit, shortcut, heap, lowEnd, precompile, logs });
            ClientSize = new Size(full + 2 * m, y + 44 + 18);
            // Taller than the screen holds (a 1080p screen with its taskbar): the window scrolls.
            int room = Screen.PrimaryScreen.WorkingArea.Height - (Height - ClientSize.Height);
            if (ClientSize.Height > room)
            {
                AutoScroll = true;
                ClientSize = new Size(ClientSize.Width + SystemInformation.VerticalScrollBarWidth, room);
            }
            AcceptButton = play;
            ActiveControl = play;
            watch.Interval = 250;
            watch.Tick += delegate { Watch(); };
            FormClosing += delegate(object sender, FormClosingEventArgs e)
            {
                store.Set("extra", extraBox.Text.Replace("\r", ""));
                store.Save();
                // larp writes to this launcher's pipe: the launcher stays (hidden) until the game ends.
                if (game != null) { e.Cancel = true; quitting = true; Hide(); }
            };
            ShowPaths();
            Shown += delegate
            {
                if (Settings.LarpExe() == null) status.Text = "larp.exe is not beside this launcher (nor in a bin folder beside it).";
                else if (!File.Exists(store.Get("game_exe", ""))) PickGame();
                string set = Recommended.ApplyIfNew(store);
                if (set != null) panel.Fill();
                string warning = Machine.Warning();
                if (status.Text.Length == 0) status.Text = set != null && warning.Length > 0 ? set + " " + warning : set ?? warning;
            };
        }

        TextBox PathRow(Control host, string label, int x, int y, int w, Action pick)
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
            string larp = Settings.LarpExe();
            string root = larp != null ? Settings.Root(larp) : here;
            string exe = store.Get("game_exe", "");
            gameBox.Text = exe.Length > 0 ? exe : "(not set)";
            cacheBox.Text = Settings.Folder(store, "cache_dir", "(default: " + Path.Combine(root, "cache") + ")");
            dataBox.Text = Settings.Folder(store, "data_dir", "(default: " + Path.Combine(root, "data") + ")");
            streamlineBox.Text = Settings.Folder(store, "streamline_dir", "(default: streamline beside larp.exe)");
            string bindings = store.Get("bindings", "");
            bindingsBox.Text = bindings.Length > 0 && File.Exists(bindings) ? bindings : "(not set: a pad only)";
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
                ShowPaths();
            }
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
                d.Description = "The folder of NVIDIA's Streamline SDK (its bin\\x64 holds sl.interposer.dll), for DLSS frame generation. Cancel for larp's default: a streamline folder beside larp.exe.";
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

        bool MakeShortcut()
        {
            try
            {
                string path = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory), "larp.lnk");
                IShellLinkW link = (IShellLinkW)new ShellLinkObject();
                link.SetPath(Application.ExecutablePath);
                link.SetWorkingDirectory(here);
                link.SetDescription("larp launcher");
                ((System.Runtime.InteropServices.ComTypes.IPersistFile)link).Save(path, false);
                return true;
            }
            catch (Exception) { return false; }
        }

        // `larp nvprofile`: exit 0 set, 1 failed, 2 needs administrator rights, 3 nothing to do here.
        void ShaderHeap()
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

        // ---- precompiling ----

        Process precompiling;

        // `larp precompile` with the game's switches, in a console window of its own (its progress bar); then
        // `then` (null: nothing). With `ifNeeded` it returns at once when nothing changed since the last one.
        void Precompile(bool ifNeeded, Action then)
        {
            if (game != null || precompiling != null) return;
            store.Set("extra", extraBox.Text.Replace("\r", ""));
            store.Save();
            string larp = Settings.LarpExe();
            if (larp == null) { status.Text = "larp.exe is not beside this launcher (nor in a bin folder beside it)."; return; }
            string exe = store.Get("game_exe", "");
            Dictionary<string, string> env = Settings.Environment_(store, larp);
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
                ProcessStartInfo i = new ProcessStartInfo(larp, args.ToString());
                i.UseShellExecute = false; i.CreateNoWindow = false;
                i.WorkingDirectory = Settings.Root(larp);
                List<string> inherited = new List<string>();
                foreach (System.Collections.DictionaryEntry e in i.EnvironmentVariables)
                    if (e.Key.ToString().StartsWith("LARP_", StringComparison.OrdinalIgnoreCase)) inherited.Add(e.Key.ToString());
                foreach (string k in inherited) i.EnvironmentVariables.Remove(k);
                foreach (KeyValuePair<string, string> p in env) i.EnvironmentVariables[p.Key] = p.Value;
                Process p2 = new Process();
                p2.StartInfo = i;
                p2.EnableRaisingEvents = true;
                p2.Exited += delegate
                {
                    BeginInvoke((MethodInvoker)delegate
                    {
                        int code = p2.ExitCode;
                        p2.Dispose();
                        precompiling = null;
                        play.Enabled = true;
                        status.Text = code == 0 ? "Shaders precompiled." : "Precompile ended with code " + code + " (the game makes what is missing itself).";
                        if (then != null) then();
                    });
                };
                p2.Start();
                precompiling = p2;
                play.Enabled = false;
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
            if (store.Get("precompile", "auto") == "auto" && File.Exists(store.Get("game_exe", ""))) Precompile(true, Launch);
            else Launch();
        }

        void Launch()
        {
            if (game != null) return;
            store.Set("extra", extraBox.Text.Replace("\r", ""));
            store.Save();
            string larp = Settings.LarpExe();
            if (larp == null) { status.Text = "larp.exe is not beside this launcher (nor in a bin folder beside it)."; return; }
            string exe = store.Get("game_exe", "");
            if (!File.Exists(exe)) { PickGame(); exe = store.Get("game_exe", ""); if (!File.Exists(exe)) return; }
            Dictionary<string, string> env = Settings.Environment_(store, larp);
            string console = store.Get("console", "series-x");
            try
            {
                Directory.CreateDirectory(env["LARP_CACHE_DIR"]);
                Directory.CreateDirectory(env["LARP_DATA_DIR"]);
                Directory.CreateDirectory(Store.LogDir);
                // The last 8 logs are kept.
                string[] old = Directory.GetFiles(Store.LogDir, "larp-*.log");
                Array.Sort(old, StringComparer.Ordinal);
                for (int n = 0; n < old.Length - 7; n++) { try { File.Delete(old[n]); } catch (IOException) { } }
                logPath = Path.Combine(Store.LogDir, "larp-" + DateTime.Now.ToString("yyyyMMdd-HHmmss") + ".log");
                log = new StreamWriter(logPath, false, new UTF8Encoding(false));
                log.AutoFlush = true;
                // Intro: skip (-skipToIIS, past the intro) or play (the game's own start).
                string arguments = "run \"" + exe + "\" --console " + console + " --execute" + (store.Get("intro", "skip") == "play" ? "" : " -- -skipToIIS");
                List<string> parts = new List<string>();
                foreach (KeyValuePair<string, string> p in env) parts.Add(p.Key + "=" + p.Value);
                parts.Sort(StringComparer.Ordinal);
                log.WriteLine("# launcher " + Application.ProductVersion + "; display=" + store.Get("display", "") + " " + store.Get("window", "borderless") + "; " + string.Join(" ", parts.ToArray()));
                log.WriteLine("> larp.exe " + arguments);
                Process p2 = new Process();
                ProcessStartInfo i = new ProcessStartInfo(larp, arguments);
                i.UseShellExecute = false; i.CreateNoWindow = true;
                i.RedirectStandardOutput = true; i.RedirectStandardError = true;
                i.StandardOutputEncoding = Encoding.UTF8; i.StandardErrorEncoding = Encoding.UTF8;
                i.WorkingDirectory = Settings.Root(larp);
                // Only these switches: none taken over from the session this was started in.
                List<string> inherited = new List<string>();
                foreach (System.Collections.DictionaryEntry e in i.EnvironmentVariables)
                    if (e.Key.ToString().StartsWith("LARP_", StringComparison.OrdinalIgnoreCase)) inherited.Add(e.Key.ToString());
                foreach (string k in inherited) i.EnvironmentVariables.Remove(k);
                foreach (KeyValuePair<string, string> p in env) i.EnvironmentVariables[p.Key] = p.Value;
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
                    string pr = store.Get("priority", "normal");
                    game.PriorityClass = pr == "high" ? ProcessPriorityClass.High : pr == "above" ? ProcessPriorityClass.AboveNormal : ProcessPriorityClass.Normal;
                }
                catch (Exception) { }
                window = IntPtr.Zero;
                placed = 0;
                play.Enabled = false;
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
            play.Enabled = true;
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
                foreach (Screen s in Screen.AllScreens) if (s.DeviceName == store.Get("display", Screen.PrimaryScreen.DeviceName)) target = s;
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
                if (store.Get("window", "borderless") == "borderless")
                    Native.PostMessage(window, 0x0104, (IntPtr)0x0D, (IntPtr)(1 | (0x1C << 16) | (1 << 29)));
            }
        }
    }

    static class Program
    {
        [STAThread]
        static void Main()
        {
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
