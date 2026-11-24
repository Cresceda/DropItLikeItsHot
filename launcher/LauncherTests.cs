using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Linq;
using System.Windows.Forms;

internal static class LauncherTests
{
    private static void Require(bool condition, string message) {
        if (!condition) throw new Exception(message);
    }

    [STAThread]
    private static int Main(string[] args)
    {
        string root = Path.Combine(Path.GetTempPath(), "MACCA launcher " + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(root);
        try {
            string folder = Path.Combine(root, "GTA 6 accented è");
            Directory.CreateDirectory(folder);
            string game = Path.Combine(folder, "game_scarlett_master.exe");
            string runtime = Path.Combine(root, "macca-cl.exe");
            File.WriteAllText(game, "test placeholder, never executed");
            File.WriteAllText(runtime, "test placeholder, never executed");
            string storage = Path.Combine(root, "user data");
            var plan = LaunchPlan.Create(root, storage, "\"" + game + "\"");
            Require(plan.StartInfo.FileName == runtime, "Wrong runtime selected");
            Require(plan.StartInfo.Arguments == "--storage-root \"" + storage + "\" --profile balanced run \"" + game + "\" --execute", "Arguments lost quoting or execution policy");
            Require(plan.StartInfo.WorkingDirectory == folder, "Game DLL search directory lost");
            Require(!plan.StartInfo.UseShellExecute && plan.StartInfo.CreateNoWindow, "Launch must run without a shell console");
            Require(plan.StartInfo.RedirectStandardOutput && plan.StartInfo.RedirectStandardError, "Both log streams must be captured");
            Require(plan.StartInfo.EnvironmentVariables["VICTORY_GAME_DIR"] == folder, "Wrong game directory");
            foreach (string bad in new[] { "", Path.Combine(root, "missing.exe"), runtime }) {
                bool refused = false;
                try { LaunchPlan.Create(root, storage, bad); } catch (ArgumentException) { refused = true; }
                Require(refused, "Invalid input accepted: " + bad);
            }
            File.Delete(runtime);
            bool missingRuntime = false;
            try { LaunchPlan.Create(root, storage, game); } catch (FileNotFoundException) { missingRuntime = true; }
            Require(missingRuntime, "Missing runtime must be reported before launch");
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            using (var form = new LauncherForm()) {
                Require(form.Controls.OfType<RadioButton>().Count() == 0 && form.Controls.OfType<CheckBox>().Count() == 0, "Runtime/diagnostic selectors remain");
                Require(form.Controls.OfType<TextBox>().Count() == 1 && form.Controls.OfType<Button>().Count() == 2, "Launcher must have only one path and two actions");
                Require(form.Controls.OfType<Button>().Any(b => b.Text == "Avvia con MACCA CL"), "Missing MACCA action");
                foreach (Control control in form.Controls)
                    Require(control.Right <= form.ClientSize.Width && control.Bottom <= form.ClientSize.Height, "Clipped control: " + control.Text);
                form.ShowInTaskbar = false;
                form.StartPosition = FormStartPosition.Manual;
                form.Location = new Point(-10000, -10000);
                form.Show();
                Application.DoEvents();
                using (var bitmap = new Bitmap(form.Width, form.Height)) {
                    form.DrawToBitmap(bitmap, new Rectangle(0, 0, bitmap.Width, bitmap.Height));
                    if (args.Length == 1) bitmap.Save(args[0], ImageFormat.Png);
                }
                form.Hide();
            }
            Console.WriteLine("PASS: launcher arguments, validation, storage, logging and single-runtime layout.");
            return 0;
        } catch (Exception error) {
            Console.Error.WriteLine(error);
            return 1;
        } finally {
            // Only the uniquely named directory created by this test is removed.
            Directory.Delete(root, true);
        }
    }
}
