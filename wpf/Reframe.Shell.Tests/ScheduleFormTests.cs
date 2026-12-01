using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ScheduleFormTests
{
    static ScheduleForm Form(ScheduleUnit unit, int every = 1, DayOfWeek[]? days = null, int[]? monthDays = null, string times = "", DateOnly? start = null) =>
        new(unit, every, days ?? [], monthDays ?? [], ScheduleForm.ParseTimes(times, unit)!, start);

    [Theory]
    [InlineData("FREQ=DAILY;BYHOUR=20;BYMINUTE=30")]
    [InlineData("FREQ=WEEKLY;BYDAY=MO,TH;BYHOUR=20;BYMINUTE=30")]
    [InlineData("FREQ=DAILY;INTERVAL=3;BYHOUR=20;BYMINUTE=30")]
    [InlineData("FREQ=WEEKLY;INTERVAL=2;BYDAY=SA;BYHOUR=9,20;BYMINUTE=30")]
    [InlineData("FREQ=MONTHLY;BYMONTHDAY=1,15;BYHOUR=8;BYMINUTE=0")]
    [InlineData("FREQ=HOURLY;INTERVAL=2;BYMINUTE=15")]
    [InlineData("FREQ=MINUTELY;INTERVAL=30")]
    [InlineData("DTSTART:20261201T203000\nFREQ=DAILY;INTERVAL=3;BYHOUR=20;BYMINUTE=30")]
    public void Shows_a_rule_and_writes_it_back(string rule)
    {
        var form = ScheduleForm.From(rule);
        Assert.NotNull(form);
        Assert.Equal(rule, form!.ToRule(out var problem));
        Assert.Null(problem);
    }

    [Theory]
    [InlineData("FREQ=DAILY;COUNT=5")]
    [InlineData("FREQ=DAILY;BYHOUR=9;BYMINUTE=0,30")]
    [InlineData("DTSTART;TZID=Romance Standard Time:20261201T090000\nFREQ=DAILY")]
    [InlineData("not a rule")]
    public void Leaves_what_it_cannot_show_to_the_rule_field(string rule) => Assert.Null(ScheduleForm.From(rule));

    [Fact]
    public void Writes_the_common_schedules()
    {
        Assert.Equal("FREQ=WEEKLY;BYDAY=MO;BYHOUR=20;BYMINUTE=30", Form(ScheduleUnit.Weeks, days: [DayOfWeek.Monday], times: "20:30").ToRule(out _));
        Assert.Equal("FREQ=WEEKLY;BYDAY=MO,SU;BYHOUR=9;BYMINUTE=5", Form(ScheduleUnit.Weeks, days: [DayOfWeek.Sunday, DayOfWeek.Monday], times: "9:05").ToRule(out _));
        Assert.Equal("DTSTART:20261204T203000\nFREQ=DAILY;INTERVAL=3;BYHOUR=20;BYMINUTE=30",
            Form(ScheduleUnit.Days, every: 3, times: "20:30", start: new DateOnly(2026, 12, 4)).ToRule(out _));
        Assert.Equal("FREQ=HOURLY;BYMINUTE=45", Form(ScheduleUnit.Hours, times: ":45").ToRule(out _));
    }

    [Fact]
    public void Says_what_is_wrong()
    {
        Assert.Null(Form(ScheduleUnit.Days, times: "09:00, 20:30").ToRule(out var minutes));
        Assert.Contains("share their minutes", minutes);
        Assert.Null(Form(ScheduleUnit.Minutes, every: 2).ToRule(out var shortest));
        Assert.Contains("5 minutes", shortest);
        Assert.Null(ScheduleForm.ParseTimes("25:00", ScheduleUnit.Days));
        Assert.Null(ScheduleForm.ParseTimes("75", ScheduleUnit.Hours));
    }

    [Fact]
    public void Lists_the_next_runs()
    {
        var made = new DateTimeOffset(2026, 12, 1, 10, 0, 0, TimeSpan.Zero);
        var next = ScheduleForm.NextTimes("DTSTART:20261201T203000\nFREQ=DAILY;INTERVAL=3;BYHOUR=20;BYMINUTE=30", made, made, 3);
        Assert.Equal(new[] { 1, 4, 7 }, next.Select(t => t.Day));
        Assert.All(next, t => Assert.Equal(20, t.Hour));
    }
}
