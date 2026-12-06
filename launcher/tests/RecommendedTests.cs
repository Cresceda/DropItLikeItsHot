// The launcher's settings-for-this-PC rules on testers' PCs (Launcher.cs, Recommended.For). Run by
// scripts\test-launcher.ps1; exit code 1 on a failure.
using System;
using System.Collections.Generic;
using System.Text;

namespace Larp
{
    static class RecommendedTests
    {
        static int fails;

        static void Check(string card, double vram, double ram, int threads, int height, string want)
        {
            StringBuilder got = new StringBuilder();
            foreach (KeyValuePair<string, string> p in Recommended.For(card, vram, ram, threads, height)) got.Append(p.Key + "=" + p.Value + " ");
            if (got.ToString().Trim() == want) return;
            fails++;
            Console.WriteLine("FAIL " + (card ?? "no card") + "\n got  " + got.ToString().Trim() + "\n want " + want);
        }

        static int Main()
        {
            // 8 GB cards, 16 GB of RAM, 6 cores: the lightest settings, never 4K.
            Check("NVIDIA GeForce RTX 4060", 8, 15.8, 12, 1080, "console=series-s resolution=1920x1080 upscaler=dlss upscaler_mode=0.5 textures=1 framegen=off fps=30");
            Check("AMD Radeon RX 6600", 8, 15.8, 6, 1440, "console=series-s resolution=1920x1080 upscaler=fsr upscaler_mode=0.5 textures=1 framegen=off fps=30");
            Check("NVIDIA GeForce RTX 5080", 15.9, 31.6, 16, 1440, "resolution=2560x1440 upscaler=dlss upscaler_mode=0.58 framegen=off fps=60");
            Check("NVIDIA GeForce RTX 4090", 24, 64, 32, 2160, "resolution=2560x1440 upscaler=dlss upscaler_mode=0.6666667 framegen=off fps=60");
            // No RTX: FSR.
            Check("NVIDIA GeForce GTX 1080 Ti", 11, 32, 12, 1440, "resolution=2560x1440 upscaler=fsr upscaler_mode=0.58 framegen=off fps=60");
            Check(null, 0, 16, 8, 0, "resolution=2560x1440 framegen=off fps=30");
            Console.WriteLine(fails == 0 ? "launcher tests: all pass" : "launcher tests: " + fails + " failed");
            return fails == 0 ? 0 : 1;
        }
    }
}
