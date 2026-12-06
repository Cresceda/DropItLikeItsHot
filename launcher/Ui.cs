// The launcher's look and its settings file, taken over from DILIH's launcher (DropItLikeItsHot,
// launcher\Launcher.cs: the theme, the custom-drawn controls, the options rows and launcher.ini) with
// only the names of DILIH and its switches taken out. Launcher.cs is what is larp's.
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows.Forms;

namespace Larp
{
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

    // launcher.ini (%LOCALAPPDATA%arp-launcher): key=value lines; in a value a line break is written as \n, a backslash as two.
    class Store
    {
        public static readonly string Dir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "larp-launcher");
        public static readonly string LogDir = Path.Combine(Dir, "logs");
        readonly Dictionary<string, string> values = new Dictionary<string, string>();
        // The keys this launcher set since it last read or wrote the file, and the file's time then. When another
        // program wrote the file meanwhile (another copy of the launcher),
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

    class Opt
    {
        public string Key, Label, Otherwise, Hint;
        public string[] Values, Names;
        public bool Live;   // takes effect at once, in a running game
        public string Tip;      // a tooltip on the row (null: none)
        public string Disabled; // why the row is greyed out (null: it is not)
        public Opt(string key, string label, bool live, string otherwise, string[] values, string[] names, string hint)
        {
            Key = key; Label = label; Live = live; Otherwise = otherwise; Values = values; Names = names; Hint = hint;
        }
    }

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
            string t = Environment.GetEnvironmentVariable("LARP_LAUNCHER_TEST_DPI");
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
        public static readonly Color Accent = Color.FromArgb(244, 138, 46);
        public static readonly Color OnAccent = Color.FromArgb(28, 17, 6);     // text on the accent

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

        // The mark: a flame on a tile of the accent colour.
        public static void Logo(Graphics g, Rectangle r)
        {
            SmoothingMode was = g.SmoothingMode;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            Rectangle tile = new Rectangle(r.X, r.Y, r.Width - 1, r.Height - 1);
            using (GraphicsPath p = Round(tile, Math.Max(2, r.Width * 10 / 40)))
            using (LinearGradientBrush b = new LinearGradientBrush(r, Mix(Accent, Color.White, 0.22), Mix(Accent, Color.FromArgb(214, 72, 24), 0.55), 55f))
                g.FillPath(b, p);
            using (GraphicsPath flame = new GraphicsPath())
            using (SolidBrush ink = new SolidBrush(OnAccent))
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
            using (SolidBrush glow = new SolidBrush(Mix(Accent, Color.White, 0.12)))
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

    // The rows of options: a label and a list each.
    class OptionsPanel : Panel
    {
        readonly Store store;
        readonly Opt[] options;
        readonly Dictionary<string, ComboBox> boxes = new Dictionary<string, ComboBox>();
        bool filling;
        // The card with the text of the setting in hand: placed by the window, beside the rows.
        public readonly HelpPane Help = new HelpPane();
        readonly ToolTip tips = new ToolTip();
        public const int LabelWidth = 124, RowPitch = 32;
        public event Action<Opt> Changed;

        public OptionsPanel(Store store, int width, Opt[] list)
        {
            this.store = store;
            options = list;
            BackColor = Theme.Surface;
            Width = width;
            int y = 0;
            foreach (Opt o in options)
            {
                Label l = Theme.Label(o.Label, Theme.Body, Theme.Text);
                l.Location = new Point(0, y + 5);
                Controls.Add(l);
                ComboBox c = new ThemedCombo();
                c.Location = new Point(LabelWidth, y);
                c.Width = width - LabelWidth;
                c.Items.AddRange(o.Names);
                c.Tag = o;
                c.SelectedIndexChanged += OnPick;
                c.Enter += delegate(object sender, EventArgs e) { Opt t = (Opt)((ComboBox)sender).Tag; Help.Set(t.Label, t.Hint); };
                // A greyed-out list shows no tooltip of its own: the label carries it.
                string tip = o.Disabled ?? o.Tip;
                if (tip != null) { tips.SetToolTip(l, tip); tips.SetToolTip(c, tip); }
                if (o.Disabled != null) c.Enabled = false;
                Controls.Add(c);
                boxes[o.Key] = c;
                y += RowPitch;
            }
            Height = y - (RowPitch - 28);
            Help.Set("Settings", "Select a setting to read what it does.");
            Fill();
        }

        // Selections from the store.
        public void Fill()
        {
            filling = true;
            foreach (Opt o in options)
            {
                ComboBox c = boxes[o.Key];
                int at = Array.IndexOf(o.Values, store.Get(o.Key, o.Otherwise));
                c.SelectedIndex = at < 0 ? Array.IndexOf(o.Values, o.Otherwise) : at;
            }
            filling = false;
        }

        void OnPick(object sender, EventArgs e)
        {
            if (filling) return;
            ComboBox c = (ComboBox)sender;
            Opt o = (Opt)c.Tag;
            if (c.SelectedIndex < 0) return;
            store.Set(o.Key, o.Values[c.SelectedIndex]);
            store.Save();
            Help.Set(o.Label, o.Hint);
            if (Changed != null) Changed(o);
        }
    }
}
