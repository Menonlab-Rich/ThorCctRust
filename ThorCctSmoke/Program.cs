using System;
using System.Linq;
using ThorCctShim;

namespace ThorCctSmoke;

/// <summary>Direct C# smoke test of the shim against the virtual spectrometer.</summary>
internal static class Program
{
    private static int Main()
    {
        Shim.Init(logLevel: 2, withVirtual: true);

        var devices = Shim.Discover();
        Console.WriteLine($"devices: [{string.Join(", ", devices)}]");
        if (devices.Length == 0)
        {
            return Fail("no devices");
        }

        string target = devices.FirstOrDefault(d => d == "CCT10-VIRTUAL") ?? devices[0];
        Console.WriteLine($"connecting to '{target}'");
        Shim.Connect(target);

        var info = Shim.DeviceInfo();
        Console.WriteLine($"device info: firmware='{info.Firmware}' electronics='{info.ElectronicsId}' " +
                          $"adc={info.ResolutionAdc} limit={info.ClientLimitExposureMs}ms");

        Shim.SetExposure(8.3f);
        Console.WriteLine("exposure set to 8.3 ms");
        Shim.SetHwAverage(5);
        Console.WriteLine("hardware averaging set to 5 frames");

        Shim.UpdateDark(shutterDelayMs: 40);
        Console.WriteLine("dark spectrum updated");

        var s = Shim.Acquire(timeoutMs: 60_000);
        Console.WriteLine($"spectrum: len={s.WavelengthNm.Length} acquiredUnixMs={s.AcquiredUnixMs} " +
                          $"tick={s.Tick} exposure={s.ExposureMs}ms ave={s.HwAverage} " +
                          $"trig={s.Triggered} ampl={s.AmplitudeCorrected}");
        Console.WriteLine($"  x[0..2] = {s.WavelengthNm[0]}, {s.WavelengthNm[1]}, {s.WavelengthNm[2]}");
        Console.WriteLine($"  y range = {s.IntensityCounts.Min()}..{s.IntensityCounts.Max()}");

        Shim.Dispose();
        return 0;

        static int Fail(string message)
        {
            Console.Error.WriteLine(message);
            return 1;
        }
    }
}
