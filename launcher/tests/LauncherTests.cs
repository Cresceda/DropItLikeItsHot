// The launcher's logic, without its windows and without starting anything: the settings-for-this-PC rules
// (Recommended.For), every row against larp's own source (its settings.ini values and the variables larp
// reads), what a run is given (Settings.Environment_, Arguments) and the game's settings.ini (GameIni, Pull,
// Push). Run by scripts\test-launcher.ps1 with the repository's folder; exit code 1 on a failure.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Text.RegularExpressions;

namespace Larp
{
    static class LauncherTests
    {
        static int fails;

        static void Same(string what, string got, string want)
        {
            if (got == want) return;
            fails++;
            Console.WriteLine("FAIL " + what + "\n got  " + got + "\n want " + want);
        }

        static void Check(string card, double vram, double ram, int threads, int height, string want)
        {
            StringBuilder got = new StringBuilder();
            foreach (KeyValuePair<string, string> p in Recommended.For(card, vram, ram, threads, height)) got.Append(p.Key + "=" + p.Value + " ");
            Same(card ?? "no card", got.ToString().Trim(), want);
        }

        // A run's variables that come from rows or Further switches (not the folders), sorted.
        static string Env(Store s, Opt[] opts)
        {
            List<string> parts = new List<string>();
            foreach (KeyValuePair<string, string> p in Settings.Environment_(s, opts, @"X:\pkg\bin\larp.exe"))
                if (p.Key != "LARP_CACHE_DIR" && p.Key != "LARP_DATA_DIR" && p.Key != "LARP_VERSION" && p.Key != "LARP_LOG_DIR") parts.Add(p.Key + "=" + p.Value);
            parts.Sort(StringComparer.Ordinal);
            return string.Join(" ", parts.ToArray());
        }

        static Store Stored(params string[] pairs)
        {
            Store s = new Store();
            for (int n = 0; n < pairs.Length; n += 2) s.Set(pairs[n], pairs[n + 1]);
            return s;
        }

        static string Git(string repo, string arguments)
        {
            try
            {
                ProcessStartInfo i = new ProcessStartInfo("git", arguments);
                i.WorkingDirectory = repo; i.UseShellExecute = false; i.CreateNoWindow = true; i.RedirectStandardOutput = true; i.RedirectStandardError = true;
                using (Process p = Process.Start(i))
                {
                    string said = p.StandardOutput.ReadToEnd();
                    p.WaitForExit();
                    return p.ExitCode == 0 ? said : "";
                }
            }
            catch (Exception) { return ""; }
        }

        // Every row offers what larp takes: the texts of its settings.ini key's choices, a variable larp reads.
        // larp is this tree's, and for a row another branch brings (until it is merged here) that branch's.
        static void Rows(Opt[] opts, string repo)
        {
            string[] branches = { "origin/feat/larp-screenfx", "origin/port/community-features", "origin/feat/larp-mfg" };
            List<string> settings = new List<string>(new string[] { File.ReadAllText(Path.Combine(repo, @"crates\larp-game\src\settings.rs")) });
            foreach (string b in branches) settings.Add(Git(repo, "show " + b + ":crates/larp-game/src/settings.rs"));
            StringBuilder rust = new StringBuilder();
            foreach (string dir in new string[] { "crates", "apps" })
                foreach (string f in Directory.GetFiles(Path.Combine(repo, dir), "*.rs", SearchOption.AllDirectories)) rust.Append(File.ReadAllText(f));
            string all = rust.ToString();
            foreach (Opt o in opts)
            {
                Same(o.Key + ": a name for every value", o.Names.Length.ToString(), o.Values.Length.ToString());
                Same(o.Key + ": its default is in its list", (Array.IndexOf(o.Values, o.Otherwise) >= 0).ToString(), "True");
                Same(o.Key + ": no name says (default); the list tags it", string.Join("|", o.Names).Contains("default").ToString(), "False");
                foreach (string[] per in new string[][] { o.Sets, o.Notes, o.Tags, o.NamesFor == null ? null : o.NamesFor(new Store()) })
                    if (per != null) Same(o.Key + ": one for every value", per.Length.ToString(), o.Values.Length.ToString());
                if (o.Ini == null && o.Inis == null && o.Env == null)
                    Same(o.Key + ": used by the launcher itself", (Array.IndexOf(new string[] { "window", "display", "console", "priority", "precompile", "intro", "rr" }, o.Key) >= 0).ToString(), "True");
                if (o.Env != null && !all.Contains("\"" + o.Env + "\""))
                {
                    string on = Array.Find(branches, b => Git(repo, "grep -l -w " + o.Env + " " + b + " -- crates apps").Length > 0);
                    Same(o.Key + ": larp reads " + o.Env, (on != null).ToString(), "True");
                    Console.WriteLine("note " + o.Key + ": " + o.Env + " is read on " + on + ", not in this tree yet");
                }
                if (o.Inis != null)
                {
                    Same(o.Key + ": texts for every value", o.Presets.Length.ToString(), o.Values.Length.ToString());
                    for (int k = 0; k < o.Inis.Length; k++)
                    {
                        Match m = Regex.Match(settings[0], "untested\\(\"" + o.Inis[k] + "\",[^\n]*?Kind::\\w+, (\\w+), When");
                        string list = Regex.Match(settings[0], "const " + m.Groups[1].Value + ": &\\[Choice\\] = &\\[(.*?)\\];").Groups[1].Value;
                        Same(o.Key + ": settings.ini has " + o.Inis[k], (m.Success && list.Length > 0).ToString(), "True");
                        foreach (string[] texts in o.Presets)
                            if (texts != null) Same(o.Key + ": " + o.Inis[k] + " takes " + texts[k], (texts[k] == "default" || list.Contains("c(\"" + texts[k] + "\"")).ToString(), "True");
                    }
                }
                if (o.Ini == null) continue;
                List<string> takes = new List<string>(new string[] { "default" });
                for (int n = 0; n < settings.Count; n++)
                {
                    Match m = Regex.Match(settings[n], "key: \"" + o.Ini + "\",.*?choices: (SWITCH|&\\[(.*?)\\]),\\s*when:", RegexOptions.Singleline);
                    if (!m.Success) continue;
                    if (takes.Count == 1 && n > 0) Console.WriteLine("note " + o.Key + ": settings.ini has " + o.Ini + " on " + branches[n - 1] + ", not in this tree yet");
                    if (m.Groups[1].Value == "SWITCH") takes.AddRange(new string[] { "off", "on" });
                    foreach (Match c in Regex.Matches(m.Groups[2].Value, "c\\(\"([^\"]*)\"")) takes.Add(c.Groups[1].Value);
                }
                Same(o.Key + ": settings.ini has " + o.Ini, (takes.Count > 1).ToString(), "True");
                foreach (string v in o.Values) Same(o.Key + ": " + o.Ini + " takes " + v, takes.Contains(v).ToString(), "True");
            }
            Same("--console takes series-x and series-s", all.Contains("SeriesX,").ToString() + all.Contains("SeriesS,").ToString(), "TrueTrue");
            // The sizes: larp's own list, or (a monitor's own) wider than 16:9.
            string sizes = string.Join("", settings.ToArray());
            foreach (string v in Array.Find(opts, o => o.Key == "resolution").Values)
                Same("resolution: larp takes " + v, (sizes.Contains("c(\"" + v + "\"") || Settings.Shape(v) != null).ToString(), "True");
        }

        static int Main(string[] args)
        {
            // The launcher's own settings file (a panel saves it at every pick): in a folder of this run.
            Environment.SetEnvironmentVariable("LARP_LAUNCHER_DIR", Path.Combine(Path.GetTempPath(), "larp-launcher-test-store-" + Guid.NewGuid().ToString("N")));
            // 8 GB cards, 16 GB of RAM, 6 cores: the lightest settings, never 4K.
            Check("NVIDIA GeForce RTX 4060", 8, 15.8, 12, 1080, "console=series-s resolution=1920x1080 upscaler=dlss upscaler_mode=performance textures=1 level down framegen=off fps=30");
            Check("AMD Radeon RX 6600", 8, 15.8, 6, 1440, "console=series-s resolution=1920x1080 upscaler=fsr upscaler_mode=performance textures=1 level down framegen=off fps=30");
            Check("NVIDIA GeForce RTX 5080", 15.9, 31.6, 16, 1440, "resolution=2560x1440 upscaler=dlss upscaler_mode=balanced framegen=off fps=60");
            Check("NVIDIA GeForce RTX 4090", 24, 64, 32, 2160, "resolution=2560x1440 upscaler=dlss upscaler_mode=quality framegen=off fps=60");
            // No RTX: FSR.
            Check("NVIDIA GeForce GTX 1080 Ti", 11, 32, 12, 1440, "resolution=2560x1440 upscaler=fsr upscaler_mode=balanced framegen=off fps=60");
            Check(null, 0, 16, 8, 0, "resolution=2560x1440 framegen=off fps=30");

            Opt[] opts = Settings.Options();
            Rows(opts, args.Length > 0 ? args[0] : ".");
            // What Recommended sets is in the rows' lists.
            foreach (KeyValuePair<string, string> p in Recommended.For("NVIDIA GeForce RTX 4060", 8, 15.8, 12, 1080))
                Same("recommended " + p.Key + "=" + p.Value + " is a row's value", (Array.IndexOf(Array.Find(opts, o => o.Key == p.Key).Values, p.Value) >= 0).ToString(), "True");

            // The variables: nothing chosen, every row changed, a stored value no list has (the default runs, as
            // the list shows), Further switches.
            // The F10 menu's About page: the version (three parts) and the log folder.
            Dictionary<string, string> about = Settings.Environment_(new Store(), opts, @"X:\pkg\bin\larp.exe");
            Same("env, F10's About", about["LARP_VERSION"].Split('.').Length + " " + (about["LARP_LOG_DIR"] == Store.LogDir), "3 True");
            Same("env, nothing chosen", Env(new Store(), opts), "LARP_LUMASHARPEN=0 LARP_MFG_UNLOCKER=0 LARP_NO_VIGNETTE=1 LARP_RESOLUTION=2560x1440 LARP_SHARPEN_MODE=nis LARP_VIBRANCE=0");
            Same("env, every row changed", Env(Stored("resolution", "1280x720", "vignette", "on", "lumasharpen", "0.65", "vibrance", "-0.3", "sharpen_mode", "cas", "log", "warn"), opts),
                "LARP_LOG=warn LARP_LUMASHARPEN=0.65 LARP_MFG_UNLOCKER=0 LARP_RESOLUTION=1280x720 LARP_SHARPEN_MODE=cas LARP_VIBRANCE=-0.3");
            Same("env, values no list has", Env(Stored("resolution", "7680x4320", "lumasharpen", "off", "vignette", "menu"), opts),
                "LARP_LUMASHARPEN=0 LARP_MFG_UNLOCKER=0 LARP_NO_VIGNETTE=1 LARP_RESOLUTION=2560x1440 LARP_SHARPEN_MODE=nis LARP_VIBRANCE=0");
            Same("further switches, several on a line", string.Join("|", Settings.ExtraItems("LARP_MEMORY_LINE=0 LARP_DRIVER_CACHE_PRESSURE_MB=0\nLARP_CACHE_DIR=C:\\My Games\\x\n# c=1\nreflex=boost")),
                "LARP_MEMORY_LINE=0|LARP_DRIVER_CACHE_PRESSURE_MB=0|LARP_CACHE_DIR=C:\\My Games\\x|reflex=boost");
            Same("env, further switches", Env(Stored("extra", "reflex=boost\n# no\nLARP_RESOLUTION = 1920x1080"), opts),
                "LARP_LUMASHARPEN=0 LARP_MFG_UNLOCKER=0 LARP_NO_VIGNETTE=1 LARP_REFLEX=boost LARP_RESOLUTION=1920x1080 LARP_SHARPEN_MODE=nis LARP_VIBRANCE=0");
            Same("env, the other rows changed", Env(Stored("gradient", "off", "overlay", "off", "flare", "off", "dof", "off", "hdr", "on", "mfg_unlocker", "on", "fg_backend", "streamline", "movies", "all", "prompts", "keys", "cvv", "on", "resolution", "3440x1440", "vignette", "on"), opts),
                "LARP_CVV=1 LARP_FG_BACKEND=streamline LARP_HDR=1 LARP_LUMASHARPEN=0 LARP_MFG_UNLOCKER=1 LARP_NO_DOF=1 LARP_NO_LENS_FLARE=1 LARP_NO_SCREEN_GRADIENT=1 LARP_NO_SCREEN_OVERLAY=1 LARP_PROMPTS=keys LARP_RESOLUTION=3440x1440 LARP_SHARPEN_MODE=nis LARP_SKIP_BINK=all LARP_VIBRANCE=0");
            Same("env, the mouse rows", Env(Stored("mouse_mode", "stick", "mouse_sens", "2", "mouse_invert", "on", "vehicle_auto_center", "off"), opts),
                "LARP_LUMASHARPEN=0 LARP_MFG_UNLOCKER=0 LARP_MOUSE_INVERT_Y=1 LARP_MOUSE_MODE=stick LARP_MOUSE_SENS=2 LARP_NO_VIGNETTE=1 LARP_RESOLUTION=2560x1440 LARP_SHARPEN_MODE=nis LARP_VEHICLE_AUTO_CENTER=off LARP_VIBRANCE=0");
            // The names of Upscaler quality: the render sizes larp makes (dlss.rs render_size), also of a wide size.
            Same("quality names, 1440p", string.Join("|", Settings.QualityNames("2560x1440")), "DLAA 100% \u00B7 2560x1440|Ultra quality 77% \u00B7 1968x1104|Quality 67% \u00B7 1712x960|Balanced 58% \u00B7 1488x832|Performance 50% \u00B7 1280x720|Ultra performance 33% \u00B7 848x480");
            Same("quality names, 1080p", string.Join("|", Settings.QualityNames("1920x1080")), "DLAA 100% \u00B7 1920x1072|Ultra quality 77% \u00B7 1472x832|Quality 67% \u00B7 1280x720|Balanced 58% \u00B7 1120x624|Performance 50% \u00B7 960x544|Ultra performance 33% \u00B7 640x368");
            Same("shapes", Settings.Shape("2560x1440") + "," + Settings.Shape("3440x1440") + "," + Settings.Shape("2560x1080") + "," + Settings.Shape("5120x1440"), ",21:9,21:9,32:9");
            // The rows the F10 menu has are never given as variables (a variable fixes them there).
            Same("env, F10's rows", Env(Stored("upscaler", "fsr", "upscaler_mode", "dlaa", "framegen", "4x", "fps", "30", "textures", "2 levels down", "sharpening", "0.5", "framegen_by", "fsr", "exposure", "+1.0", "first_person", "on", "hud_scale", "150%", "hud_placement", "screen edges"), opts),
                "LARP_LUMASHARPEN=0 LARP_MFG_UNLOCKER=0 LARP_NO_VIGNETTE=1 LARP_RESOLUTION=2560x1440 LARP_SHARPEN_MODE=nis LARP_VIBRANCE=0");
            Same("arguments", Settings.Arguments(Stored("game_exe", @"D:\g\game.exe", "console", "series-s"), opts), "run \"D:\\g\\game.exe\" --console series-s --execute -- -skipToIIS");
            Same("arguments, the intro played", Settings.Arguments(Stored("game_exe", "g.exe", "intro", "play"), opts), "run \"g.exe\" --console series-x --execute");
            Same("arguments, console not in the list", Settings.Arguments(Stored("game_exe", "g.exe", "console", "xbox"), opts), "run \"g.exe\" --console series-x --execute -- -skipToIIS");

            // The first Play's shader heap step: over once set, not needed, or asked (also when cancelled).
            Same("heap: set / nothing to do / failed before asking / not run",
                "" + MainForm.HeapSettled(0, false) + MainForm.HeapSettled(3, false) + MainForm.HeapSettled(1, false) + MainForm.HeapSettled(-1, false), "TrueTrueFalseFalse");
            Same("heap: asked, then No / Windows' question cancelled / failed / set",
                "" + MainForm.HeapSettled(2, true) + MainForm.HeapSettled(-1, true) + MainForm.HeapSettled(1, true) + MainForm.HeapSettled(0, true), "TrueTrueTrueTrue");

            // settings.ini: the file's other lines stay; F10's change comes in; the rows go out.
            string dir = Path.Combine(Path.GetTempPath(), "larp-launcher-test-" + Guid.NewGuid().ToString("N"));
            string ini = Path.Combine(dir, @"7952987A\settings.ini");
            try
            {
                // No file yet: one is made with the rows.
                Settings.Push(Stored("synced", "1", "upscaler", "fsr"), opts, ini);
                Same("a new settings.ini", File.ReadAllText(ini).Replace("\r\n", "|"),
                    "[picture]|frame_generator = default|perf_size = 100%|perf_position = top left|hud_scale = 100%|hud_placement = centered|texture_detail = full|exposure = 0.0|upscaler_sharpening = off|first_person = off|frame_rate = 60|frame_generation = off|upscaler_mode = performance|upscaler = fsr|");
                File.WriteAllText(ini, "; larp's settings\n[picture]\nupscaler = dlss-rr ; mine\nupscaler_mode = default\nframe_rate = 40\ngamma = 12\ntexture_detail = 0.25\n[untested]\nwater_quality = high\n");
                Store s = Stored("synced", "1", "upscaler_mode", "quality", "fps", "60");
                Settings.Pull(s, opts, ini);
                Same("pulled", s.Get("upscaler", "") + "," + s.Get("rr", "") + "," + s.Get("upscaler_mode", "") + "," + s.Get("fps", "") + "," + s.Get("textures", "-"), "dlss,on,quality,40,-");
                s.Set("framegen", "2x");
                Settings.Push(s, opts, ini);
                Same("pushed", File.ReadAllText(ini).Replace("\r\n", "|"),
                    "; larp's settings|[picture]|frame_generator = default|perf_size = 100%|perf_position = top left|hud_scale = 100%|hud_placement = centered|exposure = 0.0|upscaler_sharpening = off|first_person = off|frame_generation = 2x|upscaler = dlss-rr ; mine|upscaler_mode = quality|frame_rate = 40|gamma = 12|texture_detail = full|[untested]|water_quality = high|");
                DateTime written = File.GetLastWriteTimeUtc(ini);
                Settings.Push(s, opts, ini);
                Same("nothing changed, nothing written", File.GetLastWriteTimeUtc(ini).Ticks.ToString(), written.Ticks.ToString());
                // Ray Reconstruction is its own row; settings.ini keeps it as upscaler = dlss-rr.
                Func<string, string, string> rrPush = (upscaler, rr) => { File.WriteAllText(ini, "[picture]\nupscaler = dlss\n"); Settings.Push(Stored("synced", "1", "upscaler", upscaler, "rr", rr), opts, ini); return GameIni.Read(ini)["upscaler"]; };
                Same("rr on with dlss", rrPush("dlss", "on"), "dlss-rr");
                Same("rr off with dlss", rrPush("dlss", "off"), "dlss");
                Same("rr on with fsr", rrPush("fsr", "on"), "fsr");
                Store old = Stored("synced", "1", "upscaler", "dlss-rr");
                File.WriteAllText(ini, "[picture]\nupscaler_mode = quality\n");
                Settings.Pull(old, opts, ini);
                Same("an older store's dlss-rr", old.Get("upscaler", "") + "," + old.Get("rr", ""), "dlss,on");
                File.WriteAllText(ini, "[picture]\nupscaler = dlss\n");
                Settings.Pull(old, opts, ini);
                Same("F10 turned rr off", old.Get("upscaler", "") + "," + old.Get("rr", ""), "dlss,off");
                // An older launcher's store (variables: the file never had its choices): its choices win once.
                File.WriteAllText(ini, "[picture]\nupscaler = fsr\nupscaler_mode = default\nframe_rate = 40\n");
                s = Stored("upscaler", "dlss", "upscaler_mode", "0.5", "textures", "1", "framegen", "dlss-3x", "sharpening", "menu");
                Settings.Pull(s, opts, ini);
                Settings.Push(s, opts, ini);
                Same("an older launcher's choices", File.ReadAllText(ini).Replace("\r\n", "|"),
                    "[picture]|frame_generator = dlss|perf_size = 100%|perf_position = top left|hud_scale = 100%|hud_placement = centered|texture_detail = 1 level down|exposure = 0.0|upscaler_sharpening = off|first_person = off|frame_generation = 3x|upscaler = dlss|upscaler_mode = performance|frame_rate = 40|");
                // From then on the file's (F10's) value comes in.
                File.WriteAllText(ini, File.ReadAllText(ini).Replace("upscaler = dlss", "upscaler = off"));
                Settings.Pull(s, opts, ini);
                Same("F10's change after that", s.Get("upscaler", ""), "off");
                // Ray tracing: each choice's keys; Auto writes nothing; the file's keys name the choice again.
                string rt = Path.Combine(dir, @"rt\settings.ini");
                Opt[] rays = Array.FindAll(opts, o => o.Key == "raytracing");
                Func<string, string> chosen = delegate(string choice)
                {
                    Settings.Push(Stored("raytracing", choice), rays, rt);
                    Store back = Stored("synced", "1");
                    Settings.Pull(back, rays, rt);
                    return (File.Exists(rt) ? File.ReadAllText(rt).Replace("\r\n", "|") : "(no file)") + " -> " + back.Get("raytracing", "");
                };
                Same("ray tracing auto, no file", chosen("auto"), "(no file) -> auto");
                Same("ray tracing ultra", chosen("ultra"), "[picture]|rt_lod_light_shadows = on|rt_dynamic_shadows = on|bvh_quality = ultra|rt_local_shadows = ultra|rt_directional_shadows = ultra| -> ultra");
                Same("ray tracing high", chosen("high"), "[picture]|rt_lod_light_shadows = on|rt_dynamic_shadows = on|bvh_quality = high|rt_local_shadows = high|rt_directional_shadows = high| -> high");
                Same("ray tracing medium", chosen("medium"), "[picture]|rt_lod_light_shadows = default|rt_dynamic_shadows = default|bvh_quality = medium|rt_local_shadows = medium|rt_directional_shadows = medium| -> medium");
                Same("ray tracing low", chosen("low"), "[picture]|rt_lod_light_shadows = off|rt_dynamic_shadows = default|bvh_quality = low|rt_local_shadows = low|rt_directional_shadows = medium| -> low");
                Same("ray tracing auto, over low", chosen("auto"), "[picture]|rt_lod_light_shadows = default|rt_dynamic_shadows = default|bvh_quality = default|rt_local_shadows = default|rt_directional_shadows = default| -> auto");
                // A mix from the F10 menu is Custom, and Play leaves it alone.
                File.WriteAllText(rt, "[untested]\r\nrt_local_shadows = high\r\nbvh_quality = low\r\n");
                Store mix = Stored("synced", "1", "raytracing", "ultra");
                Settings.Pull(mix, rays, rt);
                Settings.Push(mix, rays, rt);
                Same("ray tracing custom", mix.Get("raytracing", "") + " " + File.ReadAllText(rt).Replace("\r\n", "|"), "custom [untested]|rt_local_shadows = high|bvh_quality = low|");
                // No preset lets the sun's shadows below Medium (their Low gives blocky tiles).
                foreach (string other in new string[] { "auto", "ultra", "high", "medium", "low", "custom" })
                    Same("env, ray tracing " + other, Env(Stored("raytracing", other), opts).Contains("SUN_FLOOR").ToString(), "False");

                // A pick in any window stays: after the window closes (the main window reads settings.ini again),
                // in a window opened again, and in a launcher started again. (1.2.x: MVFG picked in Advanced was
                // AMD FSR again after Close, the file's old value: Advanced did not write the file.)
                string shared = Path.Combine(dir, @"shared\settings.ini");
                Directory.CreateDirectory(Path.GetDirectoryName(shared));
                File.WriteAllText(shared, "[picture]\r\nframe_generator = fsr\r\nhud_scale = 75%\r\nupscaler = fsr\r\n");
                Store live = Store.Load();
                live.Set("synced", "1");
                Settings.Pull(live, opts, shared);
                foreach (Group g in new Group[] { Group.Advanced, Group.Main, Group.Picture })
                {
                    Opt[] rows = Settings.In(opts, g);
                    OptionsPanel window = new OptionsPanel(live, new HelpPane(), 500, rows, delegate { Settings.Push(live, opts, shared); });
                    foreach (Opt o in rows)
                    {
                        if ((o.Ini == null && o.Inis == null) || o.Disabled != null) continue;
                        // MVFG for the generator; else a value that is not the one shown (not Custom).
                        int at = o.Key == "framegen_by" ? Array.IndexOf(o.Values, "mvfg") : window.Picked(o.Key) == 0 ? 1 : 0;
                        window.Pick(o.Key, at);
                        Settings.Pull(live, opts, shared);
                        OptionsPanel again = new OptionsPanel(live, new HelpPane(), 500, rows, delegate { });
                        Store restarted = Store.Load();
                        Settings.Pull(restarted, opts, shared);
                        Same(o.Key + " picked, window closed and opened / launcher restarted", o.Values[again.Picked(o.Key)] + " / " + o.Of(restarted), o.Values[at] + " / " + o.Values[at]);
                    }
                }
                try { Directory.Delete(Store.Dir, true); } catch (IOException) { }

                // The logs button's folder: made if missing; a log file's own folder.
                string logs = Path.Combine(dir, "logs");
                Same("logs folder, missing", Settings.LogFolder(logs) + "," + Directory.Exists(logs), logs + ",True");
                File.WriteAllText(Path.Combine(logs, "larp-1.log"), "");
                Same("logs folder, of a file", Settings.LogFolder(Path.Combine(logs, "larp-1.log")), logs);
            }
            finally { try { Directory.Delete(dir, true); } catch (IOException) { } }

            Console.WriteLine(fails == 0 ? "launcher tests: all pass" : "launcher tests: " + fails + " failed");
            return fails == 0 ? 0 : 1;
        }
    }
}
