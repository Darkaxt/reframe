using System.Text.Json.Nodes;
using System.Windows;
using Reframe.Shell;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class QuotaUseTests
{
    static readonly TimeZoneInfo Utc = TimeZoneInfo.Utc;

    static JsonObject SampleUsage(bool withWindow = true, bool filling = false, int threadCount = 3, long? resetAt = null)
    {
        const long from = 1798416000; // 2026-12-28 00:00:00 UTC
        const long to = from + 24 * 3600;
        var threads = new JsonObject();
        var cells = new JsonArray();
        for (var i = 1; i <= threadCount; i++)
        {
            var key = $"t{i}";
            threads[key] = new JsonObject
            {
                ["name"] = i == 2 ? null : $"Thread {i}",
                ["sessionId"] = $"sess-{i}",
                ["gone"] = i == 3,
            };
            var units = (threadCount + 1 - i) * 10.0;
            cells.Add(new JsonObject
            {
                ["hour"] = from + 3600,
                ["thread"] = key,
                ["model"] = i % 2 == 0 ? "claude-sonnet-4-5" : "claude-opus-4-1",
                ["requests"] = i * 2,
                ["input"] = 1000 * i,
                ["cached"] = 5000 * i,
                ["written"] = 400 * i,
                ["output"] = 300 * i,
                ["units"] = units,
                ["percent"] = withWindow ? (i == threadCount ? 0.4 : units / 2.0) : null,
            });
        }
        var resets = new JsonArray();
        if (resetAt is { } r) resets.Add(r);
        return new JsonObject
        {
            ["from"] = from,
            ["to"] = to,
            ["filling"] = filling,
            ["updatedAt"] = to - 300,
            ["missing"] = new JsonArray("wsl"),
            ["providers"] = new JsonArray(new JsonObject
            {
                ["id"] = "claude",
                ["window"] = withWindow ? new JsonObject { ["start"] = from + 3600, ["reset"] = to + 144 * 3600, ["used"] = 45.0, ["at"] = to - 300 } : null,
                ["resets"] = resets,
                ["unknownModels"] = new JsonArray("claude-custom-x"),
                ["threads"] = threads,
                ["cells"] = cells,
            }),
        };
    }

    [Fact]
    public void U11_providers_and_week_window_slicing()
    {
        Assert.Equal("ChatGPT", QuotaUse.ProviderName("openai"));
        Assert.Equal("Claude", QuotaUse.ProviderName("claude"));
        Assert.Equal("Gemini", QuotaUse.ProviderName("gemini"));
        Assert.Equal(24, QuotaUse.RequestHours(QuotaRange.Hours24));
        Assert.Equal(168, QuotaUse.RequestHours(QuotaRange.Days7));
        Assert.Equal(169, QuotaUse.RequestHours(QuotaRange.WeekWindow));

        var data = QuotaUsageData.Parse(SampleUsage());
        var table = QuotaUse.BuildTable(data, "claude", QuotaRange.WeekWindow, QuotaGrouping.Thread, Utc);
        // window.start is from + 3600, so the first hour is sliced off (23 columns remain).
        Assert.Equal(23, table.Columns.Count);
        Assert.Equal(1798416000 + 3600, table.Columns[0].HourUnix);
    }

    [Fact]
    public void U12_top_ten_other_all_row_sorting_and_percent_formatting()
    {
        var data = QuotaUsageData.Parse(SampleUsage(threadCount: 12));
        var table = QuotaUse.BuildTable(data, "claude", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);

        // "All" + 10 named rows + "Other" = 12 rows.
        Assert.Equal(12, table.Rows.Count);
        Assert.True(table.Rows[0].IsAll);
        Assert.Equal("All", table.Rows[0].Name);
        Assert.Equal("Thread 1", table.Rows[1].Name);
        Assert.Equal("Untitled thread", table.Rows[2].Name);
        Assert.True(table.Rows[11].IsOther);
        Assert.Equal("Other", table.Rows[11].Name);
        Assert.Equal("under 1%", QuotaUse.FormatPercent(0.4));
        Assert.Equal("16%", QuotaUse.FormatPercent(15.6));
        Assert.Equal(0, table.Rows[1].Cells[0].Level);
        Assert.True(table.Rows[1].Cells[1].Level >= 1);
    }

    [Fact]
    public void U12_adds_two_cells_in_same_hour_across_reset()
    {
        var json = SampleUsage(threadCount: 1, resetAt: 1798416000 + 3600 + 1800);
        var cells = json["providers"]![0]!["cells"]!.AsArray();
        cells.Add(new JsonObject
        {
            ["hour"] = 1798416000 + 3600,
            ["thread"] = "t1",
            ["model"] = "claude-opus-4-1",
            ["requests"] = 5,
            ["input"] = 500,
            ["cached"] = 1000,
            ["written"] = 100,
            ["output"] = 200,
            ["units"] = 4.0,
            ["percent"] = 2.0,
        });
        var table = QuotaUse.BuildTable(QuotaUsageData.Parse(json), "claude", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        var cell = table.Rows[1].Cells[1];
        Assert.Equal(7, cell.Requests);
        Assert.Equal(1500, cell.Input);
        Assert.Equal(14.0, cell.Units);
        Assert.Equal(2.4, cell.Percent!.Value, 6);
    }

    [Fact]
    public void U13_U14_U15_tooltip_deleted_thread_model_threads_and_reset_marker()
    {
        var resetUnix = 1798416000 + 3600 + 900;
        var data = QuotaUsageData.Parse(SampleUsage(threadCount: 3, resetAt: resetUnix));

        var byThread = QuotaUse.BuildTable(data, "claude", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        Assert.True(byThread.Columns[1].HasReset);
        Assert.False(byThread.Columns[0].HasReset);

        var deletedRow = byThread.Rows.Single(r => r.Key == "t3");
        Assert.True(deletedRow.Gone);
        Assert.Contains("deleted", deletedRow.AccessibleName);
        var tip = QuotaUse.CellTooltip(byThread, deletedRow, 1);
        Assert.Contains("Thread 3 (deleted)", tip);
        Assert.Contains("01:00–02:00", tip);
        Assert.Contains("Quota reset at 01:15", tip);
        Assert.Contains("Estimated under 1% of weekly quota", tip);
        Assert.Contains("6 requests", tip);
        Assert.Contains("3k new", tip);
        Assert.Contains("15k cached", tip);
        Assert.Contains("1.2k written", tip);
        Assert.Contains("Model: claude-opus-4-1", tip);

        var byModel = QuotaUse.BuildTable(data, "claude", QuotaRange.Hours24, QuotaGrouping.Model, Utc);
        var opusRow = byModel.Rows.Single(r => r.Key == "claude-opus-4-1");
        Assert.Equal(2, opusRow.ThreadCount);
        var modelTip = QuotaUse.CellTooltip(byModel, opusRow, 1);
        Assert.Contains("Used by 2 threads", modelTip);
    }

    [Fact]
    public void U16_empty_filling_no_reading_wsl_and_unknown_models()
    {
        var noReading = QuotaUse.BuildTable(QuotaUsageData.Parse(SampleUsage(withWindow: false)), "claude", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        Assert.False(noReading.HasReading);
        Assert.Null(noReading.Rows[1].TotalPercent);
        Assert.DoesNotContain("tok", noReading.Rows[1].QuotaLabel);
        Assert.Contains("k", noReading.Rows[1].QuotaLabel);
        Assert.Contains("No weekly quota reading", noReading.Note);
        Assert.Contains("WSL threads are not included", noReading.Note);
        Assert.Contains("claude-custom-x", noReading.Note);

        var empty = QuotaUse.BuildTable(QuotaUsageData.Parse(SampleUsage(filling: false)), "gemini", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        Assert.Empty(empty.Rows);
        Assert.Contains("No usage recorded for Gemini", empty.EmptyMessage);

        var filling = QuotaUse.BuildTable(QuotaUsageData.Parse(SampleUsage(filling: true)), "gemini", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        Assert.Contains("Reading transcripts in the background", filling.EmptyMessage);
    }

    [Fact]
    public void BuildColumns_169_hours_drops_oldest_keeps_newest()
    {
        const long from = 1798416000;
        const long to = from + 169 * 3600L;
        var newestHour = to - 3600;
        var json = new JsonObject
        {
            ["from"] = from,
            ["to"] = to,
            ["filling"] = false,
            ["updatedAt"] = to,
            ["missing"] = new JsonArray(),
            ["providers"] = new JsonArray(new JsonObject
            {
                ["id"] = "claude",
                ["window"] = new JsonObject { ["start"] = from, ["reset"] = to, ["used"] = 10.0, ["at"] = to },
                ["resets"] = new JsonArray(),
                ["unknownModels"] = new JsonArray(),
                ["threads"] = new JsonObject { ["t1"] = new JsonObject { ["name"] = "Newest", ["sessionId"] = "s1", ["gone"] = false } },
                ["cells"] = new JsonArray(new JsonObject
                {
                    ["hour"] = newestHour, ["thread"] = "t1", ["model"] = "claude-opus-4-1",
                    ["requests"] = 3, ["input"] = 100, ["cached"] = 200, ["written"] = 50, ["output"] = 50,
                    ["units"] = 5.0, ["percent"] = 2.0,
                }),
            }),
        };
        var table = QuotaUse.BuildTable(QuotaUsageData.Parse(json), "claude", QuotaRange.Days7, QuotaGrouping.Thread, Utc);
        Assert.Equal(168, table.Columns.Count);
        Assert.Equal(from + 3600, table.Columns[0].HourUnix);
        Assert.Equal(newestHour, table.Columns[^1].HourUnix);
        Assert.Equal(3, table.Rows[1].Cells[^1].Requests);
    }

    [Fact]
    public void Reset_note_for_one_several_and_first_hour_only()
    {
        const long from = 1798416000;
        // Reset in the first hour only: no multi-quota note.
        var firstOnly = QuotaUse.BuildTable(QuotaUsageData.Parse(SampleUsage(resetAt: from + 600)), "claude", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        Assert.DoesNotContain("covers a reset", firstOnly.Note);
        Assert.DoesNotContain("covers resets", firstOnly.Note);

        // One reset after the first hour: two weekly quotas.
        var oneReset = QuotaUse.BuildTable(QuotaUsageData.Parse(SampleUsage(resetAt: from + 3600 + 600)), "claude", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        Assert.Contains("This range covers a reset: the percentages add up two weekly quotas.", oneReset.Note);

        // More than one reset after the first hour: several weekly quotas.
        var multiJson = SampleUsage(resetAt: from + 3600 + 600);
        multiJson["providers"]![0]!["resets"]!.AsArray().Add(from + 7200 + 600);
        var multiReset = QuotaUse.BuildTable(QuotaUsageData.Parse(multiJson), "claude", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        Assert.Contains("This range covers resets: the percentages add up several weekly quotas.", multiReset.Note);
    }

    [Fact]
    public void Partial_reading_uses_units_for_levels_and_notes_first_reading()
    {
        const long from = 1798416000; // Dec 28, 00:00 UTC
        const long to = from + 2 * 3600L;
        var json = new JsonObject
        {
            ["from"] = from,
            ["to"] = to,
            ["filling"] = false,
            ["updatedAt"] = to,
            ["missing"] = new JsonArray(),
            ["providers"] = new JsonArray(new JsonObject
            {
                ["id"] = "claude",
                ["window"] = new JsonObject { ["start"] = from, ["reset"] = to + 100 * 3600L, ["used"] = 10.0, ["at"] = to },
                ["resets"] = new JsonArray(),
                ["unknownModels"] = new JsonArray(),
                ["threads"] = new JsonObject { ["t1"] = new JsonObject { ["name"] = "Partial", ["sessionId"] = "s1", ["gone"] = false } },
                ["cells"] = new JsonArray(
                    new JsonObject
                    {
                        ["hour"] = from, ["thread"] = "t1", ["model"] = "claude-opus-4-1",
                        ["requests"] = 2, ["input"] = 100, ["cached"] = 200, ["written"] = 50, ["output"] = 50,
                        ["units"] = 10.0, ["percent"] = null,
                    },
                    new JsonObject
                    {
                        ["hour"] = from + 3600, ["thread"] = "t1", ["model"] = "claude-opus-4-1",
                        ["requests"] = 2, ["input"] = 100, ["cached"] = 200, ["written"] = 50, ["output"] = 50,
                        ["units"] = 10.0, ["percent"] = 5.0,
                    }),
            }),
        };
        var table = QuotaUse.BuildTable(QuotaUsageData.Parse(json), "claude", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        Assert.Equal(table.Rows[1].Cells[0].Level, table.Rows[1].Cells[1].Level);
        Assert.True(table.Rows[1].Cells[0].Level > 0);
        Assert.Contains("No quota reading before Dec 28, 01:00: those hours count in tokens only.", table.Note);
    }

    [Fact]
    public void WeekWindow_filters_by_since_allows_169_hours_and_notes_unknown_start()
    {
        const long from = 1798416000;
        const long to = from + 169 * 3600L;
        const long winStart = from + 1800; // 00:30 UTC
        var json = new JsonObject
        {
            ["from"] = from, ["to"] = to, ["filling"] = false, ["updatedAt"] = to, ["missing"] = new JsonArray(),
            ["providers"] = new JsonArray(new JsonObject
            {
                ["id"] = "claude",
                ["window"] = new JsonObject { ["start"] = winStart, ["reset"] = winStart + 7 * 86400L, ["used"] = 1.0, ["at"] = to },
                ["resets"] = new JsonArray(winStart),
                ["unknownModels"] = new JsonArray(),
                ["threads"] = new JsonObject { ["t1"] = new JsonObject { ["name"] = "T1", ["sessionId"] = "s1", ["gone"] = false } },
                ["cells"] = new JsonArray(
                    new JsonObject { ["hour"] = from, ["since"] = from + 600, ["thread"] = "t1", ["model"] = "claude-opus-4-1", ["requests"] = 5, ["input"] = 100, ["cached"] = 0, ["written"] = 0, ["output"] = 0, ["units"] = 80.0, ["percent"] = 80.0 },
                    new JsonObject { ["hour"] = from, ["since"] = winStart + 600, ["thread"] = "t1", ["model"] = "claude-opus-4-1", ["requests"] = 1, ["input"] = 10, ["cached"] = 0, ["written"] = 0, ["output"] = 0, ["units"] = 1.0, ["percent"] = 1.0 }),
            }),
        };
        var data = QuotaUsageData.Parse(json);
        var week = QuotaUse.BuildTable(data, "claude", QuotaRange.WeekWindow, QuotaGrouping.Thread, Utc);
        Assert.Equal(169, week.Columns.Count);
        Assert.Equal(1.0, week.Rows[1].TotalPercent);

        // Rolling 7 days keeps both slices and caps at 168 columns.
        var days7 = QuotaUse.BuildTable(data, "claude", QuotaRange.Days7, QuotaGrouping.Thread, Utc);
        Assert.Equal(168, days7.Columns.Count);

        var noWin = QuotaUse.BuildTable(QuotaUsageData.Parse(SampleUsage(withWindow: false)), "claude", QuotaRange.WeekWindow, QuotaGrouping.Thread, Utc);
        Assert.Contains("This week's start is unknown", noWin.Note);
    }

    [Fact]
    public void Partial_and_historical_percentages_independent_of_current_window()
    {
        const long from = 1798416000;
        const long to = from + 2 * 3600L;
        var json = new JsonObject
        {
            ["from"] = from, ["to"] = to, ["filling"] = false, ["updatedAt"] = to, ["missing"] = new JsonArray(),
            ["providers"] = new JsonArray(new JsonObject
            {
                ["id"] = "claude",
                ["window"] = null, // No current window, but earlier hour has a known reading.
                ["resets"] = new JsonArray(),
                ["unknownModels"] = new JsonArray(),
                ["threads"] = new JsonObject { ["t1"] = new JsonObject { ["name"] = "Hist", ["sessionId"] = "s1", ["gone"] = false } },
                ["cells"] = new JsonArray(
                    new JsonObject { ["hour"] = from, ["thread"] = "t1", ["model"] = "claude-opus-4-1", ["requests"] = 2, ["input"] = 100, ["cached"] = 0, ["written"] = 0, ["output"] = 0, ["units"] = 10.0, ["percent"] = 12.0 },
                    new JsonObject { ["hour"] = from + 3600, ["thread"] = "t1", ["model"] = "claude-opus-4-1", ["requests"] = 2, ["input"] = 100, ["cached"] = 0, ["written"] = 0, ["output"] = 0, ["units"] = 10.0, ["percent"] = null }),
            }),
        };
        var table = QuotaUse.BuildTable(QuotaUsageData.Parse(json), "claude", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        Assert.True(table.HasReading);
        var row = table.Rows[1];
        Assert.True(row.IsPartial);
        Assert.Equal("≥12%", row.QuotaLabel);
        Assert.Contains("at least 12%", row.AccessibleName);
        Assert.Contains("No quota reading for this hour", QuotaUse.CellTooltip(table, row, 1));
        Assert.Contains("Some hours have no quota reading yet", table.Note);
    }

    [Fact]
    public void All_and_detail_rows_share_one_scale()
    {
        const long from = 1798416000;
        const long to = from + 2 * 3600L;
        var threads = new JsonObject();
        var cells = new JsonArray();
        for (var i = 1; i <= 10; i++)
        {
            threads[$"t{i}"] = new JsonObject { ["name"] = $"T{i}", ["sessionId"] = $"s{i}", ["gone"] = false };
            cells.Add(new JsonObject { ["hour"] = from, ["thread"] = $"t{i}", ["model"] = "claude-opus-4-1", ["requests"] = 1, ["input"] = 10, ["cached"] = 0, ["written"] = 0, ["output"] = 0, ["units"] = 10.0, ["percent"] = 1.0 });
        }
        // Hour 1: only t1 uses 10 units -> both All and t1 have 10 units in hour 1.
        cells.Add(new JsonObject { ["hour"] = from + 3600, ["thread"] = "t1", ["model"] = "claude-opus-4-1", ["requests"] = 1, ["input"] = 10, ["cached"] = 0, ["written"] = 0, ["output"] = 0, ["units"] = 10.0, ["percent"] = 1.0 });
        var json = new JsonObject
        {
            ["from"] = from, ["to"] = to, ["filling"] = false, ["updatedAt"] = to, ["missing"] = new JsonArray(),
            ["providers"] = new JsonArray(new JsonObject
            {
                ["id"] = "claude", ["window"] = null, ["resets"] = new JsonArray(), ["unknownModels"] = new JsonArray(),
                ["threads"] = threads, ["cells"] = cells,
            }),
        };
        var table = QuotaUse.BuildTable(QuotaUsageData.Parse(json), "claude", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        var allRow = table.Rows[0];
        var t1Row = table.Rows.Single(r => r.Key == "t1");
        Assert.Equal(allRow.Cells[1].Level, t1Row.Cells[1].Level);
    }

    [Fact]
    public void WeekWindow_without_window_caps_at_168_and_drops_extra_oldest_hour()
    {
        const long from = 1798416000;
        const long to = from + 169 * 3600L;
        var json = new JsonObject
        {
            ["from"] = from, ["to"] = to, ["filling"] = false, ["updatedAt"] = to, ["missing"] = new JsonArray(),
            ["providers"] = new JsonArray(new JsonObject
            {
                ["id"] = "claude", ["window"] = null, ["resets"] = new JsonArray(), ["unknownModels"] = new JsonArray(),
                ["threads"] = new JsonObject { ["t1"] = new JsonObject { ["name"] = "OldestOnly", ["sessionId"] = "s1", ["gone"] = false } },
                ["cells"] = new JsonArray(new JsonObject
                {
                    ["hour"] = from, ["thread"] = "t1", ["model"] = "claude-opus-4-1",
                    ["requests"] = 1, ["input"] = 100, ["cached"] = 0, ["written"] = 0, ["output"] = 0, ["units"] = 5.0, ["percent"] = null,
                }),
            }),
        };
        var table = QuotaUse.BuildTable(QuotaUsageData.Parse(json), "claude", QuotaRange.WeekWindow, QuotaGrouping.Thread, Utc);
        Assert.Equal(168, table.Columns.Count);
        Assert.Empty(table.Rows);
    }

    [Theory]
    [InlineData(0.4, ">0%", "estimated more than 0% of weekly quota", "Estimated more than 0% of weekly quota")]
    [InlineData(1.6, "≥1%", "estimated at least 1% of weekly quota", "Estimated at least 1% of weekly quota")]
    [InlineData(12.0, "≥12%", "estimated at least 12% of weekly quota", "Estimated at least 12% of weekly quota")]
    [InlineData(0.0, "200", "200 tokens", "No quota reading for this hour")]
    public void Partial_lower_bound_formats_label_accessible_name_and_tooltip(double knownPercent, string expectedLabel,
        string expectedAccessible, string expectedTooltip)
    {
        const long from = 1798416000;
        const long to = from + 3600L;
        // One hour with both a known-percent slice and an uncovered slice -> partial cell and partial total.
        var json = new JsonObject
        {
            ["from"] = from, ["to"] = to, ["filling"] = false, ["updatedAt"] = to, ["missing"] = new JsonArray(),
            ["providers"] = new JsonArray(new JsonObject
            {
                ["id"] = "claude", ["window"] = null, ["resets"] = new JsonArray(), ["unknownModels"] = new JsonArray(),
                ["threads"] = new JsonObject { ["t1"] = new JsonObject { ["name"] = "Mixed", ["sessionId"] = "s1", ["gone"] = false } },
                ["cells"] = new JsonArray(
                    new JsonObject { ["hour"] = from, ["thread"] = "t1", ["model"] = "claude-opus-4-1", ["requests"] = 1, ["input"] = 100, ["cached"] = 0, ["written"] = 0, ["output"] = 0, ["units"] = 5.0, ["percent"] = knownPercent },
                    new JsonObject { ["hour"] = from, ["thread"] = "t1", ["model"] = "claude-opus-4-1", ["requests"] = 1, ["input"] = 100, ["cached"] = 0, ["written"] = 0, ["output"] = 0, ["units"] = 5.0, ["percent"] = null }),
            }),
        };
        var table = QuotaUse.BuildTable(QuotaUsageData.Parse(json), "claude", QuotaRange.Hours24, QuotaGrouping.Thread, Utc);
        var row = table.Rows[1];
        Assert.Equal(expectedLabel, row.QuotaLabel);
        Assert.Contains(expectedAccessible, row.AccessibleName);
        Assert.Contains(expectedTooltip, QuotaUse.CellTooltip(table, row, 0));
    }
}

[Collection("theme")]
public class QuotaUseCardTests
{
    sealed class UnknownMethodUsageSource(IOverviewSource inner) : IOverviewSource
    {
        public Task<JsonNode?> CallAsync(string method, JsonObject? parameters = null) =>
            method == "usage"
                ? throw new HostServiceException("unknown-method", "unknown method: overview.usage")
                : inner.CallAsync(method, parameters);
    }

    [Fact]
    public void U11_to_U16_card_renders_keeps_selection_and_survives_unknown_method()
    {
        Exception? failure = null;
        var thread = new Thread(() =>
        {
            try
            {
                if (Application.Current is null)
                {
                    var app = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
                    foreach (var part in new[] { "Tokens", "Controls", "Forms" })
                        app.Resources.MergedDictionaries.Add(new ResourceDictionary
                        {
                            Source = new Uri($"pack://application:,,,/Reframe.Shell;component/Theme/{part}.xaml"),
                        });
                }
                var file = Path.Combine(TokenTestsRoot.Root, "tools", "visual", "fixtures", "overview.json");
                var fixture = new FixtureOverviewSource(JsonNode.Parse(File.ReadAllText(file))!["overview"]!.AsObject(), new DateOnly(2026, 11, 13));

                var pane = new OverviewPane();
                pane.SetSource(fixture);
                pane.RefreshAsync().GetAwaiter().GetResult();
                pane.QuotaCard.SelectAsync("openai", QuotaRange.Days7, QuotaGrouping.Model).GetAwaiter().GetResult();
                pane.RefreshAsync().GetAwaiter().GetResult();

                // Selection survives OverviewPane redraw.
                Assert.Equal("openai", pane.QuotaCard.Provider);
                Assert.Equal(QuotaRange.Days7, pane.QuotaCard.Range);
                Assert.Equal(QuotaGrouping.Model, pane.QuotaCard.Grouping);

                pane.Measure(new Size(1280, 760));
                pane.Arrange(new Rect(0, 0, 1280, 760));
                Assert.True(pane.QuotaCard.ActualHeight > 80);

                // Older host without overview.usage: card reports it, rest of Overview still renders.
                pane.SetSource(new UnknownMethodUsageSource(fixture));
                pane.RefreshAsync().GetAwaiter().GetResult();
                pane.QuotaCard.RefreshAsync().GetAwaiter().GetResult();
                pane.Measure(new Size(1280, 760));
                pane.Arrange(new Rect(0, 0, 1280, 760));
                Assert.True(pane.Page.ActualHeight > 300);
            }
            catch (Exception e)
            {
                failure = e;
            }
        });
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        thread.Join();
        Assert.Null(failure);
    }

    sealed class ControlledUsageSource(IOverviewSource inner) : IOverviewSource
    {
        public TaskCompletionSource<JsonNode?> First24h { get; } = new();
        public List<int> RequestedHours { get; } = [];

        public Task<JsonNode?> CallAsync(string method, JsonObject? parameters = null)
        {
            if (method != "usage") return inner.CallAsync(method, parameters);
            var h = (int?)parameters?["hours"] ?? 24;
            RequestedHours.Add(h);
            return h == 24 && RequestedHours.Count == 1 ? First24h.Task : inner.CallAsync(method, parameters);
        }
    }

    [Fact]
    public void Range_switch_during_inflight_load_discards_old_and_fetches_new()
    {
        Exception? failure = null;
        var thread = new Thread(() =>
        {
            try
            {
                if (Application.Current is null)
                {
                    var app = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
                    foreach (var part in new[] { "Tokens", "Controls", "Forms" })
                        app.Resources.MergedDictionaries.Add(new ResourceDictionary
                        {
                            Source = new Uri($"pack://application:,,,/Reframe.Shell;component/Theme/{part}.xaml"),
                        });
                }
                var file = Path.Combine(TokenTestsRoot.Root, "tools", "visual", "fixtures", "overview.json");
                var fixture = new FixtureOverviewSource(JsonNode.Parse(File.ReadAllText(file))!["overview"]!.AsObject(), new DateOnly(2026, 11, 13));
                var controlled = new ControlledUsageSource(fixture);

                var card = new QuotaUseCard();
                card.SetSource(controlled);
                var firstLoad = card.RefreshAsync();
                // Switch to 7 days while the 24h call is still in-flight.
                var switchTask = card.SelectAsync(newRange: QuotaRange.Days7);
                Assert.True(switchTask.IsCompleted);
                Assert.Null(card.LoadedHours);

                // Complete the stale 24h call: card must discard it and fetch 168h.
                controlled.First24h.SetResult(fixture.CallAsync("usage", new JsonObject { ["hours"] = 24 }).GetAwaiter().GetResult());
                firstLoad.GetAwaiter().GetResult();

                Assert.Equal([24, 168], controlled.RequestedHours);
                Assert.Equal(168, card.LoadedHours);
            }
            catch (Exception e)
            {
                failure = e;
            }
        });
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        thread.Join();
        Assert.Null(failure);
    }

    sealed class V1OverviewSource : IOverviewSource
    {
        public int Version => 1;
        public int UsageCalls { get; private set; }
        public Task<JsonNode?> CallAsync(string method, JsonObject? parameters = null)
        {
            if (method == "usage") { UsageCalls++; throw new HostServiceException("forbidden", "forbidden"); }
            return Task.FromResult<JsonNode?>(null);
        }
    }

    [Fact]
    public void V1_host_shows_update_message_without_calling_usage()
    {
        Exception? failure = null;
        var thread = new Thread(() =>
        {
            try
            {
                if (Application.Current is null)
                {
                    var app = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
                    foreach (var part in new[] { "Tokens", "Controls", "Forms" })
                        app.Resources.MergedDictionaries.Add(new ResourceDictionary
                        {
                            Source = new Uri($"pack://application:,,,/Reframe.Shell;component/Theme/{part}.xaml"),
                        });
                }
                var v1 = new V1OverviewSource();
                var card = new QuotaUseCard();
                card.SetSource(v1);
                card.RefreshAsync().GetAwaiter().GetResult();
                Assert.Equal(0, v1.UsageCalls);
            }
            catch (Exception e)
            {
                failure = e;
            }
        });
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        thread.Join();
        Assert.Null(failure);
    }
}
