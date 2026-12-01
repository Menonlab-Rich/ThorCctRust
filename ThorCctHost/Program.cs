using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using System.Text.Json;
using ThorCctShim;

namespace ThorCctHost;

/// <summary>
/// JSON-lines host for the ThorCctShim command layer.
/// Requests on stdin, one JSON object per line:
///   {"id":N,"cmd":"init","logLevel":2,"virtual":true}
///   {"id":N,"cmd":"discover"}
///   {"id":N,"cmd":"connect","deviceId":"CCT10-VIRTUAL"}
///   {"id":N,"cmd":"deviceInfo"}
///   {"id":N,"cmd":"setExposure","exposureMs":8.3}
///   {"id":N,"cmd":"setHwAverage","frames":5}
///   {"id":N,"cmd":"setAmplitudeCorrection","enabled":true}
///   {"id":N,"cmd":"updateDark","delayMs":40}
///   {"id":N,"cmd":"resetDark"}
///   {"id":N,"cmd":"updateBackground","delayMs":40}
///   {"id":N,"cmd":"resetBackground"}
///   {"id":N,"cmd":"acquire","timeoutMs":60000}
///   {"id":N,"cmd":"dispose"}
///   {"id":N,"cmd":"exit"}
/// Responses on stdout, one JSON object per line:
///   {"id":N,"ok":true,...} | {"id":N,"ok":false,"error":"..."}
/// Double arrays are encoded as base64 of the little-endian doubles.
/// </summary>
internal static class Program
{
    private static int Main()
    {
        var stdin = new StreamReader(Console.OpenStandardInput(), Encoding.UTF8);
        using var stdout = new StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false))
        {
            AutoFlush = true,
        };

        string? line;
        while ((line = stdin.ReadLine()) is not null)
        {
            if (string.IsNullOrWhiteSpace(line))
            {
                continue;
            }

            var response = Handle(line);
            stdout.WriteLine(JsonSerializer.Serialize(response, Json.Options));
            if (response.TryGetBool("exitRequested"))
            {
                break;
            }
        }
        return 0;
    }

    private static Dictionary<string, object?> Handle(string line)
    {
        long id = 0;
        try
        {
            using var doc = JsonDocument.Parse(line);
            var root = doc.RootElement;
            id = root.TryGetProperty("id", out var idEl) ? idEl.GetInt64() : 0;
            string cmd = root.TryGetProperty("cmd", out var cmdEl) ? cmdEl.GetString() ?? "" : "";

            Dictionary<string, object?> body = cmd switch
            {
                "init" => Json.Init(root),
                "discover" => Json.Discover(),
                "connect" => Json.Connect(root),
                "deviceInfo" => Json.DeviceInfo(),
                "setExposure" => Json.SetExposure(root),
                "setHwAverage" => Json.SetHwAverage(root),
                "setAmplitudeCorrection" => Json.SetAmplitudeCorrection(root),
                "updateDark" => Json.UpdateDark(root),
                "resetDark" => Json.ResetDark(root),
                "updateBackground" => Json.UpdateBackground(root),
                "resetBackground" => Json.ResetBackground(root),
                "acquire" => Json.Acquire(root),
                "dispose" => Json.Dispose(),
                "exit" => new Dictionary<string, object?> { ["exitRequested"] = true },
                _ => throw new ArgumentException($"Unknown command '{cmd}'."),
            };

            var response = new Dictionary<string, object?>
            {
                ["id"] = id,
                ["ok"] = true,
                ["cmd"] = cmd,
            };
            foreach (var kv in body)
            {
                response[kv.Key] = kv.Value;
            }
            return response;
        }
        catch (Exception e)
        {
            return new Dictionary<string, object?>
            {
                ["id"] = id,
                ["ok"] = false,
                ["error"] = $"{e.GetType().Name}: {e.Message}",
            };
        }
    }
}

internal static class Json
{
    public static readonly JsonSerializerOptions Options = new()
    {
        WriteIndented = false,
    };

    public static bool TryGetBool(this Dictionary<string, object?> d, string key)
        => d.TryGetValue(key, out var v) && v is bool b && b;

    private static Dictionary<string, object?> NoBody() => new();

    public static Dictionary<string, object?> Init(JsonElement root)
    {
        int logLevel = root.TryGetProperty("logLevel", out var l) ? l.GetInt32() : 2;
        bool withVirtual = root.TryGetProperty("virtual", out var v) && v.ValueKind == JsonValueKind.True;
        Shim.Init(logLevel, withVirtual);
        return NoBody();
    }

    public static Dictionary<string, object?> Discover()
        => new() { ["devices"] = Shim.Discover() };

    public static Dictionary<string, object?> Connect(JsonElement root)
    {
        string deviceId = root.GetProperty("deviceId").GetString() ?? "";
        Shim.Connect(deviceId);
        return NoBody();
    }

    public static Dictionary<string, object?> DeviceInfo()
    {
        var info = Shim.DeviceInfo();
        return new Dictionary<string, object?>
        {
            ["firmware"] = info.Firmware,
            ["electronicsId"] = info.ElectronicsId,
            ["resolutionAdc"] = info.ResolutionAdc,
            ["clientLimitExposureMs"] = info.ClientLimitExposureMs,
            ["hardwareStartedUnixMs"] = info.HardwareStartedUnixMs,
        };
    }

    public static Dictionary<string, object?> SetExposure(JsonElement root)
    {
        Shim.SetExposure(root.GetProperty("exposureMs").GetSingle());
        return NoBody();
    }

    public static Dictionary<string, object?> SetHwAverage(JsonElement root)
    {
        Shim.SetHwAverage(root.GetProperty("frames").GetInt32());
        return NoBody();
    }

    public static Dictionary<string, object?> SetAmplitudeCorrection(JsonElement root)
    {
        Shim.SetAmplitudeCorrection(
            root.TryGetProperty("enabled", out var e) && e.ValueKind == JsonValueKind.True);
        return NoBody();
    }

    public static Dictionary<string, object?> ResetDark(JsonElement root)
    {
      Shim.ResetDark();
      return NoBody();
    }

    public static Dictionary<string, object?> UpdateDark(JsonElement root)
    {
        Shim.UpdateDark(root.TryGetProperty("delayMs", out var d) ? d.GetInt32() : 40);
        return NoBody();
    }

    public static Dictionary<string, object?> ResetBackground(JsonElement root)
    {
        Shim.ResetBackground();
        return NoBody();
    }

    public static Dictionary<string, object?> UpdateBackground(JsonElement root)
    {
        Shim.UpdateBackground(root.TryGetProperty("delayMs", out var d) ? d.GetInt32() : 40);
        return NoBody();
    }

    public static Dictionary<string, object?> Acquire(JsonElement root)
    {
        int timeoutMs = root.TryGetProperty("timeoutMs", out var t) ? t.GetInt32() : 120_000;
        var s = Shim.Acquire(timeoutMs);
        return new Dictionary<string, object?>
        {
            ["spectrum"] = new Dictionary<string, object?>
            {
                ["acquiredUnixMs"] = s.AcquiredUnixMs,
                ["tick"] = s.Tick,
                ["exposureMs"] = s.ExposureMs,
                ["hwAverage"] = s.HwAverage,
                ["triggered"] = s.Triggered,
                ["amplitudeCorrected"] = s.AmplitudeCorrected,
                ["wavelength"] = Base64(s.WavelengthNm),
                ["intensity"] = Base64(s.IntensityCounts),
            },
        };
    }

    public static Dictionary<string, object?> Dispose()
    {
        Shim.Dispose();
        return NoBody();
    }

    private static string Base64(double[] values)
    {
        if (values.Length == 0)
        {
            return "";
        }
        var bytes = new byte[values.Length * sizeof(double)];
        Buffer.BlockCopy(values, 0, bytes, 0, bytes.Length);
        return Convert.ToBase64String(bytes);
    }
}
