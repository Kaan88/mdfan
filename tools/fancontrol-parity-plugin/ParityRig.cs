// Fan Control plugin for mdfan's parity check. GPL-3.0-or-later.
//
// It records how Fan Control's curve and sensor types respond to a known temperature program, without touching real
// fans: two scripted temperature sensors feed test curves, and each test curve drives one of this plugin's virtual
// controls, which log every percentage Fan Control sets. Uses only Fan Control's public plugin API.
//
// Output: %LOCALAPPDATA%\mdfan-parity\parity-<yyyyMMdd-HHmmss>.csv, one row per Fan Control update cycle.
// Sensor A's value is also written to %LOCALAPPDATA%\mdfan-parity\temp_a.sensor for Fan Control's File sensor (it only accepts .sensor files).

using System.Globalization;
using System.Text;
using FanControl.Plugins;

namespace MdfanParity;

public sealed class ParityPlugin : IPlugin2
{
    // Each Fan Control type under test gets its own virtual control.
    static readonly (string Key, string Name)[] Controls =
    [
        ("graph", "Parity Graph"),
        ("linear", "Parity Linear"),
        ("flat", "Parity Flat"),
        ("trigger", "Parity Trigger"),
        ("auto", "Parity Auto"),
        ("mixcurve", "Parity Mix curve"),
        ("sync", "Parity Sync"),
        ("offset", "Parity Offset sensor"),
        ("file", "Parity File sensor"),
        ("timeavg", "Parity TimeAvg sensor"),
        ("mixsensor", "Parity Mix sensor"),
        ("mixcurve1", "Parity Curve mix 1"),
        ("mixsensor1", "Parity Sensor mix 1"),
        ("mixcurve2", "Parity Curve mix 2"),
        ("mixsensor2", "Parity Sensor mix 2"),
        ("mixcurve3", "Parity Curve mix 3"),
        ("mixsensor3", "Parity Sensor mix 3"),
        ("mixcurve4", "Parity Curve mix 4"),
        ("mixsensor4", "Parity Sensor mix 4"),
        ("nested", "Parity Nested maximum"),
        ("syncminus", "Parity Sync minus 8"),
        ("syncrel", "Parity Sync plus 20 pct"),
        ("trigdual", "Parity Trigger 2 up 6 down"),
        ("floor", "Parity Floor and rates"),
        ("direct", "Parity Direct graph"),
        ("offsetrel", "Parity Offset minus 15 pct"),
        ("nestedavg", "Parity Nested average"),
    ];

    readonly IPluginLogger? _logger;
    readonly object _gate = new();
    readonly ScriptedSensor _a = new("mdfan-parity/temp/a", "Parity Temp A");
    readonly ScriptedSensor _b = new("mdfan-parity/temp/b", "Parity Temp B");
    readonly List<VirtualControl> _controls = [];
    readonly string _dir = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "mdfan-parity");
    StreamWriter? _log;
    DateTime _start;

    public ParityPlugin(IPluginLogger logger) => _logger = logger;

    public string Name => "mdfan parity rig";

    public void Initialize() { }

    public void Load(IPluginSensorsContainer container)
    {
        // Never let this test plugin take Fan Control's initialisation down with it.
        try
        {
            LoadCore(container);
        }
        catch (Exception e)
        {
            _logger?.Log($"mdfan parity rig: load failed, plugin inactive: {e}");
        }
    }

    void LoadCore(IPluginSensorsContainer container)
    {
        lock (_gate)
        {
            Directory.CreateDirectory(_dir);
            _start = DateTime.UtcNow;
            _controls.Clear();
            foreach (var (key, name) in Controls)
            {
                _controls.Add(new VirtualControl($"mdfan-parity/control/{key}", name, _gate));
            }
            container.TempSensors.Add(_a);
            container.TempSensors.Add(_b);
            foreach (var control in _controls)
            {
                container.ControlSensors.Add(control);
            }

            var path = Path.Combine(_dir, $"parity-{DateTime.Now:yyyyMMdd-HHmmss}.csv");
            _log = new StreamWriter(path, append: false, Encoding.UTF8) { AutoFlush = true };
            var header = new StringBuilder("unix_ms,t_s,temp_a,temp_b");
            foreach (var (key, _) in Controls)
            {
                header.Append(',').Append(key).Append(",sets_").Append(key);
            }
            _log.WriteLine(header.ToString());
            _logger?.Log($"mdfan parity rig: logging to {path}, program length {Program.Length:F0} s");
            Tick();
        }
    }

    public void Update()
    {
        try
        {
            lock (_gate)
            {
                Tick();
            }
        }
        catch (Exception e)
        {
            _logger?.Log($"mdfan parity rig: update failed: {e.Message}");
        }
    }

    public void Close()
    {
        lock (_gate)
        {
            _log?.Dispose();
            _log = null;
        }
    }

    // Advance the scripted sensors and log one row with the last value each control was set to.
    void Tick()
    {
        var t = (DateTime.UtcNow - _start).TotalSeconds;
        var (a, b) = Program.At(t);
        _a.Value = a;
        _b.Value = b;
        try
        {
            File.WriteAllText(Path.Combine(_dir, "temp_a.sensor"),
                a.HasValue ? a.Value.ToString("F1", CultureInfo.InvariantCulture) : "");
        }
        catch (IOException)
        {
            // The File sensor may be reading it right now; the next cycle writes again.
        }
        if (_log is null)
        {
            return;
        }
        var ic = CultureInfo.InvariantCulture;
        var row = new StringBuilder();
        row.Append(DateTimeOffset.UtcNow.ToUnixTimeMilliseconds()).Append(',')
           .Append(t.ToString("F3", ic)).Append(',')
           .Append(a?.ToString("F2", ic)).Append(',')
           .Append(b?.ToString("F2", ic));
        foreach (var control in _controls)
        {
            var (value, sets) = control.TakeSample();
            row.Append(',').Append(value?.ToString("F2", ic)).Append(',').Append(sets);
        }
        _log.WriteLine(row.ToString());
    }
}

sealed class ScriptedSensor(string id, string name) : IPluginSensor
{
    public string Id { get; } = id;
    public string Name { get; } = name;
    public float? Value { get; set; }
    public void Update() { }
}

sealed class VirtualControl(string id, string name, object gate) : IPluginControlSensor
{
    float? _value;
    int _sets;

    public string Id { get; } = id;
    public string Name { get; } = name;
    public float? Value
    {
        get { lock (gate) { return _value; } }
    }

    public void Set(float val)
    {
        lock (gate)
        {
            _value = val;
            _sets++;
        }
    }

    public void Reset()
    {
        lock (gate)
        {
            _value = null;
        }
    }

    public void Update() { }

    // The last value set, and how many Set calls happened since the previous sample.
    internal (float? Value, int Sets) TakeSample()
    {
        var sample = (_value, _sets);
        _sets = 0;
        return sample;
    }
}

// The temperature program: piecewise linear keyframes for sensor A (null = missing), a slow sine for sensor B.
static class Program
{
    static readonly List<(double T, float? A)> Keys = Build();

    public static double Length => Keys[Keys.Count - 1].T;

    static List<(double, float?)> Build()
    {
        var k = new List<(double, float?)>();
        double t = 0;
        void Hold(float v, double s) { k.Add((t, v)); t += s; k.Add((t, v)); }
        void Ramp(float to, double s) { t += s; k.Add((t, to)); }
        void Step(float to) { k.Add((t, to)); }
        void Wiggle(float centre, float amplitude, double period, double s)
        {
            var end = t + s;
            var up = true;
            while (t < end)
            {
                var v = centre + (up ? amplitude : -amplitude);
                k.Add((t, v));
                t += period;
                k.Add((t, v));
                up = !up;
            }
        }

        Hold(40, 90);                      // settle
        Ramp(90, 100); Hold(90, 60);       // slow rise, 0.5 °C/s, then hold hot
        Step(50); Hold(50, 90);            // sudden drop
        Step(80); Hold(80, 60);            // sudden rise
        Step(60); Hold(60, 20);
        Wiggle(60, 1, 2, 40);              // ±1 °C noise: inside typical hysteresis
        Wiggle(60, 3, 2, 40);              // ±3 °C noise: outside it
        Step(45); Hold(45, 30);
        Ramp(75, 60); Hold(75, 30);        // through trigger-style thresholds upward
        Ramp(45, 60); Hold(45, 30);        // and back down
        Step(85); Hold(85, 3);             // 3 s spike: response time
        Step(50); Hold(50, 40);
        for (var i = 0; i < 8; i++)        // bursts
        {
            Step(80); Hold(80, 15);
            Step(45); Hold(45, 15);
        }
        for (var s = 0; s < 480; s += 2)   // slow swing 30-95 °C, period 240 s
        {
            k.Add((t, (float)(62.5 - 32.5 * Math.Cos(2 * Math.PI * s / 240.0))));
            t += 2;
        }
        Step(70); Hold(70, 30);
        k.Add((t, null)); t += 20; k.Add((t, null)); // sensor missing for 20 s
        Step(70); Hold(70, 30);
        Step(40); Hold(40, 120);           // final settle
        return k;
    }

    public static (float? A, float? B) At(double t)
    {
        var b = (float)(50 + 15 * Math.Sin(2 * Math.PI * t / 180.0));
        var last = Keys[Keys.Count - 1];
        if (t >= last.T)
        {
            return (last.A, b);
        }
        // Last keyframe at or before t; interpolate towards the next one when both have values.
        var i = Keys.FindLastIndex(key => key.T <= t);
        if (i < 0)
        {
            return (Keys[0].A, b);
        }
        var (t0, a0) = Keys[i];
        if (i + 1 >= Keys.Count || a0 is null)
        {
            return (a0, b);
        }
        var (t1, a1) = Keys[i + 1];
        if (a1 is null || t1 <= t0)
        {
            return (a0, b);
        }
        var f = (t - t0) / (t1 - t0);
        return ((float)(a0.Value + (a1.Value - a0.Value) * f), b);
    }
}
