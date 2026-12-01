using System.Globalization;

namespace Reframe.Shell.Core;

public enum ScheduleUnit { Minutes, Hours, Days, Weeks, Months }

/// <summary>The task editor's schedule builder: every N units, on some week days or month days, at some times, from an
/// optional start date. It writes the repeat rule (<see cref="ToRule"/>) and reads one back when it can show all of it
/// (<see cref="From"/>; COUNT, UNTIL, seconds, time zones and the like stay in the rule field only).</summary>
public sealed record ScheduleForm(ScheduleUnit Unit, int Every, IReadOnlyList<DayOfWeek> Days, IReadOnlyList<int> MonthDays,
    IReadOnlyList<TimeOnly> Times, DateOnly? Start)
{
    static readonly string[] DayCodes = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"];

    /// <summary>The rule (a DTSTART line first when there is a start date), or null with <paramref name="problem"/>.</summary>
    public string? ToRule(out string? problem)
    {
        problem = null;
        if (Every < 1 || Every > 1000) return Fail(out problem, "Every takes a number from 1 to 1000.");
        if (Unit == ScheduleUnit.Minutes && Every < 5) return Fail(out problem, "Every 5 minutes is the shortest.");
        var minutes = Times.Select(t => t.Minute).Distinct().ToList();
        if (minutes.Count > 1) return Fail(out problem, "Several times must share their minutes (e.g. 09:30 and 20:30).");
        var parts = new List<string>
        {
            "FREQ=" + Unit switch
            {
                ScheduleUnit.Minutes => "MINUTELY", ScheduleUnit.Hours => "HOURLY", ScheduleUnit.Days => "DAILY",
                ScheduleUnit.Weeks => "WEEKLY", _ => "MONTHLY",
            },
        };
        if (Every > 1) parts.Add($"INTERVAL={Every}");
        if (Unit is ScheduleUnit.Days or ScheduleUnit.Weeks && Days.Count > 0)
            parts.Add("BYDAY=" + string.Join(",", Days.Distinct().OrderBy(d => ((int)d + 6) % 7).Select(d => DayCodes[(int)d])));
        if (Unit == ScheduleUnit.Months && MonthDays.Count > 0) parts.Add("BYMONTHDAY=" + string.Join(",", MonthDays.Distinct().Order()));
        if (Unit is ScheduleUnit.Days or ScheduleUnit.Weeks or ScheduleUnit.Months && Times.Count > 0)
            parts.Add("BYHOUR=" + string.Join(",", Times.Select(t => t.Hour).Distinct().Order()));
        if (Unit != ScheduleUnit.Minutes && Times.Count > 0) parts.Add($"BYMINUTE={minutes[0]}");
        var rule = string.Join(";", parts);
        if (Start is { } start)
        {
            var at = Times.Count > 0 ? Times.Min() : TimeOnly.MinValue;
            rule = $"DTSTART:{start.ToDateTime(Unit == ScheduleUnit.Minutes ? TimeOnly.MinValue : at):yyyyMMdd'T'HHmmss}\n{rule}";
        }
        return Recurrence.Parse(rule) is null ? Fail(out problem, "Not a rule Reframe follows.") : rule;
    }

    static string? Fail(out string? problem, string why)
    {
        problem = why;
        return null;
    }

    /// <summary>The form showing <paramref name="rule"/>, or null when the rule says more than the form can show.</summary>
    public static ScheduleForm? From(string rule)
    {
        if (rule.Contains("TZID=", StringComparison.Ordinal) || Recurrence.Parse(rule) is not { } r) return null;
        if (r.Count is not null || r.Until is not null || r.BySecond.Length > 0 || r.ByMinute.Length > 1) return null;
        var unit = r.Freq switch
        {
            "MINUTELY" => ScheduleUnit.Minutes, "HOURLY" => ScheduleUnit.Hours, "DAILY" => ScheduleUnit.Days,
            "WEEKLY" => ScheduleUnit.Weeks, _ => ScheduleUnit.Months,
        };
        var fits = unit switch
        {
            ScheduleUnit.Minutes => r.ByHour.Length == 0 && r.ByMinute.Length == 0 && r.ByDay.Length == 0 && r.ByMonthDay.Length == 0,
            ScheduleUnit.Hours => r.ByHour.Length == 0 && r.ByDay.Length == 0 && r.ByMonthDay.Length == 0,
            ScheduleUnit.Months => r.ByDay.Length == 0 && (r.ByHour.Length > 0) == (r.ByMinute.Length > 0),
            _ => r.ByMonthDay.Length == 0 && (r.ByHour.Length > 0) == (r.ByMinute.Length > 0),
        };
        if (!fits) return null;
        IReadOnlyList<TimeOnly> times = unit == ScheduleUnit.Hours
            ? r.ByMinute.Select(m => new TimeOnly(0, m)).ToList()
            : r.ByHour.Select(h => new TimeOnly(h, r.ByMinute.Length > 0 ? r.ByMinute[0] : 0)).ToList();
        return new ScheduleForm(unit, r.Interval, r.ByDay, r.ByMonthDay, times, r.Start is { } s ? DateOnly.FromDateTime(s) : null);
    }

    /// <summary>"20:30, 9:00" as times; for <see cref="ScheduleUnit.Hours"/> minutes past the hour ("30" or ":30").
    /// Empty text is no times; null when something does not read.</summary>
    public static IReadOnlyList<TimeOnly>? ParseTimes(string text, ScheduleUnit unit)
    {
        var list = new List<TimeOnly>();
        foreach (var item in text.Split([',', ' ', ';'], StringSplitOptions.RemoveEmptyEntries))
        {
            if (unit == ScheduleUnit.Hours)
            {
                if (!int.TryParse(item.TrimStart(':'), NumberStyles.None, CultureInfo.InvariantCulture, out var minute) || minute > 59) return null;
                list.Add(new TimeOnly(0, minute));
            }
            else if (TimeOnly.TryParseExact(item, ["H:mm", "HH:mm"], CultureInfo.InvariantCulture, DateTimeStyles.None, out var time)) list.Add(time);
            else return null;
        }
        return list.Distinct().Order().ToList();
    }

    /// <summary>The times shown back in the field: "20:30, 09:00", or the minutes for hours.</summary>
    public string TimesText() => string.Join(", ", Times.Select(t => Unit == ScheduleUnit.Hours ? t.Minute.ToString("00", CultureInfo.InvariantCulture) : t.ToString("HH:mm", CultureInfo.InvariantCulture)));

    /// <summary>The next <paramref name="count"/> times of <paramref name="rule"/> after <paramref name="after"/>, for a
    /// task made at <paramref name="made"/> (its start when the rule has none).</summary>
    public static IReadOnlyList<DateTimeOffset> NextTimes(string rule, DateTimeOffset made, DateTimeOffset after, int count)
    {
        var list = new List<DateTimeOffset>();
        if (Recurrence.Parse(rule) is not { } r) return list;
        for (var at = after; list.Count < count && r.Next(made, at) is { } next; at = next) list.Add(next);
        return list;
    }
}
