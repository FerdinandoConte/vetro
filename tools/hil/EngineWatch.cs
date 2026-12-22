// For run-hil.ps1 -Watch and -Load (#180); C# 5, the compiler of Windows PowerShell 5.1.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text.RegularExpressions;
using System.Threading;

namespace Vetro {

// Busy loops at normal priority, one thread each, inside this process: they cannot outlive it.
public static class BusyLoad {
    static volatile bool stop;
    static readonly List<Thread> threads = new List<Thread>();
    public static int Running { get { return threads.Count(t => t.IsAlive); } }

    // They also end by themselves after maxSeconds.
    public static void Start(int count, double maxSeconds) {
        Stop();
        stop = false;
        long end = Stopwatch.GetTimestamp() + (long)(maxSeconds * Stopwatch.Frequency);
        for (int i = 0; i < count; i++) {
            var t = new Thread(() => { while (!stop && Stopwatch.GetTimestamp() < end) { } });
            t.IsBackground = true;
            t.Start();
            threads.Add(t);
        }
    }

    public static void Stop() {
        stop = true;
        foreach (var t in threads) t.Join();
        threads.Clear();
    }
}

public class ThreadRow {
    public string Name;
    public string Module;             // where the thread started
    public int BasePriority;
    public int MaxPriority;           // the highest seen: 16 or more shows MMCSS
    public double CpuMsPerFrame;      // time on a CPU
    public double ReadyMsPerFrame;    // time ready to run, but waiting for a CPU
    internal int Ready, Seen;
    internal IntPtr Handle;
    internal ulong Cycles;
}

// Where the time of a frame goes in the engine, seen from outside and without administrator
// rights: per thread the time on a CPU and the time waiting for one, and the GPU engines' busy
// time. The states are samples (about 25 a second), the rest are the system's own counters.
public class EngineWatch {
    public double Seconds;
    public long Frames;
    public double Fps, EncodeMsPerFrame;
    public Dictionary<string, double> GpuBusyMsPerFrame = new Dictionary<string, double>();
    public Dictionary<string, double> OtherProgramsGpuPercent = new Dictionary<string, double>();
    public double CpuPerformancePercent;  // clock, as a percentage of the nominal one
    public List<ThreadRow> Threads;
    public int Samples;
    public string Problem;                // why a part is missing

    readonly int pid;
    readonly string telemetry;
    readonly Dictionary<int, ThreadRow> rows = new Dictionary<int, ThreadRow>();
    readonly Thread sampler;
    readonly Stopwatch time = Stopwatch.StartNew();
    readonly long[] frames0;
    readonly Dictionary<string, CounterSample> gpu0;
    readonly CounterSample cpu0;
    readonly KeyValuePair<string, long[]>[] modules;
    volatile bool stop;

    public EngineWatch(int pid, string telemetry) {
        this.pid = pid;
        this.telemetry = telemetry;
        using (var p = Process.GetProcessById(pid))
            modules = p.Modules.Cast<ProcessModule>().Select(m => new KeyValuePair<string, long[]>(m.ModuleName,
                new[] { m.BaseAddress.ToInt64(), m.BaseAddress.ToInt64() + m.ModuleMemorySize })).ToArray();
        gpu0 = Gpu();
        cpu0 = Cpu();
        frames0 = CountFrames(telemetry);
        time.Restart();
        sampler = new Thread(Sample);
        sampler.IsBackground = true;
        sampler.Priority = ThreadPriority.Highest;
        sampler.Start();
    }

    void Sample() {
        var random = new Random(1);  // uneven steps, so they cannot keep pace with the frames
        try {
            while (!stop) {
                using (var p = Process.GetProcessById(pid))
                    foreach (ProcessThread t in p.Threads) {
                        ThreadRow r;
                        if (!rows.TryGetValue(t.Id, out r)) rows[t.Id] = r = Open(t.Id);
                        r.Seen++;
                        r.BasePriority = t.BasePriority;
                        r.MaxPriority = Math.Max(r.MaxPriority, t.CurrentPriority);
                        int s = (int)t.ThreadState;
                        if (s == 1 || s == 3 || s == 7) r.Ready++;  // ready, standby, deferred ready
                    }
                Samples++;
                Thread.Sleep(random.Next(20, 60));
            }
        } catch (Exception e) { Problem = "sampling: " + e.Message; }
    }

    // Call it while the engine still runs.
    public void Finish() {
        stop = true;
        sampler.Join();
        Seconds = time.Elapsed.TotalSeconds;
        var frames = CountFrames(telemetry);
        Frames = frames[0] - frames0[0];
        Fps = Frames / Seconds;
        double n = Math.Max(1, Frames);
        EncodeMsPerFrame = (frames[1] - frames0[1]) / 1000.0 / n;
        foreach (var g in Gpu()) {
            CounterSample a;
            // An instance that is new since the start began at 0.
            long raw = g.Value.RawValue - (gpu0.TryGetValue(g.Key, out a) ? a.RawValue : 0);
            double ms = raw / 1e4;  // 100 ns units
            if (raw <= 0) continue;
            string type = g.Key.Substring(g.Key.IndexOf("engtype_") + 8);
            bool ours = g.Key.StartsWith("pid_" + pid + "_");
            var to = ours ? GpuBusyMsPerFrame : OtherProgramsGpuPercent;
            double old;
            to.TryGetValue(type, out old);
            to[type] = old + (ours ? ms / n : ms / (Seconds * 10));
        }
        CpuPerformancePercent = CounterSample.Calculate(cpu0, Cpu());
        double cyclesPerMs = 1000.0 * (int)Microsoft.Win32.Registry.GetValue(
            @"HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\CentralProcessor\0", "~MHz", 1);
        foreach (var r in rows.Values) {
            ulong c;
            if (r.Handle == IntPtr.Zero) continue;
            if (QueryThreadCycleTime(r.Handle, out c)) r.CpuMsPerFrame = (c - r.Cycles) / cyclesPerMs / n;
            CloseHandle(r.Handle);
        }
        foreach (var r in rows.Values) r.ReadyMsPerFrame = (double)r.Ready / Math.Max(1, Samples) * Seconds * 1000 / n;
        Threads = rows.Values.OrderByDescending(r => r.ReadyMsPerFrame + r.CpuMsPerFrame).ToList();
    }

    ThreadRow Open(int id) {
        var r = new ThreadRow { Name = "", Module = "?" };
        r.Handle = OpenThread(0x0840, false, id);  // query (limited) information
        if (r.Handle == IntPtr.Zero) return r;
        QueryThreadCycleTime(r.Handle, out r.Cycles);
        IntPtr text, start;
        if (GetThreadDescription(r.Handle, out text) >= 0) {
            r.Name = Marshal.PtrToStringUni(text);
            LocalFree(text);
        }
        if (NtQueryInformationThread(r.Handle, 9, out start, IntPtr.Size, IntPtr.Zero) == 0)
            foreach (var m in modules)
                if (m.Value[0] <= start.ToInt64() && start.ToInt64() < m.Value[1]) r.Module = m.Key;
        return r;
    }

    // {frames, sum of their encode times in microseconds}
    static long[] CountFrames(string path) {
        var r = new long[2];
        var times = new Regex("\"host_frame\".*\"encode_start_us\":(\\d+),\"encode_end_us\":(\\d+)");
        using (var f = new StreamReader(new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete)))
            for (string l; (l = f.ReadLine()) != null; ) {
                var m = times.Match(l);
                if (!m.Success) continue;
                r[0]++;
                r[1] += long.Parse(m.Groups[2].Value) - long.Parse(m.Groups[1].Value);
            }
        return r;
    }

    // Each program's running time per GPU engine; empty without a GPU (CI).
    Dictionary<string, CounterSample> Gpu() {
        var d = new Dictionary<string, CounterSample>();
        try {
            var all = new PerformanceCounterCategory("GPU Engine").ReadCategory()["Utilization Percentage"];
            foreach (InstanceData i in all.Values) d[i.InstanceName] = i.Sample;
        } catch (Exception e) { Problem = "GPU counters: " + e.Message; }
        return d;
    }

    CounterSample Cpu() {
        try {
            using (var c = new PerformanceCounter("Processor Information", "% Processor Performance", "_Total", true)) return c.NextSample();
        } catch (Exception e) { Problem = "CPU clock: " + e.Message; return CounterSample.Empty; }
    }

    [DllImport("kernel32")] static extern IntPtr OpenThread(int access, bool inherit, int id);
    [DllImport("kernel32")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32")] static extern bool QueryThreadCycleTime(IntPtr h, out ulong cycles);
    [DllImport("kernel32")] static extern int GetThreadDescription(IntPtr h, out IntPtr text);
    [DllImport("kernel32")] static extern IntPtr LocalFree(IntPtr p);
    [DllImport("ntdll")] static extern int NtQueryInformationThread(IntPtr h, int what, out IntPtr value, int size, IntPtr got);
}
}
