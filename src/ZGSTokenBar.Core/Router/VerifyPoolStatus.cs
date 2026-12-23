using System.Text.Json;

namespace ZGSTokenBar.Plugin.Router;

/// <summary>One interpretation for the native board, plugin and CLI, including older monitors.</summary>
public sealed record VerifyPoolStatus(
    int Running, int BlockedSlots, int GateWaiting, int CleanupWaiting,
    int Limit, int TestLimit, string Pressure, double? CpuPercent, int? AvailableMb)
{
    public static VerifyPoolStatus Read(JsonElement root) => Read(root, DateTimeOffset.UtcNow);

    public static VerifyPoolStatus Read(JsonElement root, DateTimeOffset now)
    {
        var counts = RouterJson.Field(root, "counts");
        var policy = RouterJson.Field(root, "admission");
        var stamp = RouterJson.Number(policy, "sampledAt");
        var age = now.ToUnixTimeSeconds() - stamp;
        var limit = RouterJson.Integer(policy, "limit");
        var tests = RouterJson.Integer(policy, "testLimit");
        var current = age is >= -5 and <= 90 && limit is >= 1 and <= 4 && tests >= 1 && tests <= limit
            && RouterJson.Integer(policy, "pid") > 0
            && RouterJson.Integer(policy, "pid") == RouterJson.Integer(root, "daemonPid");
        return new(
            RouterJson.Number(counts, "running") is { } r ? (int)r : RouterJson.Integer(counts, "active"),
            RouterJson.Number(counts, "blockedSlots") is { } b ? (int)b : RouterJson.Integer(counts, "blocked"),
            RouterJson.Integer(counts, "gateWaiting"), RouterJson.Integer(counts, "cleanupWaiting"),
            current ? limit : 0, current ? tests : 0, current ? RouterJson.Text(policy, "pressure") : "",
            current ? RouterJson.Number(policy, "cpuPercent") : null,
            current && RouterJson.Number(policy, "availableMb") is { } mb ? (int)mb : null);
    }

    public string PressureLabel => Pressure switch
    {
        "cpu" => "CPU 繁忙",
        "memory" => "内存紧张",
        "warming" => "采样中",
        "unavailable" => "负载未知",
        "recovering" => "逐步恢复",
        "normal" => "负载正常",
        _ => "未报告",
    };
}
