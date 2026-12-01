using System;
using System.Linq;
using System.Threading;
using Microsoft.Extensions.Logging;
using Thorlabs.ManagedDevice.CompactSpectrographDriver;
using Thorlabs.ManagedDevice.CompactSpectrographDriver.Dataset;
using Thorlabs.ManagedDevice.CompactSpectrographDriver.Workflow;

namespace ThorCctShim;

/// <summary>A single acquired spectrum.</summary>
public sealed record SpectrumRecord(
    long AcquiredUnixMs,
    ulong Tick,
    float ExposureMs,
    int HwAverage,
    bool Triggered,
    bool AmplitudeCorrected,
    double[] WavelengthNm,
    double[] IntensityCounts);

/// <summary>Static properties of a connected spectrometer.</summary>
public sealed record DeviceInfoRecord(
    string Firmware,
    string ElectronicsId,
    int ResolutionAdc,
    float ClientLimitExposureMs,
    long HardwareStartedUnixMs);

/// <summary>
/// Command layer over the Thorlabs Compact Spectrometer SDK (CctSdk).
/// Holds the SDK session state (logger, startup helper, connected driver)
/// for a single host process. Methods throw on failure.
/// </summary>
public static class Shim
{
    private const int DefaultTimeoutMs = 120_000;

    private static ILoggerFactory? _loggerFactory;
    private static ILogger? _logger;
    private static StartupHelperCompactSpectrometer? _startup;
    private static ICompactSpectrographDriver? _driver;
    private static string[] _devices = Array.Empty<string>();

    // ------------------------------------------------------------------
    // Lifecycle
    // ------------------------------------------------------------------

    public static void Init(int logLevel, bool withVirtual)
    {
        if (_startup is not null)
        {
            return;
        }

        _loggerFactory = LoggerFactory.Create(builder => builder
            .SetMinimumLevel((LogLevel)logLevel)
            .AddConsole(options => options.LogToStandardErrorThreshold = LogLevel.Trace)
            .AddSimpleConsole(options => options.SingleLine = true));
        _logger = _loggerFactory.CreateLogger("ThorCctShim");
        _startup = new StartupHelperCompactSpectrometer(_logger) { WithVirtual = withVirtual };
    }

    public static string[] Discover()
    {
        var startup = RequireStartup();
        _devices = startup.GetKnownDevicesAsync(CancellationToken.None)
            .GetAwaiter()
            .GetResult()
            .ToArray();
        return _devices;
    }

    public static void Connect(string deviceId)
    {
        var startup = RequireStartup();
        _driver = startup.GetCompactSpectrographById(deviceId)
            ?? throw new InvalidOperationException($"Cannot connect to Compact Spectrometer '{deviceId}'.");
    }

    public static DeviceInfoRecord DeviceInfo()
    {
        var driver = RequireDriver();
        return new DeviceInfoRecord(
            Firmware: driver.FirmwareVersion ?? string.Empty,
            ElectronicsId: driver.ElectronicsId ?? string.Empty,
            ResolutionAdc: driver.ResolutionAdc,
            ClientLimitExposureMs: driver.ClientLimitExposure,
            HardwareStartedUnixMs: (long)DateTime.SpecifyKind(driver.HardwareStarted, DateTimeKind.Utc)
                .Subtract(DateTime.UnixEpoch).TotalMilliseconds);
    }

    public static void Dispose()
    {
        if (_driver is IDisposable disposable)
        {
            disposable.Dispose();
        }
        _driver = null;

        _startup?.Dispose();
        _startup = null;

        _loggerFactory?.Dispose();
        _loggerFactory = null;
        _logger = null;
        _devices = Array.Empty<string>();
    }

    // ------------------------------------------------------------------
    // Device configuration
    // ------------------------------------------------------------------

    public static void SetExposure(float exposureMs)
    {
        var driver = RequireDriver();
        if (!driver.SetManualExposureAsync(exposureMs, CancellationToken.None).GetAwaiter().GetResult())
        {
            throw new InvalidOperationException(
                $"Cannot set sensor exposure to '{exposureMs}' ms - spectrometer state '{driver.ManualExposure}' ms.");
        }
    }

    public static void SetHwAverage(int frames)
    {
        var driver = RequireDriver();
        if (!driver.SetHwAverageAsync(frames, CancellationToken.None).GetAwaiter().GetResult())
        {
            throw new InvalidOperationException(
                $"Cannot set hardware averaging to '{frames}' frames - spectrometer state '{driver.HwAverage}' frames.");
        }
    }

    /// <summary>Applies (or disables) amplitude correction on measured spectra.</summary>
    public static void SetAmplitudeCorrection(bool enabled)
    {
        var driver = RequireDriver();
        driver.UseAmplitudeCorrection = enabled;
        if (driver.UseAmplitudeCorrection != enabled)
        {
            throw new InvalidOperationException(
                $"Cannot set amplitude correction to '{enabled}' - spectrometer state '{driver.UseAmplitudeCorrection}'.");
        }
    }
    
    /// <summary>
    /// Drops a dark frame stored in memory.
    /// </summary>
    public static void ResetDark() {
      var driver = RequireDriver();
      driver.UpdateDarkSpectrumAsync(drop: true, CancellationToken.None).GetAwaiter().GetResult();
    }

    /// <summary>
    /// Drops the background spectrum stored in memory.
    /// </summary>
    public static void ResetBackground() {
      var driver = RequireDriver();
      driver.UpdateBackgroundSpectrumAsync(drop: true, CancellationToken.None).GetAwaiter().GetResult();
    }

    /// <summary>
    /// Closes the shutter, updates the dark spectrum and opens the shutter again.
    /// <paramref name="shutterDelayMs"/> is the mechanical shutter travel time.
    /// </summary>
    public static void UpdateDark(int shutterDelayMs)
    {
        var driver = RequireDriver();
        bool shutter = driver.SetShutterAsync(open: false, CancellationToken.None).GetAwaiter().GetResult();
        Thread.Sleep(shutterDelayMs);

        if (!driver.UpdateDarkSpectrumAsync(drop: false, CancellationToken.None).GetAwaiter().GetResult())
        {
            throw new InvalidOperationException("Cannot update dark spectrum.");
        }

        shutter &= driver.SetShutterAsync(open: true, CancellationToken.None).GetAwaiter().GetResult();
        Thread.Sleep(shutterDelayMs);

        if (!shutter)
        {
            throw new InvalidOperationException("Wrong operation of the shutter.");
        }
    }

    /// <summary>
    /// Opens the shutter, captures a background spectrum (ambient light, with
    /// the dark spectrum already subtracted) and keeps the shutter open.
    /// The background is subtracted from subsequent measurement spectra.
    /// Not supported by the virtual spectrometer.
    /// <paramref name="shutterDelayMs"/> is the mechanical shutter travel time.
    /// </summary>
    public static void UpdateBackground(int shutterDelayMs)
    {
        var driver = RequireDriver();
        bool shutter = driver.SetShutterAsync(open: true, CancellationToken.None).GetAwaiter().GetResult();
        Thread.Sleep(shutterDelayMs);

        if (!driver.UpdateBackgroundSpectrumAsync(drop: false, CancellationToken.None).GetAwaiter().GetResult())
        {
            throw new InvalidOperationException("Cannot update background spectrum.");
        }

        if (!shutter)
        {
            throw new InvalidOperationException("Wrong operation of the shutter.");
        }
    }

    // ------------------------------------------------------------------
    // Acquisition
    // ------------------------------------------------------------------

    public static SpectrumRecord Acquire(int timeoutMs)
    {
        var driver = RequireDriver();
        using var cts = new CancellationTokenSource(
            timeoutMs > 0 ? TimeSpan.FromMilliseconds(timeoutMs) : TimeSpan.FromMilliseconds(DefaultTimeoutMs));
        ISpectrumXY? spectrum = driver.AcquireSingleSpectrumAsync(cts.Token).GetAwaiter().GetResult()
            ?? throw new InvalidOperationException("Acquisition did not return a spectrum.");

        double[] wavelength = spectrum.Wavelength ?? Array.Empty<double>();
        double[] intensity = spectrum.Intensity ?? Array.Empty<double>();
        int len = Math.Min(wavelength.Length, intensity.Length);

        return new SpectrumRecord(
            AcquiredUnixMs: (long)DateTime.SpecifyKind(spectrum.Acquired, DateTimeKind.Utc)
                .Subtract(DateTime.UnixEpoch).TotalMilliseconds,
            Tick: spectrum.Tick,
            ExposureMs: spectrum.SensorExposureMs,
            HwAverage: spectrum.HardwareAverage,
            Triggered: spectrum.InputHardwareTrigger,
            AmplitudeCorrected: spectrum.AmplitudeCorrected,
            WavelengthNm: wavelength.AsSpan(0, len).ToArray(),
            IntensityCounts: intensity.AsSpan(0, len).ToArray());
    }

    private static StartupHelperCompactSpectrometer RequireStartup()
        => _startup ?? throw new InvalidOperationException("SDK not initialized (init missing).");

    private static ICompactSpectrographDriver RequireDriver()
        => _driver ?? throw new InvalidOperationException("No spectrometer connected (connect missing).");
}
