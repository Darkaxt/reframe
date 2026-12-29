using System.Globalization;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

// Pure data model, wire parsing and layout for the Overview's "Quota use" card (docs/quota-usage-spec.md, U11-U16).
// Kept free of WPF types so every requirement can be tested without a window.

public enum QuotaRange { Hours24, Days7, WeekWindow }

public enum QuotaGrouping { Thread, Model }

public sealed record QuotaUsageWindow(long Start, long Reset, double Used, long At)
{
    public static QuotaUsageWindow? Parse(JsonNode? n) => n is null ? null : new(
        QuotaJson.Long(n["start"]), QuotaJson.Long(n["reset"]), QuotaJson.Double(n["used"]), QuotaJson.Long(n["at"]));
}

public sealed record QuotaThreadInfo(string Key, string? Name, string? SessionId, bool Gone)
{
    public static QuotaThreadInfo Parse(string key, JsonNode? n) => new(
        key, (string?)n?["name"], (string?)n?["sessionId"], (bool?)n?["gone"] ?? false);
}

public sealed record QuotaCellRaw(long Hour, long? Since, string Thread, string Model, long Requests, long Input,
    long Cached, long Written, long Output, double Units, double? Percent)
{
    public long SliceStart => Since ?? Hour;

    public static QuotaCellRaw Parse(JsonNode n) => new(
        QuotaJson.Long(n["hour"]), QuotaJson.OptLong(n["since"]), (string?)n["thread"] ?? "", (string?)n["model"] ?? "",
        QuotaJson.Long(n["requests"]), QuotaJson.Long(n["input"]), QuotaJson.Long(n["cached"]),
        QuotaJson.Long(n["written"]), QuotaJson.Long(n["output"]), QuotaJson.Double(n["units"]), QuotaJson.OptDouble(n["percent"]));
}

public sealed record QuotaProviderUsage(string Id, QuotaUsageWindow? Window, IReadOnlyList<long> Resets,
    IReadOnlyList<string> UnknownModels, IReadOnlyDictionary<string, QuotaThreadInfo> Threads,
    IReadOnlyList<QuotaCellRaw> Cells)
{
    public static QuotaProviderUsage Parse(JsonNode n)
    {
        var threads = new Dictionary<string, QuotaThreadInfo>(StringComparer.Ordinal);
        if (n["threads"] is JsonObject obj)
            foreach (var p in obj)
                threads[p.Key] = QuotaThreadInfo.Parse(p.Key, p.Value);
        var resets = (n["resets"]?.AsArray() ?? []).Select(QuotaJson.Long).Where(v => v > 0).ToList();
        var unknown = (n["unknownModels"]?.AsArray() ?? []).Select(v => (string?)v).Where(s => !string.IsNullOrEmpty(s)).Select(s => s!).ToList();
        var cells = (n["cells"]?.AsArray() ?? []).Where(c => c is not null).Select(c => QuotaCellRaw.Parse(c!)).ToList();
        return new((string?)n["id"] ?? "", QuotaUsageWindow.Parse(n["window"]), resets, unknown, threads, cells);
    }
}

public sealed record QuotaUsageData(long From, long To, bool Filling, long UpdatedAt, IReadOnlyList<string> Missing,
    IReadOnlyList<QuotaProviderUsage> Providers)
{
    public static readonly QuotaUsageData Empty = new(0, 0, false, 0, [], []);

    public static QuotaUsageData Parse(JsonNode? n)
    {
        if (n is null) return Empty;
        var missing = (n["missing"]?.AsArray() ?? []).Select(v => (string?)v).Where(s => !string.IsNullOrEmpty(s)).Select(s => s!).ToList();
        var providers = (n["providers"]?.AsArray() ?? []).Where(p => p is not null).Select(p => QuotaProviderUsage.Parse(p!)).ToList();
        return new(QuotaJson.Long(n["from"]), QuotaJson.Long(n["to"]), (bool?)n["filling"] ?? false, QuotaJson.Long(n["updatedAt"]), missing, providers);
    }
}

static class QuotaJson
{
    public static long Long(JsonNode? n) => OptLong(n) ?? 0;

    public static long? OptLong(JsonNode? n) => n is JsonValue v
        ? (v.TryGetValue<long>(out var l) ? l : v.TryGetValue<int>(out var i) ? i : v.TryGetValue<double>(out var d) ? (long)d : null)
        : null;

    public static double Double(JsonNode? n) => OptDouble(n) ?? 0;

    public static double? OptDouble(JsonNode? n) => n is JsonValue v
        ? (v.TryGetValue<double>(out var d) ? d : v.TryGetValue<long>(out var l) ? l : v.TryGetValue<int>(out var i) ? i : null)
        : null;
}

public sealed record QuotaColumn(long HourUnix, DateTimeOffset LocalTime, string HourLabel, string? DayLabel,
    bool HasReset, long? ResetUnix, string? ResetLocalTime);

public sealed record QuotaCell(long Requests, long Input, long Cached, long Written, long Output, double Units,
    double? Percent, bool IsPartial, int Level)
{
    public static readonly QuotaCell Empty = new(0, 0, 0, 0, 0, 0, null, false, 0);
    public long TotalTokens => Input + Cached + Written + Output;
}

public sealed record QuotaRow(string Key, string Name, bool IsAll, bool IsOther, string? SessionId, bool Gone,
    IReadOnlyList<string> Models, int ThreadCount, IReadOnlyList<QuotaCell> Cells, long TotalRequests,
    long TotalTokens, double TotalUnits, double? TotalPercent, bool IsPartial, double ShareOfTotal, string QuotaLabel,
    string ShareLabel, string AccessibleName);

public sealed record QuotaTable(string ProviderId, QuotaRange Range, QuotaGrouping Grouping, bool HasReading,
    bool Filling, bool MissingWsl, IReadOnlyList<string> UnknownModels, IReadOnlyList<QuotaColumn> Columns,
    IReadOnlyList<QuotaRow> Rows, string? EmptyMessage, string Note);

public static class QuotaUse
{
    static readonly CultureInfo En = CultureInfo.GetCultureInfo("en-US");
    public const int MaxNamedRows = 10;

    public static readonly (string Id, string Label)[] Providers =
    [
        ("openai", "ChatGPT"),
        ("claude", "Claude"),
        ("gemini", "Gemini"),
    ];

    public static string ProviderName(string id) => id switch
    {
        "openai" => "ChatGPT",
        "claude" => "Claude",
        "gemini" => "Gemini",
        _ => id,
    };

    public static int RequestHours(QuotaRange range) => range switch
    {
        QuotaRange.Hours24 => 24,
        QuotaRange.Days7 => 168,
        QuotaRange.WeekWindow => 169,
        _ => 24,
    };

    /// <summary>Formats a percentage: "under 1%" for (0, 1), whole numbers above, "0%" for 0.</summary>
    public static string FormatPercent(double percent)
    {
        if (percent <= 0) return "0%";
        if (percent < 1.0) return "under 1%";
        return $"{Math.Round(percent).ToString("0", En)}%";
    }

    /// <summary>Lower bound for a partial percentage: null for 0 (show tokens instead), "&gt;0%" / "more than 0%"
    /// for (0, 1), and rounded down to a whole percent above.</summary>
    public static (string Short, string Long)? FormatPartialPercent(double percent)
    {
        if (percent <= 0) return null;
        if (percent < 1.0) return (">0%", "more than 0%");
        var whole = Math.Floor(percent).ToString("0", En);
        return ($"≥{whole}%", $"at least {whole}%");
    }

    public static string FormatTokens(long tokens) => tokens switch
    {
        >= 1_000_000_000 => $"{(tokens / 1_000_000_000.0).ToString("0.#", En)}B",
        >= 1_000_000 => $"{(tokens / 1_000_000.0).ToString("0.#", En)}M",
        >= 1_000 => $"{(tokens / 1_000.0).ToString("0.#", En)}k",
        _ => tokens.ToString("N0", En),
    };

    public static int Level(double value, double max) =>
        value <= 0 || max <= 0 ? 0 : Math.Clamp((int)Math.Ceiling(4.0 * value / max), 1, 4);

    static long FloorHour(long unixSeconds) => unixSeconds - ((unixSeconds % 3600 + 3600) % 3600);

    public static QuotaTable BuildTable(QuotaUsageData data, string providerId, QuotaRange range,
        QuotaGrouping grouping, TimeZoneInfo? timeZone = null)
    {
        var tz = timeZone ?? TimeZoneInfo.Local;
        var provider = data.Providers.FirstOrDefault(p => string.Equals(p.Id, providerId, StringComparison.OrdinalIgnoreCase));
        var missingWsl = data.Missing.Any(m => string.Equals(m, "wsl", StringComparison.OrdinalIgnoreCase));
        var unknownModels = provider?.UnknownModels ?? [];

        var hasWindowStart = range == QuotaRange.WeekWindow && provider?.Window is { Start: > 0 };
        var maxColumns = hasWindowStart ? 169 : 168;
        var from = data.From > 0 ? FloorHour(data.From) : 0;
        var to = data.To > from ? data.To : from + RequestHours(range) * 3600L;
        long? minSliceStart = null;
        if (hasWindowStart && provider?.Window is { } window)
        {
            from = Math.Max(from, FloorHour(window.Start));
            minSliceStart = window.Start;
        }

        var columns = BuildColumns(from, to, provider?.Resets ?? [], tz, maxColumns);
        var colIndex = new Dictionary<long, int>(columns.Count);
        for (var i = 0; i < columns.Count; i++) colIndex[columns[i].HourUnix] = i;

        var rows = BuildRows(provider, columns.Count, colIndex, minSliceStart, grouping);
        // Availability of percentages depends on the cells in range, not on whether a current window exists (#887).
        var hasAnyPercent = rows.Any(r => r.TotalPercent is not null);
        var emptyMessage = rows.Count == 0
            ? (data.Filling ? "Reading transcripts in the background…" : $"No usage recorded for {ProviderName(providerId)} in this range.")
            : null;
        var resetsAfterFirst = columns.Skip(1).Count(c => c.HasReset);
        var (partialBefore, hasAnyMissing) = CoverageStatus(provider, colIndex, minSliceStart, tz);
        var weekStartUnknown = range == QuotaRange.WeekWindow && provider?.Window is null;
        var note = BuildNote(hasAnyPercent, hasAnyMissing, partialBefore, resetsAfterFirst, weekStartUnknown, missingWsl, unknownModels);
        return new QuotaTable(providerId, range, grouping, hasAnyPercent, data.Filling, missingWsl, unknownModels,
            columns, rows, emptyMessage, note);
    }

    static (string? PartialBefore, bool HasAnyMissing) CoverageStatus(QuotaProviderUsage? provider,
        Dictionary<long, int> colIndex, long? minSliceStart, TimeZoneInfo tz)
    {
        if (provider is null) return (null, false);
        long? firstWithPercent = null;
        var hasAnyMissing = false;
        var hasMissingBeforeFirst = false;
        foreach (var c in provider.Cells)
        {
            if (minSliceStart is { } min && c.SliceStart < min) continue;
            var h = FloorHour(c.Hour);
            if (!colIndex.ContainsKey(h)) continue;
            if (c.Percent is not null)
                firstWithPercent = firstWithPercent is { } cur ? Math.Min(cur, h) : h;
            else if (c.Units > 0)
                hasAnyMissing = true;
        }
        if (firstWithPercent is { } first && hasAnyMissing)
        {
            foreach (var c in provider.Cells)
            {
                if (minSliceStart is { } min && c.SliceStart < min) continue;
                var h = FloorHour(c.Hour);
                if (!colIndex.ContainsKey(h)) continue;
                if (c.Percent is null && c.Units > 0 && h < first) { hasMissingBeforeFirst = true; break; }
            }
        }
        var beforeText = hasMissingBeforeFirst && firstWithPercent is { } f
            ? TimeZoneInfo.ConvertTime(DateTimeOffset.FromUnixTimeSeconds(f), tz).ToString("MMM d, HH:mm", En)
            : null;
        return (beforeText, hasAnyMissing);
    }

    static List<QuotaColumn> BuildColumns(long from, long to, IReadOnlyList<long> resets, TimeZoneInfo tz, int maxColumns)
    {
        var columns = new List<QuotaColumn>();
        if (from <= 0 || to <= from) return columns;
        // Keep the newest maxColumns hours when rounding `from` down produces an extra column.
        var totalHours = (to - from + 3599) / 3600;
        if (totalHours > maxColumns) from += (totalHours - maxColumns) * 3600;
        DateOnly? prevDay = null;
        for (var h = from; h < to; h += 3600)
        {
            var local = TimeZoneInfo.ConvertTime(DateTimeOffset.FromUnixTimeSeconds(h), tz);
            var day = DateOnly.FromDateTime(local.DateTime);
            string? dayLabel = prevDay is null || day != prevDay ? local.ToString("MMM d", En) : null;
            prevDay = day;
            long? reset = null;
            foreach (var r in resets)
                if (r >= h && r < h + 3600) { reset = r; break; }
            var resetTime = reset is { } ru
                ? TimeZoneInfo.ConvertTime(DateTimeOffset.FromUnixTimeSeconds(ru), tz).ToString("HH:mm", En)
                : null;
            columns.Add(new QuotaColumn(h, local, local.ToString("HH", En), dayLabel, reset is not null, reset, resetTime));
        }
        return columns;
    }

    sealed class Bucket
    {
        public long Requests, Input, Cached, Written, Output;
        public double Units;
        public double? Percent;
        public bool HasMissingPercent;

        public bool IsPartial => Percent is not null && HasMissingPercent;

        public void Add(QuotaCellRaw c)
        {
            Requests += c.Requests;
            Input += c.Input;
            Cached += c.Cached;
            Written += c.Written;
            Output += c.Output;
            Units += c.Units;
            if (c.Percent is { } p) Percent = (Percent ?? 0) + p;
            else if (c.Units > 0) HasMissingPercent = true;
        }

        public void Add(Bucket b)
        {
            Requests += b.Requests;
            Input += b.Input;
            Cached += b.Cached;
            Written += b.Written;
            Output += b.Output;
            Units += b.Units;
            if (b.Percent is { } p) Percent = (Percent ?? 0) + p;
            if (b.HasMissingPercent) HasMissingPercent = true;
        }

        public double Intensity() => Units;
    }

    sealed class GroupAcc(string key, string name, string? sessionId, bool gone, int colCount)
    {
        public string Key { get; } = key;
        public string Name { get; } = name;
        public string? SessionId { get; } = sessionId;
        public bool Gone { get; } = gone;
        public Bucket[] Buckets { get; } = Enumerable.Range(0, colCount).Select(_ => new Bucket()).ToArray();
        public Bucket Total { get; } = new();
        public Dictionary<string, double> ModelUnits { get; } = new(StringComparer.Ordinal);
        public HashSet<string> ThreadKeys { get; } = new(StringComparer.Ordinal);

        public void Add(int col, QuotaCellRaw c)
        {
            Buckets[col].Add(c);
            Total.Add(c);
            if (!string.IsNullOrWhiteSpace(c.Model))
                ModelUnits[c.Model] = ModelUnits.GetValueOrDefault(c.Model) + c.Units;
            if (!string.IsNullOrEmpty(c.Thread))
                ThreadKeys.Add(c.Thread);
        }

        public void Merge(GroupAcc other)
        {
            for (var i = 0; i < Buckets.Length; i++) Buckets[i].Add(other.Buckets[i]);
            Total.Add(other.Total);
            foreach (var p in other.ModelUnits)
                ModelUnits[p.Key] = ModelUnits.GetValueOrDefault(p.Key) + p.Value;
            foreach (var t in other.ThreadKeys) ThreadKeys.Add(t);
        }
    }

    static List<QuotaRow> BuildRows(QuotaProviderUsage? provider, int colCount, Dictionary<long, int> colIndex,
        long? minSliceStart, QuotaGrouping grouping)
    {
        if (provider is null || colCount == 0) return [];
        var groups = new Dictionary<string, GroupAcc>(StringComparer.Ordinal);
        foreach (var cell in provider.Cells)
        {
            if (minSliceStart is { } min && cell.SliceStart < min) continue;
            if (!colIndex.TryGetValue(FloorHour(cell.Hour), out var col)) continue;
            var key = grouping == QuotaGrouping.Thread ? cell.Thread : cell.Model;
            if (!groups.TryGetValue(key, out var acc))
            {
                if (grouping == QuotaGrouping.Thread)
                {
                    provider.Threads.TryGetValue(key, out var info);
                    var name = string.IsNullOrWhiteSpace(info?.Name) ? "Untitled thread" : info!.Name!;
                    acc = new GroupAcc(key, name, info?.SessionId, info?.Gone ?? false, colCount);
                }
                else
                {
                    var name = string.IsNullOrWhiteSpace(key) ? "Unknown model" : key;
                    acc = new GroupAcc(key, name, null, false, colCount);
                }
                groups[key] = acc;
            }
            acc.Add(col, cell);
        }
        if (groups.Count == 0) return [];

        var ordered = groups.Values
            .OrderByDescending(g => g.Total.Units)
            .ThenByDescending(g => g.Total.Percent ?? 0)
            .ThenByDescending(g => g.Total.Requests)
            .ThenBy(g => g.Name, StringComparer.Ordinal)
            .ToList();

        var display = ordered.Take(MaxNamedRows).ToList();
        if (ordered.Count > MaxNamedRows)
        {
            var other = new GroupAcc("__other__", "Other", null, false, colCount);
            foreach (var g in ordered.Skip(MaxNamedRows)) other.Merge(g);
            display.Add(other);
        }

        var all = new GroupAcc("__all__", "All", null, false, colCount);
        foreach (var g in ordered) all.Merge(g);

        // One scale for the whole grid, "All" included (#901): the same units have the same shade.
        var gridMax = all.Buckets.Select(b => b.Intensity()).DefaultIfEmpty(0).Max();
        var allUnits = all.Total.Units;

        var rows = new List<QuotaRow>(display.Count + 1)
        {
            ToRow(all, isAll: true, isOther: false, gridMax, allUnits),
        };
        foreach (var g in display)
            rows.Add(ToRow(g, isAll: false, isOther: g.Key == "__other__", gridMax, allUnits));
        return rows;
    }

    static QuotaRow ToRow(GroupAcc g, bool isAll, bool isOther, double max, double allUnits)
    {
        var cells = new List<QuotaCell>(g.Buckets.Length);
        foreach (var b in g.Buckets)
        {
            var val = b.Intensity();
            cells.Add(new QuotaCell(b.Requests, b.Input, b.Cached, b.Written, b.Output, b.Units,
                b.Percent, b.IsPartial, Level(val, max)));
        }
        var totalTokens = g.Total.Input + g.Total.Cached + g.Total.Written + g.Total.Output;
        var totalPercent = g.Total.Percent;
        var isPartial = g.Total.IsPartial;
        var share = allUnits > 0 ? 100.0 * g.Total.Units / allUnits : 0;
        var quotaLabel = totalPercent is { } p
            ? (isPartial ? (FormatPartialPercent(p)?.Short ?? FormatTokens(totalTokens)) : FormatPercent(p))
            : FormatTokens(totalTokens);
        var shareLabel = isAll ? "100%" : FormatPercent(share);
        var models = g.ModelUnits.OrderByDescending(p => p.Value).Select(p => p.Key).ToList();
        var accessible = BuildAccessibleRowName(g.Name, g.Gone, isAll, totalPercent, isPartial, totalTokens, share);
        return new QuotaRow(g.Key, g.Name, isAll, isOther, g.SessionId, g.Gone, models, g.ThreadKeys.Count,
            cells, g.Total.Requests, totalTokens, g.Total.Units, totalPercent, isPartial, share, quotaLabel, shareLabel, accessible);
    }

    static string BuildAccessibleRowName(string name, bool gone, bool isAll, double? totalPercent, bool isPartial, long totalTokens, double share)
    {
        var deleted = gone ? " (deleted)" : "";
        string quota;
        if (totalPercent is { } p)
        {
            if (isPartial)
                quota = FormatPartialPercent(p) is { } bound ? $"estimated {bound.Long} of weekly quota" : $"{FormatTokens(totalTokens)} tokens";
            else
                quota = $"estimated {FormatPercent(p)} of weekly quota";
        }
        else
            quota = $"{FormatTokens(totalTokens)} tokens";
        return isAll ? $"{name}: {quota}" : $"{name}{deleted}: {quota}, {FormatPercent(share)} of total";
    }

    static string BuildNote(bool hasAnyPercent, bool hasAnyMissing, string? partialBefore, int resetsAfterFirst,
        bool weekStartUnknown, bool missingWsl, IReadOnlyList<string> unknownModels)
    {
        var parts = new List<string>();
        if (weekStartUnknown)
            parts.Add("This week's start is unknown — showing the last 7 days.");
        if (hasAnyPercent)
        {
            parts.Add("Percentages are estimates: use outside Reframe is spread over the threads.");
            if (partialBefore is not null)
                parts.Add($"No quota reading before {partialBefore}: those hours count in tokens only.");
            else if (hasAnyMissing)
                parts.Add("Some hours have no quota reading yet and count in tokens only.");
            if (resetsAfterFirst == 1)
                parts.Add("This range covers a reset: the percentages add up two weekly quotas.");
            else if (resetsAfterFirst > 1)
                parts.Add("This range covers resets: the percentages add up several weekly quotas.");
        }
        else
            parts.Add("No weekly quota reading yet — showing token activity without percentages.");
        if (missingWsl)
            parts.Add("WSL threads are not included.");
        if (unknownModels.Count > 0)
            parts.Add($"Unpriced models counted as top model: {string.Join(", ", unknownModels)}.");
        return string.Join(" ", parts);
    }

    /// <summary>Tooltip and screen-reader text for one cell (U13).</summary>
    public static string CellTooltip(QuotaTable table, QuotaRow row, int columnIndex)
    {
        if (columnIndex < 0 || columnIndex >= table.Columns.Count || columnIndex >= row.Cells.Count)
            return row.Name;
        var col = table.Columns[columnIndex];
        var cell = row.Cells[columnIndex];
        var end = col.LocalTime.AddHours(1);
        var when = $"{col.LocalTime.ToString("MMM d, HH:mm", En)}–{end.ToString("HH:mm", En)}";
        var title = row.Gone ? $"{row.Name} (deleted)" : row.Name;
        var lines = new List<string> { title, when };
        if (col.HasReset)
            lines.Add(col.ResetLocalTime is { } rt ? $"Quota reset at {rt}" : "Quota reset in this hour");
        if (cell.Requests == 0 && cell.TotalTokens == 0)
        {
            lines.Add("No activity");
            return string.Join("\n", lines);
        }
        if (cell.Percent is { } p)
        {
            if (cell.IsPartial)
                lines.Add(FormatPartialPercent(p) is { } bound ? $"Estimated {bound.Long} of weekly quota" : "No quota reading for this hour");
            else
                lines.Add($"Estimated {FormatPercent(p)} of weekly quota");
        }
        else
            lines.Add("No quota reading for this hour");
        var req = cell.Requests == 1 ? "1 request" : $"{cell.Requests.ToString("N0", En)} requests";
        lines.Add($"{req} · {FormatTokens(cell.Input)} new · {FormatTokens(cell.Cached)} cached · {FormatTokens(cell.Written)} written · {FormatTokens(cell.Output)} output");
        if (!row.IsAll && !row.IsOther)
        {
            if (table.Grouping == QuotaGrouping.Thread && row.Models.Count > 0)
                lines.Add((row.Models.Count == 1 ? "Model: " : "Models: ") + string.Join(", ", row.Models));
            else if (table.Grouping == QuotaGrouping.Model && row.ThreadCount > 0)
                lines.Add(row.ThreadCount == 1 ? "Used by 1 thread" : $"Used by {row.ThreadCount.ToString("N0", En)} threads");
        }
        return string.Join("\n", lines);
    }
}
