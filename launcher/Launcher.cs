using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Text;
using System.Threading.Tasks;
using System.Windows.Forms;

internal static class Program
{
    internal static string AppRoot { get { return AppDomain.CurrentDomain.BaseDirectory; } }
    internal static string StorageRoot {
        get { return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "MACCA-CL"); }
    }

    [STAThread]
    private static int Main(string[] args)
    {
        if (args.Length == 2 && args[0] == "--check") {
            try { LaunchPlan.Create(AppRoot, StorageRoot, args[1]); return 0; }
            catch { return 1; }
        }
        Application.EnableVisualStyles();
        Application.SetCompatibleTextRenderingDefault(false);
        Application.Run(new LauncherForm());
        return 0;
    }
}

internal sealed class LaunchPlan
{
    internal string Game;
    internal ProcessStartInfo StartInfo;

    internal static LaunchPlan Create(string appRoot, string storageRoot, string selectedGame)
    {
        if (String.IsNullOrWhiteSpace(selectedGame))
            throw new ArgumentException("Seleziona l'eseguibile di GTA 6.");
        string game = Path.GetFullPath(selectedGame.Trim().Trim('"'));
        if (!File.Exists(game) || !String.Equals(Path.GetExtension(game), ".exe", StringComparison.OrdinalIgnoreCase))
            throw new ArgumentException("Seleziona un eseguibile .exe di GTA 6 esistente.");
        string runtime = Path.Combine(Path.GetFullPath(appRoot), "macca-cl.exe");
        if (String.Equals(game, runtime, StringComparison.OrdinalIgnoreCase) ||
            String.Equals(game, Application.ExecutablePath, StringComparison.OrdinalIgnoreCase))
            throw new ArgumentException("Seleziona l'eseguibile del gioco, non quello di MACCA CL.");
        if (!File.Exists(runtime))
            throw new FileNotFoundException("macca-cl.exe deve trovarsi nella stessa cartella del launcher.", runtime);
        var start = new ProcessStartInfo(runtime,
            "--storage-root \"" + Path.GetFullPath(storageRoot) + "\" --profile balanced run \"" + game + "\" --execute") {
            WorkingDirectory = Path.GetDirectoryName(game),
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true
        };
        foreach (var name in new[] { "VICTORY_KEYS", "VICTORY_CAPTURE", "VICTORY_CAPTURE_FRAMES" })
            start.EnvironmentVariables.Remove(name);
        start.EnvironmentVariables["VICTORY_GAME_DIR"] = Path.GetDirectoryName(game);
        return new LaunchPlan { Game = game, StartInfo = start };
    }
}

internal sealed class LauncherForm : Form
{
    private readonly TextBox game = new TextBox();
    private readonly Button browse = new Button();
    private readonly Button launch = new Button();
    private readonly Label status = new Label();
    private bool running;
    private bool closeAfterExit;

    internal LauncherForm()
    {
        Text = "MACCA CL";
        Icon = SystemIcons.Application;
        AutoScaleMode = AutoScaleMode.Dpi;
        Font = new Font("Segoe UI", 10F);
        ClientSize = new Size(660, 240);
        FormBorderStyle = FormBorderStyle.FixedDialog;
        MaximizeBox = false;
        StartPosition = FormStartPosition.CenterScreen;
        BackColor = Color.FromArgb(245, 247, 250);

        var title = new Label { Text = "MACCA CL", Font = new Font("Segoe UI", 21F, FontStyle.Bold), AutoSize = true, Location = new Point(24, 18) };
        var pathLabel = new Label { Text = "Percorso dell'eseguibile di GTA 6", AutoSize = true, Location = new Point(26, 78) };
        game.SetBounds(26, 105, 492, 29);
        game.AccessibleName = "Eseguibile di GTA 6";
        browse.Text = "Sfoglia...";
        browse.SetBounds(530, 104, 104, 31);
        browse.Click += delegate { Browse(); };
        launch.Text = "Avvia con MACCA CL";
        launch.SetBounds(421, 154, 213, 40);
        launch.Click += delegate { Launch(); };
        status.Text = "Seleziona il gioco per iniziare.";
        status.SetBounds(26, 207, 608, 24);
        status.AutoEllipsis = true;
        AcceptButton = launch;
        Controls.AddRange(new Control[] { title, pathLabel, game, browse, launch, status });
        try {
            string settings = Path.Combine(Program.StorageRoot, "launcher-settings.txt");
            if (File.Exists(settings)) game.Text = File.ReadAllText(settings, Encoding.UTF8).Trim();
        } catch { /* An unreadable preference must not block startup. */ }
        FormClosing += delegate(object sender, FormClosingEventArgs e) {
            if (running) { e.Cancel = true; closeAfterExit = true; Hide(); }
        };
    }

    private void Browse()
    {
        using (var dialog = new OpenFileDialog()) {
            dialog.Title = "Seleziona l'eseguibile di GTA 6";
            dialog.Filter = "Eseguibile di GTA 6 (*.exe)|*.exe";
            dialog.CheckFileExists = true;
            dialog.Multiselect = false;
            if (File.Exists(game.Text)) {
                dialog.FileName = game.Text;
                dialog.InitialDirectory = Path.GetDirectoryName(game.Text);
            }
            if (dialog.ShowDialog(this) == DialogResult.OK) game.Text = dialog.FileName;
        }
    }

    private void Launch()
    {
        if (running) return;
        try {
            var plan = LaunchPlan.Create(Program.AppRoot, Program.StorageRoot, game.Text);
            var logDir = Path.Combine(Program.StorageRoot, "logs");
            Directory.CreateDirectory(logDir);
            var stamp = "macca-" + DateTime.Now.ToString("yyyyMMdd-HHmmss-fff");
            var stdout = Path.Combine(logDir, stamp + ".log");
            var stderr = Path.Combine(logDir, stamp + ".err.log");
            File.WriteAllText(Path.Combine(Program.StorageRoot, "launcher-settings.txt"), plan.Game, Encoding.UTF8);
            var process = new Process { StartInfo = plan.StartInfo };
            try {
                if (!process.Start()) throw new InvalidOperationException("Impossibile avviare MACCA CL.");
            } catch { process.Dispose(); throw; }
            running = true;
            browse.Enabled = launch.Enabled = game.Enabled = false;
            status.Text = "MACCA CL in esecuzione.";
            Task.Factory.StartNew(delegate {
                Exception failure = null;
                int exitCode = -1;
                try {
                    var output = Task.Factory.StartNew(delegate { CopyLog(process.StandardOutput, stdout); });
                    var error = Task.Factory.StartNew(delegate { CopyLog(process.StandardError, stderr); });
                    process.WaitForExit();
                    Task.WaitAll(output, error);
                    exitCode = process.ExitCode;
                } catch (Exception e) { failure = e; }
                finally { process.Dispose(); }
                if (!IsDisposed) BeginInvoke((Action)delegate {
                    running = false;
                    browse.Enabled = launch.Enabled = game.Enabled = true;
                    status.Text = failure == null ? "MACCA CL terminato (codice " + exitCode + ")." : "Errore: " + failure.Message;
                    if (failure != null || exitCode != 0)
                        MessageBox.Show(this, (failure == null ? "MACCA CL ha restituito il codice " + exitCode + "." : failure.Message) +
                            "\n\nLog: " + logDir, "MACCA CL", MessageBoxButtons.OK, MessageBoxIcon.Error);
                    if (closeAfterExit) Close();
                });
            });
        } catch (Exception e) {
            MessageBox.Show(this, e.Message, "MACCA CL", MessageBoxButtons.OK, MessageBoxIcon.Error);
        }
    }

    private static void CopyLog(StreamReader source, string destination)
    {
        using (var writer = new StreamWriter(destination, false, new UTF8Encoding(false))) {
            writer.AutoFlush = true;
            string line;
            while ((line = source.ReadLine()) != null) writer.WriteLine(line);
        }
    }
}
