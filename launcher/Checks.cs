// What the launcher checks and offers around a start, kept apart from Launcher.cs (ported from
// Darner, GPL-3.0; credited in CREDITS.md):
//  - StartChecks: at the launcher's start, in the background, `dilih.exe checks <game folder>`
//    (desktop RAM under its sticks' speed, missing or damaged archives) and the update check (a
//    newer release of DILIH on GitHub; nothing is downloaded); shown in the notice under the
//    settings.
//  - PreloadControls: CPU-load presets and Pause for the shaders and pipelines step before a start
//    (the file DILIH_PRELOAD_GATE names, read by dilih.exe's `shaders` and `warm`).
//  - Friendly: plain messages for a start Windows refused (Smart App Control) and for a
//    %LOCALAPPDATA%\dilih that cannot be written.
// Built with Launcher.cs by scripts\build-launcher.ps1 (C# 5).
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Globalization;
using System.IO;
using System.Net;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Windows.Forms;

namespace Dilih
{
    static class StartChecks
    {
        // Where releases are announced; nothing is downloaded from here by the launcher.
        public const string ReleasesPage = "https://github.com/RicerBoy/DropItLikeItsHot/releases";
        const string ReleasesApi = "https://api.github.com/repos/RicerBoy/DropItLikeItsHot/releases?per_page=1";

        static readonly object gate = new object();
        static readonly List<string> lines = new List<string>();

        // The lines found so far (a copy).
        public static List<string> Lines()
        {
            lock (gate) return new List<string>(lines);
        }

        // Starts the checks in the background; `changed` is called (on that thread) when a line comes.
        // `updateCheck`: false when the player turned it off (launcher.ini update_check=0, or
        // DILIH_UPDATE_CHECK=0 in the environment or the further switches).
        public static void Begin(string dilih, string here, string gameFolder, bool updateCheck, Action changed)
        {
            Thread t = new Thread(delegate()
            {
                string commit = "";
                long time = 0;
                foreach (string line in Run(dilih, here, gameFolder))
                {
                    if (line.StartsWith("notice ", StringComparison.Ordinal)) Add(line.Substring(7), changed);
                    Match b = Regex.Match(line, @"^build (\S+) (\d+)");
                    if (b.Success) { commit = b.Groups[1].Value; long.TryParse(b.Groups[2].Value, out time); }
                }
                if (updateCheck && commit.Length > 0 && time > 0)
                {
                    string newer = Newer(Latest(), commit, time);
                    if (newer != null) Add(newer, changed);
                }
            });
            t.IsBackground = true;
            t.Start();
        }

        static void Add(string line, Action changed)
        {
            lock (gate) { if (!lines.Contains(line)) lines.Add(line); }
            if (changed != null) changed();
        }

        // dilih.exe checks' output lines (none if it could not run within 20 s).
        static List<string> Run(string dilih, string here, string gameFolder)
        {
            List<string> got = new List<string>();
            try
            {
                if (!File.Exists(dilih)) return got;
                string args = "checks" + (gameFolder.Length > 0 && Directory.Exists(gameFolder) ? " \"" + gameFolder.TrimEnd('\\') + "\"" : "");
                ProcessStartInfo i = new ProcessStartInfo(dilih, args);
                i.UseShellExecute = false; i.CreateNoWindow = true;
                i.RedirectStandardOutput = true; i.RedirectStandardError = true;
                i.StandardOutputEncoding = Encoding.UTF8;
                i.WorkingDirectory = here;
                using (Process p = Process.Start(i))
                {
                    p.ErrorDataReceived += delegate { };
                    p.BeginErrorReadLine();
                    string line;
                    while ((line = p.StandardOutput.ReadLine()) != null) got.Add(line);
                    if (!p.WaitForExit(20000)) { try { p.Kill(); } catch (Exception) { } }
                }
            }
            catch (Exception) { }
            return got;
        }

        // The newest release's tag and publication time (UTC), or null: one small request to GitHub's
        // public API, 5 s at most.
        static string[] Latest()
        {
            try
            {
                // (.NET Framework 4 offers TLS 1.0 alone unless told; GitHub takes 1.2 only.)
                ServicePointManager.SecurityProtocol |= (SecurityProtocolType)3072;
                HttpWebRequest r = (HttpWebRequest)WebRequest.Create(ReleasesApi);
                r.UserAgent = "DILIH-Launcher";
                r.Accept = "application/vnd.github+json";
                r.Timeout = 5000; r.ReadWriteTimeout = 5000;
                using (WebResponse w = r.GetResponse())
                using (StreamReader s = new StreamReader(w.GetResponseStream(), Encoding.UTF8))
                {
                    string json = s.ReadToEnd();
                    Match tag = Regex.Match(json, "\"tag_name\"\\s*:\\s*\"([^\"]+)\"");
                    Match at = Regex.Match(json, "\"published_at\"\\s*:\\s*\"([^\"]+)\"");
                    return tag.Success && at.Success ? new string[] { tag.Groups[1].Value, at.Groups[1].Value } : null;
                }
            }
            catch (Exception) { return null; }
        }

        // The notice for `latest` (tag, time) when it is newer than this build (`commit`, committed at
        // `time`, seconds since 1970): published after this build's commit and not named by it (a release
        // of this very build is published later than its commit). Null otherwise.
        public static string Newer(string[] latest, string commit, long time)
        {
            if (latest == null || latest.Length < 2) return null;
            DateTime published;
            if (!DateTime.TryParse(latest[1], CultureInfo.InvariantCulture, DateTimeStyles.AdjustToUniversal | DateTimeStyles.AssumeUniversal, out published)) return null;
            string shortCommit = commit.Length > 7 ? commit.Substring(0, 7) : commit;
            if (shortCommit.Length > 0 && latest[0].IndexOf(shortCommit, StringComparison.OrdinalIgnoreCase) >= 0) return null;
            DateTime built = new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc).AddSeconds(time);
            if (published <= built.AddHours(1)) return null;
            return string.Format("A newer DILIH release is out: {0} ({1:yyyy-MM-dd}). Download it from {2} (Update check: launcher.ini update_check=0 turns it off).", latest[0], published, ReleasesPage);
        }
    }

    static class PreloadControls
    {
        // The file dilih.exe's shaders and warm steps read (DILIH_PRELOAD_GATE): "pause" or a percent.
        public static readonly string GateFile = Path.Combine(Store.Dir, "preload-gate.txt");
        static readonly string[] Names = { "CPU: all", "CPU: most", "CPU: half", "CPU: low" };
        static readonly int[] Percents = { 100, 75, 50, 25 };
        static int chosen;
        static bool paused;

        // A start's steps begin with the load chosen last and not paused.
        public static void Reset()
        {
            paused = false;
            Write();
        }

        static void Write()
        {
            try
            {
                Directory.CreateDirectory(Store.Dir);
                File.WriteAllText(GateFile, paused ? "pause" : Percents[chosen].ToString(CultureInfo.InvariantCulture));
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }

        // A list of loads and a Pause button at (x, y) on `form`, left of its other buttons.
        public static void Attach(Form form, int x, int y)
        {
            ThemedCombo load = new ThemedCombo();
            load.Items.AddRange(Names);
            load.SelectedIndex = chosen;
            load.SetBounds(x, y + 2, 112, 28);
            Button pause = Theme.Button(paused ? "Resume" : "Pause", false);
            pause.SetBounds(x + 120, y, 92, 32);
            ToolTip tip = new ToolTip();
            tip.SetToolTip(load, "How much of the processor translating shaders and compiling pipelines may take: less leaves room for other programs (it takes longer).");
            tip.SetToolTip(pause, "Pauses translating and compiling (what runs finishes first); Resume goes on.");
            load.SelectedIndexChanged += delegate { chosen = Math.Max(0, load.SelectedIndex); Write(); };
            pause.Click += delegate { paused = !paused; pause.Text = paused ? "Resume" : "Pause"; Write(); };
            form.Controls.Add(load);
            form.Controls.Add(pause);
        }
    }

    static class Friendly
    {
        // A plain sentence for what went wrong starting dilih.exe or preparing, else the exception's own.
        public static string Explain(Exception e)
        {
            Win32Exception w = e as Win32Exception;
            // 4551 (ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION) and 1260 (blocked by policy): Smart App
            // Control or another application control policy refused an unsigned program.
            if (w != null && (w.NativeErrorCode == 4551 || w.NativeErrorCode == 1260))
                return "Windows refused to start dilih.exe: Smart App Control (or another application control policy) blocks unsigned programs, and DILIH is not signed. " +
                       "It can be turned off in Windows Security, App & browser control, Smart App Control settings (Windows asks for a reset to turn it on again). (" + e.Message + ")";
            if (e is UnauthorizedAccessException && e.Message.IndexOf(Store.Dir, StringComparison.OrdinalIgnoreCase) >= 0)
                return "Windows refused writing to " + Store.Dir + " (access denied): DILIH keeps its settings, logs and caches there. " +
                       "Start the launcher normally (not from a sandbox or a download manager), or give your account write access to that folder. (" + e.Message + ")";
            return e.Message;
        }
    }
}
