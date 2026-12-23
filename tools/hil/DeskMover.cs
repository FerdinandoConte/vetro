// For run-hil.ps1 -MoveWindow (#103); C# 5, the compiler of Windows PowerShell 5.1.
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text.RegularExpressions;
using System.Threading;
using System.Windows.Forms;

namespace Vetro {

// One monitor of the desktop, in physical pixels.
public class Display {
    public string Id, Name;
    public Rectangle Bounds;
    public int Hz;

    // The virtual monitor, known as vetro-display knows it: by the driver's hardware id. Null when
    // there is not exactly one, or when another monitor shows the same part of the desktop (Duplicate).
    public static Display Virtual(IEnumerable<Display> all) {
        var ours = all.Where(d => string.Equals(d.Id, @"Root\MttVDD", StringComparison.OrdinalIgnoreCase)).ToList();
        if (ours.Count != 1 || ours[0].Bounds.IsEmpty) return null;
        return all.Any(d => d != ours[0] && d.Bounds.IntersectsWith(ours[0].Bounds)) ? null : ours[0];
    }

    public static List<Display> All() {
        var all = new List<Display>();
        var d = new Device { Size = Marshal.SizeOf(typeof(Device)) };
        for (int i = 0; EnumDisplayDevicesW(null, i, ref d, 0); i++) {
            var mode = new byte[220];  // DEVMODEW
            mode[68] = 220;            // dmSize
            if ((d.State & 1) == 0 || !EnumDisplaySettingsW(d.Name, -1, mode)) continue;  // not on the desktop
            Func<int, int> at = o => BitConverter.ToInt32(mode, o);
            all.Add(new Display { Id = d.Id, Name = d.Name, Bounds = new Rectangle(at(76), at(80), at(172), at(176)), Hz = at(184) });
        }
        return all;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct Device {
        public int Size;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string Name;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Text;
        public int State;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Id;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Key;
    }
    [DllImport("user32", CharSet = CharSet.Unicode)] static extern bool EnumDisplayDevicesW(string device, int i, ref Device d, int flags);
    [DllImport("user32", CharSet = CharSet.Unicode)] static extern bool EnumDisplaySettingsW(string device, int mode, byte[] devmode);
}

// Where the window is at a time: pure, so -SelfTest checks it.
public static class MotionPath {
    public const long PhaseUs = 10000000;  // SCRIPT_PHASE_US of vetro-hil; a test there compares them
    // vetro-hil counts the phases from the first moving frame, a little after the first move. Each
    // moving phase ends this early, and all but the first start this late, so none of its moves
    // counts as still.
    public const long EdgeUs = 40000;

    // How long the window has moved, us after the first move; constant in a still phase.
    public static double MovedSeconds(long us) {
        long cycle = us / (2 * PhaseUs), into = us % (2 * PhaseUs);
        return (cycle * (PhaseUs - 2 * EdgeUs) + Math.Min(Math.Max(into, cycle == 0 ? 0 : EdgeUs), PhaseUs - EdgeUs)) / 1e6;
    }

    // At least one move per refresh of the moving time. With fewer, refreshes without a new picture
    // are the window's fault, and the run would read as a slow engine or a still screen.
    public static bool Enough(int moves, int hz, double seconds) {
        return moves > 0 && moves >= hz * MovedSeconds((long)(seconds * 1e6));
    }

    // Half the monitor's width and height, bouncing between its edges.
    public static Rectangle At(Rectangle monitor, double moved) {
        int w = monitor.Width / 2, h = monitor.Height / 2;
        return new Rectangle(monitor.X + Bounce(600 * moved, monitor.Width - w), monitor.Y + Bounce(400 * moved, monitor.Height - h), w, h);
    }

    static int Bounce(double way, int room) {
        if (room <= 0) return 0;
        way %= 2 * room;
        return (int)(way < room ? way : 2 * room - way);
    }
}

// The longest time without a move inside the moving phases; the still phases do not count, because
// MovedSeconds stands still in them. An average (Enough) hides one long standstill.
public class Pauses {
    public double Longest, Start;  // seconds; Start is after the first move, still phases included
    long last;

    // A move, or the end of the motion.
    public void Add(long us) {
        double pause = MotionPath.MovedSeconds(us) - MotionPath.MovedSeconds(last);
        if (pause > Longest) { Longest = pause; Start = last / 1e6; }
        last = us;
    }

    // A second is a tenth of a phase: the frame rate of that phase would read 10 % low.
    public bool TooLong { get { return Longest > 1; } }
}

// The window: never active, no taskbar button, and only MoveTo can move it.
sealed class MovingWindow : Form {
    readonly Display on;
    bool moving;

    public MovingWindow(Display on) {
        this.on = on;
        FormBorderStyle = FormBorderStyle.None;
        StartPosition = FormStartPosition.Manual;
        ShowInTaskbar = false;
        BackColor = Color.White;
        Bounds = MotionPath.At(on.Bounds, 0);
    }

    protected override bool ShowWithoutActivation { get { return true; } }

    protected override CreateParams CreateParams {
        get {
            var p = base.CreateParams;
            p.ExStyle |= 0x08000000 | 0x80 | 0x8;  // WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST
            return p;
        }
    }

    // Lines of text, so that a moving frame costs the encoder about what a dragged document does.
    protected override void OnPaint(PaintEventArgs e) {
        using (var font = new Font("Segoe UI", 20, GraphicsUnit.Pixel))
            for (int y = 0; y < Height; y += 30)
                e.Graphics.DrawString(string.Concat(Enumerable.Repeat("Vetro: automatic motion test, this window closes by itself. ", 6)), font, Brushes.Black, 10 - y % 210, y);
    }

    // Windows moves the windows of a monitor that goes away onto another one: not this window.
    protected override void WndProc(ref Message m) {
        if (m.Msg == 0x46 && !moving) {  // WM_WINDOWPOSCHANGING; WINDOWPOS.flags |= SWP_NOSIZE | SWP_NOMOVE
            int flags = 2 * IntPtr.Size + 16;
            Marshal.WriteInt32(m.LParam, flags, Marshal.ReadInt32(m.LParam, flags) | 3);
        }
        base.WndProc(ref m);
    }

    public void MoveTo(Point p) {
        moving = true;
        bool done = SetWindowPos(Handle, IntPtr.Zero, p.X, p.Y, 0, 0, 0x215);  // no size, z-order, activation or owner change
        moving = false;
        if (!done || DeskMover.Where(Handle).Location != p) throw new InvalidOperationException("the window did not move");
    }

    // The monitor under the window is still the virtual one, at the same place and size.
    public bool OnItsMonitor() {
        var i = new Info { Size = Marshal.SizeOf(typeof(Info)) };
        return GetMonitorInfoW(MonitorFromWindow(Handle, 0), ref i) && i.Name == on.Name
            && Rectangle.FromLTRB(i.Left, i.Top, i.Right, i.Bottom) == on.Bounds;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct Info {
        public int Size, Left, Top, Right, Bottom, WorkLeft, WorkTop, WorkRight, WorkBottom, Flags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string Name;
    }
    [DllImport("user32")] static extern bool SetWindowPos(IntPtr w, IntPtr after, int x, int y, int cx, int cy, int flags);
    [DllImport("user32")] static extern IntPtr MonitorFromWindow(IntPtr w, int flags);
    [DllImport("user32", CharSet = CharSet.Unicode)] static extern bool GetMonitorInfoW(IntPtr monitor, ref Info i);
}

// Moves the window from a thread of this process, so it cannot outlive it; it also closes when the
// engine exits, when its monitor changes, after `seconds`, and on Stop.
public class DeskMover {
    public string Problem;
    public double Seconds, CpuPercent;  // of one logical processor
    public int Moves;
    public readonly Pauses Pauses = new Pauses();
    public IntPtr Window;
    public int Session;
    public long StartUs;                // the first moving frame's capture_us, by ReadStart

    readonly Display on;
    readonly IntPtr engine;
    readonly string telemetry;
    readonly double seconds;
    readonly Thread thread;
    long written;                       // the telemetry's length before the first move
    volatile bool stop;

    public DeskMover(Display on, IntPtr engine, string telemetry, double seconds) {
        this.on = on;
        this.engine = engine;
        this.telemetry = telemetry;
        this.seconds = seconds;
        thread = new Thread(Run);
        thread.IsBackground = true;
        thread.Priority = ThreadPriority.AboveNormal;  // a late step would look like a frame the engine lost
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
    }

    public bool Running { get { return thread.IsAlive; } }

    public void Stop() {
        stop = true;
        thread.Join();
    }

    void Run() {
        IntPtr timer = IntPtr.Zero;
        try {
            SetThreadDpiAwarenessContext(new IntPtr(-4));  // per monitor v2: real pixels
            timer = CreateWaitableTimerExW(IntPtr.Zero, null, 2, 0x1F0003);  // high resolution
            if (timer == IntPtr.Zero) throw new Win32Exception();
            using (var w = new MovingWindow(on)) {
                Window = w.Handle;
                // Shown and painted before the first move, so the first moving frame is on time.
                bool shown = false;
                var time = Stopwatch.StartNew();
                Steps(w, timer, 0.5, time, () => { if (!shown) { w.Show(); shown = true; } });
                using (var f = Open()) written = f.Length;
                ulong c0, c1;
                QueryThreadCycleTime(GetCurrentThread(), out c0);
                time.Restart();
                var last = w.Location;
                Steps(w, timer, seconds, time, () => {
                    long us = time.ElapsedTicks * 1000000 / Stopwatch.Frequency;
                    var p = MotionPath.At(on.Bounds, MotionPath.MovedSeconds(us)).Location;
                    if (p == last) return;
                    w.MoveTo(last = p);
                    Moves++;
                    Pauses.Add(us);
                });
                Seconds = Math.Min(time.Elapsed.TotalSeconds, seconds);  // the last step ends a little late
                Pauses.Add((long)(Seconds * 1e6));
                QueryThreadCycleTime(GetCurrentThread(), out c1);
                int mhz = (int)Microsoft.Win32.Registry.GetValue(@"HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\CentralProcessor\0", "~MHz", 1);
                CpuPercent = (c1 - c0) / (mhz * 1e4) / Seconds;
            }
        } catch (Exception e) { Problem = e.Message; }
        finally { if (timer != IntPtr.Zero) CloseHandle(timer); }
    }

    // A quarter more steps than refreshes, so that no refresh finds the window where it was, even
    // though the timer and the monitor do not run in step.
    void Steps(MovingWindow w, IntPtr timer, double until, Stopwatch time, Action step) {
        long period = Stopwatch.Frequency * 4 / (5 * (on.Hz > 1 ? on.Hz : 60)), next = 0;
        while (!stop && Problem == null && time.Elapsed.TotalSeconds < until && WaitForSingleObject(engine, 0) == 258) {
            if (!w.OnItsMonitor()) { Problem = "the virtual monitor changed or went away"; return; }
            step();
            Application.DoEvents();
            long now = time.ElapsedTicks;
            next += period;
            if (next <= now) next = now + period;
            long due = -Math.Max(1, (next - now) * 10000000 / Stopwatch.Frequency);
            if (!SetWaitableTimer(timer, ref due, 0, IntPtr.Zero, IntPtr.Zero, false)) throw new Win32Exception();
            WaitForSingleObject(timer, 1000);
        }
    }

    FileStream Open() { return new FileStream(telemetry, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete); }

    // The first frame the engine wrote after the first move; false if there is none.
    public bool ReadStart() {
        // From the start of a line only: the first one here may be cut.
        var frame = new Regex("^\\{\"type\":\"host_frame\",\"session\":(\\d+),.*\"capture_us\":(\\d+)");
        using (var f = Open()) {
            f.Seek(written, SeekOrigin.Begin);
            using (var r = new StreamReader(f))
                for (string l; (l = r.ReadLine()) != null; ) {
                    var m = frame.Match(l);
                    if (!m.Success) continue;
                    Session = int.Parse(m.Groups[1].Value);
                    StartUs = long.Parse(m.Groups[2].Value);
                    return true;
                }
        }
        return false;
    }

    // Where a window is; empty when there is no such window.
    public static Rectangle Where(IntPtr w) {
        int[] r = new int[4];
        return GetWindowRect(w, r) ? Rectangle.FromLTRB(r[0], r[1], r[2], r[3]) : Rectangle.Empty;
    }

    [DllImport("user32")] static extern bool GetWindowRect(IntPtr w, [Out] int[] r);
    // For -SelfTest: the active window, its process and title.
    public static string Foreground() {
        var w = GetForegroundWindow();
        var title = new System.Text.StringBuilder(100);
        int pid;
        GetWindowThreadProcessId(w, out pid);
        GetWindowTextW(w, title, 100);
        return w + " of process " + pid + " '" + title + "'";
    }

    [DllImport("user32")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32")] static extern int GetWindowThreadProcessId(IntPtr w, out int pid);
    [DllImport("user32", CharSet = CharSet.Unicode)] static extern int GetWindowTextW(IntPtr w, System.Text.StringBuilder text, int size);
    [DllImport("user32")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] static extern IntPtr CreateWaitableTimerExW(IntPtr security, string name, int flags, int access);
    [DllImport("kernel32", SetLastError = true)] static extern bool SetWaitableTimer(IntPtr timer, ref long due, int period, IntPtr routine, IntPtr arg, bool resume);
    [DllImport("kernel32")] static extern int WaitForSingleObject(IntPtr h, int ms);
    [DllImport("kernel32")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32")] static extern IntPtr GetCurrentThread();
    [DllImport("kernel32")] static extern bool QueryThreadCycleTime(IntPtr h, out ulong cycles);
}
}
