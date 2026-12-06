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
    // launcher.ini (%LOCALAPPDATA%\larp-launcher; LARP_LAUNCHER_DIR puts it elsewhere, for tests): key=value lines; in a value a line break is written as \n, a backslash as two.
    class Store
    {
        public static readonly string Dir = Environment.GetEnvironmentVariable("LARP_LAUNCHER_DIR")
            ?? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "larp-launcher");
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

    // Where a row is shown: the main window's two cards, or the Advanced window.
    enum Group { Main, Picture, Advanced }

    // A row's control: a drop-down list, the values side by side, or a slider over them.
    enum Kind { List, Segments, Slider }

    // One row: a setting and the values it offers. Ini or Env says where larp reads it; a row with
    // neither is used by the launcher itself (console, window, display, priority, precompile).
    class Opt
    {
        public Group Group;
        public string Key, Label, Otherwise, Hint;
        public string[] Values, Names;
        public string Ini;      // its key in the game's settings.ini, which the F10 menu also changes (null: not there)
        public string[] Inis;   // or several keys of settings.ini that the row sets together (null: not such a row)
        public string[][] Presets;   // with Inis: the keys' texts for each of Values (a null entry: the keys are left alone)
        public string Env;      // the variable larp reads it from (null: none)
        public string[] Sets;   // the variable's text for each of Values (null: the value itself; a null entry: not set)
        public string Disabled; // why the row is greyed out and not used (null: it is not)
        public Kind Kind;
        public string[] Notes;  // a line about each value, shown in the open list (null, or a null entry: none)
        public string[] Tags;   // a word beside each value ("RTX 50"); a list also tags the default (null: none)
        public Func<Store, string[]> NamesFor;   // names that depend on another row's value (null: Names stay)
        public Opt(Group group, string key, string label, string otherwise, string[] values, string[] names, string hint)
        {
            Group = group; Key = key; Label = label; Otherwise = otherwise; Values = values; Names = names; Hint = hint;
            Kind = values.Length == 2 ? Kind.Segments : Kind.List;
        }

        // The row's value: the stored one if the list has it, else the default. What the list shows and what
        // a run gets both come from here.
        public string Of(Store s)
        {
            return Array.IndexOf(Values, s.Get(Key, Otherwise)) < 0 ? Otherwise : s.Get(Key, Otherwise);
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
            Point at = f.Location;
            Size before = f.ClientSize;
            if (Math.Abs(k - 1f) < 0.01f) k = 1f;
            else { f.Scale(new SizeF(k, k)); f.Location = at; }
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
        public static void DarkScroll(Control c) { DarkScroll(c.Handle); }

        public static void DarkScroll(IntPtr window)
        {
            try { SetWindowTheme(window, "DarkMode_Explorer", null); }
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

    // What a row's control tells the panel: which of the row's values is picked.
    interface IPick
    {
        int Picked { get; set; }
        event EventHandler PickedChanged;
    }

    // A drop-down list drawn in the theme's colours: the field, and in the open list each value's name, its
    // tag ("default", "RTX 50"), a line about it and a mark on the one picked.
    class ThemedCombo : ComboBox, IPick
    {
        readonly Opt row;
        bool hover;
        int inUse = -1;   // the value picked when the list opened (while it is open SelectedIndex follows the mouse)
        public event EventHandler PickedChanged;
        public int Picked { get { return SelectedIndex; } set { SelectedIndex = value; } }

        [StructLayout(LayoutKind.Sequential)]
        struct ComboInfo { public int Size; public Rectangle Item, Button; public int State; public IntPtr Combo, Edit, List; }
        [DllImport("user32.dll")] static extern bool GetComboBoxInfo(IntPtr combo, ref ComboInfo info);

        public ThemedCombo(Opt row)
        {
            this.row = row;
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            DropDownStyle = ComboBoxStyle.DropDownList;
            DrawMode = DrawMode.OwnerDrawVariable;
            FlatStyle = FlatStyle.Flat;
            IntegralHeight = false;
            BackColor = Theme.Panel; ForeColor = Theme.Text; Font = Theme.Body;
            // (An owner-drawn list's height is its row's and 6 pixels: the scaling of the form leaves it alone.)
            ItemHeight = Theme.S(28) - 6;
            Items.AddRange(row.Names);
        }

        // The open list is a window of its own: dark scroll bars and edge for it too.
        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            ComboInfo i = new ComboInfo();
            i.Size = Marshal.SizeOf(typeof(ComboInfo));
            if (GetComboBoxInfo(Handle, ref i)) Theme.DarkScroll(i.List);
        }

        string Note(int i) { return row.Notes != null ? row.Notes[i] : null; }

        // A value's tag: the row's own for it, and "default" on the default.
        string TagOf(int i)
        {
            string tag = row.Tags != null ? row.Tags[i] : null;
            return row.Values[i] != row.Otherwise ? tag : tag == null ? "default" : tag + ", default";
        }

        protected override void OnMeasureItem(MeasureItemEventArgs e) { e.ItemHeight = Theme.S(e.Index >= 0 && Note(e.Index) != null ? 46 : 32); }
        protected override void OnMouseEnter(EventArgs e) { hover = true; Invalidate(); base.OnMouseEnter(e); }
        protected override void OnMouseLeave(EventArgs e) { hover = false; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnGotFocus(EventArgs e) { Invalidate(); base.OnGotFocus(e); }
        protected override void OnLostFocus(EventArgs e) { Invalidate(); base.OnLostFocus(e); }
        protected override void OnEnabledChanged(EventArgs e) { Invalidate(); base.OnEnabledChanged(e); }
        protected override void OnDropDownClosed(EventArgs e) { Invalidate(); base.OnDropDownClosed(e); }

        protected override void OnSelectedIndexChanged(EventArgs e)
        {
            Invalidate();
            base.OnSelectedIndexChanged(e);
            if (PickedChanged != null) PickedChanged(this, e);
        }

        // The list is as wide as its longest row and as high as all of them.
        protected override void OnDropDown(EventArgs e)
        {
            int widest = Width, high = 2;
            for (int i = 0; i < Items.Count; i++)
            {
                int name = TextRenderer.MeasureText(row.Names[i], Font).Width;
                if (TagOf(i) != null) name += TextRenderer.MeasureText(TagOf(i), Theme.Caption).Width + Theme.S(22);
                int note = Note(i) != null ? TextRenderer.MeasureText(Note(i), Theme.Small).Width : 0;
                widest = Math.Max(widest, Math.Max(name, note) + Theme.S(52));
                high += GetItemHeight(i);
            }
            DropDownWidth = widest;
            DropDownHeight = high;
            inUse = SelectedIndex;
            Invalidate();
            base.OnDropDown(e);
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            Graphics g = e.Graphics;
            Color behind = Theme.Behind(Parent);
            g.Clear(behind);
            bool lit = Enabled && (hover || Focused || DroppedDown);
            Color fill = !Enabled ? Theme.Mix(behind, Theme.Panel, 0.45) : hover ? Theme.Mix(Theme.Panel, Color.White, 0.05) : Theme.Panel;
            Color edge = !Enabled ? Theme.Mix(behind, Theme.Border, 0.6) : Focused || DroppedDown ? Theme.Accent : hover ? Theme.BorderHot : Theme.Border;
            Theme.FillRound(g, new Rectangle(0, 0, Width - 1, Height - 1), Theme.S(5), fill, edge);
            int arrow = Theme.S(28);
            if (SelectedIndex >= 0)
                TextRenderer.DrawText(g, row.Names[SelectedIndex], Font, new Rectangle(Theme.S(9), 0, Width - Theme.S(9) - arrow, Height),
                    Enabled ? Theme.Text : Theme.Faint, TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis | TextFormatFlags.NoPadding);
            float cx = Width - arrow / 2f - Theme.S(1), cy = Height / 2f, a = Theme.S(5);
            SmoothingMode was = g.SmoothingMode;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            using (Pen pen = new Pen(!Enabled ? Theme.Faint : lit ? Theme.Text : Theme.Dim, Theme.S(2)))
            {
                pen.StartCap = LineCap.Round; pen.EndCap = LineCap.Round; pen.LineJoin = LineJoin.Round;
                g.DrawLines(pen, new PointF[] { new PointF(cx - a, cy - a / 2), new PointF(cx, cy + a / 2), new PointF(cx + a, cy - a / 2) });
            }
            g.SmoothingMode = was;
        }

        protected override void OnDrawItem(DrawItemEventArgs e)
        {
            if (e.Index < 0) return;
            Graphics g = e.Graphics;
            Rectangle r = e.Bounds;
            using (SolidBrush b = new SolidBrush(Theme.Panel)) g.FillRectangle(b, r);
            if ((e.State & DrawItemState.Selected) != 0)
                Theme.FillRound(g, new Rectangle(r.X + Theme.S(3), r.Y + Theme.S(2), r.Width - Theme.S(7), r.Height - Theme.S(4)), Theme.S(5), Theme.Mix(Theme.Panel, Theme.Accent, 0.30), Theme.Mix(Theme.Panel, Theme.Accent, 0.55));
            const TextFormatFlags flags = TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding;
            string note = Note(e.Index), tag = TagOf(e.Index);
            // The name's line: the whole row, or its upper part over the line about it.
            Rectangle line = note == null ? r : new Rectangle(r.X, r.Y + Theme.S(4), r.Width, Theme.S(22));
            int x = r.X + Theme.S(12);
            int name = TextRenderer.MeasureText(g, row.Names[e.Index], Font, Size.Empty, flags).Width;
            TextRenderer.DrawText(g, row.Names[e.Index], Font, new Rectangle(x, line.Y, name, line.Height), Theme.Text, flags);
            if (tag != null)
            {
                int wide = TextRenderer.MeasureText(g, tag, Theme.Caption, Size.Empty, flags).Width + Theme.S(14);
                Rectangle pill = new Rectangle(x + name + Theme.S(8), line.Y + (line.Height - Theme.S(18)) / 2, wide, Theme.S(18));
                Theme.FillRound(g, pill, Theme.S(9), Theme.Mix(Theme.Panel, Theme.Dim, 0.25), Color.Empty);
                TextRenderer.DrawText(g, tag, Theme.Caption, pill, Theme.Dim, flags | TextFormatFlags.HorizontalCenter);
            }
            if (note != null)
                TextRenderer.DrawText(g, note, Theme.Small, new Rectangle(x, r.Y + Theme.S(24), r.Width - Theme.S(48), Theme.S(18)), Theme.Dim, flags | TextFormatFlags.EndEllipsis);
            if (e.Index != inUse) return;
            // A tick on the value in use.
            float cx = r.Right - Theme.S(20), cy = r.Y + r.Height / 2f, u = Theme.S(1);
            SmoothingMode was = g.SmoothingMode;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            using (Pen pen = new Pen(Theme.Accent, Theme.S(2)))
            {
                pen.StartCap = LineCap.Round; pen.EndCap = LineCap.Round; pen.LineJoin = LineJoin.Round;
                g.DrawLines(pen, new PointF[] { new PointF(cx - 5 * u, cy), new PointF(cx - u, cy + 4 * u), new PointF(cx + 6 * u, cy - 4 * u) });
            }
            g.SmoothingMode = was;
        }
    }

    // A row's control that is not a list: the mouse, the arrow keys and the wheel pick one of the row's values.
    abstract class Picker : Control, IPick
    {
        protected readonly Opt Row;
        protected int Hover = -1;
        int picked;
        public event EventHandler PickedChanged;

        protected Picker(Opt row)
        {
            Row = row;
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw | ControlStyles.Selectable, true);
            TabStop = true;
            Font = Theme.Body;
        }

        public int Picked
        {
            get { return picked; }
            set
            {
                value = Math.Max(0, Math.Min(Row.Values.Length - 1, value));
                if (value == picked) return;
                picked = value;
                Invalidate();
                if (PickedChanged != null) PickedChanged(this, EventArgs.Empty);
            }
        }

        // The value at x (-1: none there).
        protected abstract int At(int x);
        // What the wheel turned up does: the value before (a list's way) or the next (a slider's).
        protected virtual int WheelUp { get { return -1; } }

        protected override bool IsInputKey(Keys key) { return key == Keys.Left || key == Keys.Right || base.IsInputKey(key); }

        protected override void OnKeyDown(KeyEventArgs e)
        {
            if (e.KeyCode == Keys.Left) Picked--;
            else if (e.KeyCode == Keys.Right) Picked++;
            else if (e.KeyCode == Keys.Home) Picked = 0;
            else if (e.KeyCode == Keys.End) Picked = Row.Values.Length - 1;
            base.OnKeyDown(e);
        }

        protected override void OnMouseWheel(MouseEventArgs e) { Picked += e.Delta > 0 ? WheelUp : -WheelUp; }

        protected override void OnMouseDown(MouseEventArgs e)
        {
            Focus();
            if (e.Button == MouseButtons.Left && At(e.X) >= 0) Picked = At(e.X);
            base.OnMouseDown(e);
        }

        protected override void OnMouseMove(MouseEventArgs e)
        {
            int at = At(e.X);
            if (e.Button == MouseButtons.Left && at >= 0) Picked = at;
            if (at != Hover) { Hover = at; Invalidate(); }
            base.OnMouseMove(e);
        }

        protected override void OnMouseLeave(EventArgs e) { Hover = -1; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnGotFocus(EventArgs e) { Invalidate(); base.OnGotFocus(e); }
        protected override void OnLostFocus(EventArgs e) { Invalidate(); base.OnLostFocus(e); }
        protected override void OnEnabledChanged(EventArgs e) { Invalidate(); base.OnEnabledChanged(e); }
    }

    // A few values side by side, the one picked lit: for a row of two to four short values.
    class Segmented : Picker
    {
        public Segmented(Opt row) : base(row) { }

        protected override int At(int x) { return Math.Max(0, Math.Min(Row.Values.Length - 1, x * Row.Values.Length / Math.Max(1, Width))); }

        protected override void OnPaint(PaintEventArgs e)
        {
            Graphics g = e.Graphics;
            Color behind = Theme.Behind(Parent);
            g.Clear(behind);
            Theme.FillRound(g, new Rectangle(0, 0, Width - 1, Height - 1), Theme.S(5), Enabled ? Theme.Panel : Theme.Mix(behind, Theme.Panel, 0.45),
                !Enabled ? Theme.Mix(behind, Theme.Border, 0.6) : Focused && ShowFocusCues ? Theme.Accent : Theme.Border);
            const TextFormatFlags flags = TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding;
            int n = Row.Values.Length;
            for (int i = 0; i < n; i++)
            {
                Rectangle seg = Rectangle.FromLTRB(i * Width / n + Theme.S(3), Theme.S(3), (i + 1) * Width / n - Theme.S(3) - 1, Height - Theme.S(3) - 1);
                if (i == Picked) Theme.FillRound(g, seg, Theme.S(4), Enabled ? Theme.Mix(Theme.Panel, Theme.Accent, 0.30) : Theme.Raised, Enabled ? Theme.Accent : Color.Empty);
                else if (i == Hover && Enabled) Theme.FillRound(g, seg, Theme.S(4), Theme.Raised, Color.Empty);
                // The name, and after it the value's tag, smaller.
                string tag = Row.Tags != null ? Row.Tags[i] : null;
                int name = TextRenderer.MeasureText(g, Row.Names[i], Font, Size.Empty, flags).Width;
                int after = tag == null ? 0 : TextRenderer.MeasureText(g, tag, Theme.Caption, Size.Empty, flags).Width + Theme.S(6);
                int x = seg.X + (seg.Width - name - after) / 2;
                TextRenderer.DrawText(g, Row.Names[i], Font, new Rectangle(x, 0, name, Height), !Enabled ? Theme.Faint : i == Picked ? Theme.Text : Theme.Dim, flags);
                if (tag != null) TextRenderer.DrawText(g, tag, Theme.Caption, new Rectangle(x + name + Theme.S(6), 1, after, Height), Theme.Faint, flags);
            }
        }
    }

    // A strength: a track with a stop for each of the row's values, and the picked one's name beside it.
    class Slider : Picker
    {
        public Slider(Opt row) : base(row) { }

        protected override int WheelUp { get { return 1; } }

        int First { get { return Theme.S(10); } }
        int Last { get { return Width - Theme.S(126); } }
        int Stop(int i) { return First + i * (Last - First) / (Row.Values.Length - 1); }

        protected override int At(int x)
        {
            if (x > Last + Theme.S(12)) return -1;
            return Math.Max(0, Math.Min(Row.Values.Length - 1, (int)Math.Round((x - First) * (Row.Values.Length - 1) / (double)(Last - First))));
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            Graphics g = e.Graphics;
            g.Clear(Theme.Behind(Parent));
            g.SmoothingMode = SmoothingMode.AntiAlias;
            int mid = Height / 2, zero = Array.IndexOf(Row.Values, Row.Otherwise);
            Color lit = Enabled ? Theme.Accent : Theme.Faint;
            using (Pen track = new Pen(Enabled ? Theme.Border : Theme.Mix(Theme.Behind(Parent), Theme.Border, 0.6), Theme.S(4)))
            using (Pen filled = new Pen(lit, Theme.S(4)))
            using (SolidBrush dot = new SolidBrush(Theme.Faint))
            using (SolidBrush thumb = new SolidBrush(!Enabled ? Theme.Faint : Hover >= 0 || Focused ? Color.White : Theme.Text))
            using (Pen ring = new Pen(lit, Theme.S(2)))
            {
                track.StartCap = track.EndCap = filled.StartCap = filled.EndCap = LineCap.Round;
                g.DrawLine(track, First, mid, Last, mid);
                // Lit from the default's stop (Off) to the thumb.
                if (Picked != zero) g.DrawLine(filled, Stop(zero), mid, Stop(Picked), mid);
                for (int i = 0; i < Row.Values.Length; i++)
                    if (i != Picked) g.FillEllipse(dot, Stop(i) - Theme.S(1), mid - Theme.S(1), Theme.S(2), Theme.S(2));
                int r = Theme.S(7);
                g.FillEllipse(thumb, Stop(Picked) - r, mid - r, 2 * r, 2 * r);
                if (Enabled && (Picked != zero || (Focused && ShowFocusCues))) g.DrawEllipse(ring, Stop(Picked) - r, mid - r, 2 * r, 2 * r);
            }
            TextRenderer.DrawText(g, Row.Names[Picked], Font, new Rectangle(Last + Theme.S(18), 0, Width - Last - Theme.S(18), Height),
                !Enabled ? Theme.Faint : Picked == zero ? Theme.Dim : Theme.Text, TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding);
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
            Set("Settings", "Select a setting to read what it does. A right click on a setting puts it back to its default.");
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

    // The rows of options: a label and the row's control each (a list, segments or a slider). A right click on
    // a row puts it back to its default.
    class OptionsPanel : Panel
    {
        readonly Store store;
        readonly Opt[] options;
        readonly Dictionary<string, IPick> picks = new Dictionary<string, IPick>();
        bool filling;
        readonly HelpPane help;   // the card with the text of the setting in hand: the window's
        readonly ToolTip tips = new ToolTip();
        public const int LabelWidth = 124, RowPitch = 32;
        readonly Action changed;

        // `changed`: after a row's new value is in the store. Every window's panel writes the game's
        // settings.ini there (a panel that did not lost its choice to the file's old value: Advanced, 1.2.x).
        public OptionsPanel(Store store, HelpPane help, int width, Opt[] list, Action changed)
        {
            this.store = store;
            this.help = help;
            this.changed = changed;
            options = list;
            BackColor = Theme.Surface;
            Width = width;
            int y = 0;
            foreach (Opt o in options)
            {
                Opt row = o;
                Label l = Theme.Label(o.Label, Theme.Body, Theme.Text);
                l.Location = new Point(0, y + 5);
                Controls.Add(l);
                Control c = o.Kind == Kind.Slider ? new Slider(o) : o.Kind == Kind.Segments ? (Control)new Segmented(o) : new ThemedCombo(o);
                c.SetBounds(LabelWidth, y, width - LabelWidth, 28);
                IPick pick = (IPick)c;
                pick.PickedChanged += delegate { OnPick(row, pick.Picked); };
                c.Enter += delegate { help.Set(row.Label, row.Hint); };
                MouseEventHandler reset = delegate(object sender, MouseEventArgs e)
                {
                    if (e.Button == MouseButtons.Right && c.Enabled) pick.Picked = Array.IndexOf(row.Values, row.Otherwise);
                };
                c.MouseUp += reset;
                l.MouseUp += reset;
                // A greyed-out control shows no tooltip of its own: the label carries it.
                if (o.Disabled != null) { tips.SetToolTip(l, o.Disabled); c.Enabled = false; }
                Controls.Add(c);
                picks[o.Key] = pick;
                y += RowPitch;
            }
            Height = y - (RowPitch - 28);
            Fill();
        }

        // What the controls show, from the store (and the names that depend on another row, made again).
        public void Fill()
        {
            filling = true;
            foreach (Opt o in options)
            {
                IPick pick = picks[o.Key];
                if (o.NamesFor != null) o.Names = o.NamesFor(store);
                pick.Picked = Array.IndexOf(o.Values, o.Of(store));
                ((Control)pick).Invalidate();
            }
            filling = false;
        }

        void OnPick(Opt o, int at)
        {
            if (filling || at < 0) return;
            store.Set(o.Key, o.Values[at]);
            store.Save();
            help.Set(o.Label, o.Hint);
            changed();
        }

        // A row's control, by the row's key: which value it shows, and picking one as the player does.
        public int Picked(string key) { return picks[key].Picked; }
        public void Pick(string key, int at) { picks[key].Picked = at; }
    }
}
