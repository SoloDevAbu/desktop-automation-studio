//! Schedules: intervals and cron expressions, as a timetable without any waiting in it.
//!
//! [`Timetable`] only does arithmetic on clock readings: given "now" it says which schedules are
//! due and how long to sleep until the next one. The manager owns the single timer that does the
//! sleeping, and tests drive the timetable with invented readings.
//!
//! # Time zone
//!
//! Cron expressions are evaluated in the computer's **local time**, including its daylight-saving
//! rules. A job with a fixed time of day (`30 2 * * *`) runs once on a day when that time happens
//! twice, and at the first valid time after the gap on a day when it does not exist. A job with a
//! wildcard or step in its time fields (`*/30 * * * *`) simply follows the clock.
//!
//! # Missed runs
//!
//! A run is missed when its due time passes while the computer is asleep or the application is
//! not running. What happens then is the schedule's choice ([`Missed`]):
//!
//! - [`Missed::RunOnce`] (the default of the node): the schedule runs **once** as soon as the
//!   timetable is looked at again, however many due times went by, and continues from then. For
//!   this to work across restarts the caller remembers when the schedule last ran and passes it
//!   to [`Timetable::insert`] as `since`: if a due time lies between then and now the run is due
//!   at once, otherwise the schedule waits for the time that is left. Without this an "every 24
//!   hours" schedule would never run on a computer that is restarted every day.
//! - [`Missed::Skip`]: a run found overdue by more than the grace period is skipped and the
//!   schedule continues from now. A run that is late by less than that still fires once.
//!
//! Never more than one run is made up for.
//!
//! # Sleep, resume and clock changes
//!
//! Due times are wall-clock times. The timer never sleeps longer than [`RESYNC`], so after a
//! resume or a clock change the timetable is looked at again within that time even on systems
//! whose monotonic clock stands still during sleep. When the wall clock is set **back**, cron
//! schedules are recomputed from the new time and intervals keep their rhythm.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, TimeZone};
use croner::Cron;

use crate::TriggerKey;
use crate::clock::Reading;

/// Longest sleep of the schedule timer while at least one schedule exists.
pub const RESYNC: Duration = Duration::from_secs(60);
/// A run found this late, or later, counts as missed and is skipped.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(90);
/// A disagreement between the wall clock and the monotonic clock larger than this is a clock
/// change (or a resume from sleep).
const JUMP_MS: i64 = 2_000;

/// When a schedule fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Every this many milliseconds, counted from when the schedule was armed.
    Every(i64),
    Cron(Box<Cron>),
}

impl Plan {
    pub fn every_ms(period: i64) -> Self {
        Self::Every(period.max(1))
    }

    /// Parses a cron expression with five fields, or six with seconds in front.
    pub fn cron(expression: &str) -> Result<Self, String> {
        Cron::from_str(expression)
            .map(|cron| Self::Cron(Box::new(cron)))
            .map_err(|err| format!("`{expression}` is not a cron expression: {err}"))
    }

    pub fn interval_ms(&self) -> Option<i64> {
        match self {
            Self::Every(period) => Some(*period),
            Self::Cron(_) => None,
        }
    }
}

/// Finds the first time strictly after `after_ms` (wall clock, ms since the epoch) that matches
/// the cron expression. `None` when the expression never matches again.
pub type NextCron = Arc<dyn Fn(&Cron, i64) -> Option<i64> + Send + Sync>;

/// Cron evaluation in the time zone `zone`.
pub fn cron_in<Z>(zone: Z) -> NextCron
where
    Z: TimeZone + Send + Sync + 'static,
{
    Arc::new(move |cron, after_ms| {
        let after = zone.timestamp_millis_opt(after_ms).single()?;
        cron.find_next_occurrence(&after, false)
            .ok()
            .map(|next| next.timestamp_millis())
    })
}

/// Cron evaluation in the computer's local time zone.
pub fn cron_local() -> NextCron {
    cron_in(Local)
}

/// Formats a wall-clock time as local ISO 8601 text, e.g. `2026-03-08T09:00:00+01:00`.
pub fn local_iso(wall_ms: i64) -> String {
    Local
        .timestamp_millis_opt(wall_ms)
        .single()
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
        .unwrap_or_default()
}

/// What to do about due times that passed while nobody was looking. See the module documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missed {
    Skip,
    RunOnce,
}

/// A schedule that is due now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    pub key: TriggerKey,
    /// When it should have fired.
    pub scheduled_ms: i64,
}

/// Result of [`Timetable::poll`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Poll {
    pub due: Vec<Due>,
    /// Schedules whose run was skipped because it was overdue by more than the grace period
    /// ([`Missed::Skip`] only).
    pub missed: Vec<TriggerKey>,
}

struct Entry {
    plan: Plan,
    missed: Missed,
    next: Option<i64>,
}

/// The due times of every armed schedule.
pub struct Timetable {
    entries: BTreeMap<TriggerKey, Entry>,
    next_cron: NextCron,
    grace_ms: i64,
    last: Option<Reading>,
}

pub(crate) fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

impl Timetable {
    pub fn new(next_cron: NextCron, grace: Duration) -> Self {
        Self {
            entries: BTreeMap::new(),
            next_cron,
            grace_ms: millis(grace),
            last: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Arms a schedule. An interval first fires one period from now; a cron schedule at its next
    /// matching time.
    ///
    /// `since` is when the schedule last ran, or was first armed, in an earlier life of the
    /// application (wall clock, ms). With [`Missed::RunOnce`] the first due time is counted from
    /// there, so it may already have passed, in which case the next [`Timetable::poll`] reports
    /// it. A `since` in the future (the clock was set back) is ignored.
    pub fn insert(
        &mut self,
        key: TriggerKey,
        plan: Plan,
        missed: Missed,
        since: Option<i64>,
        now: Reading,
    ) {
        let from = since
            .filter(|since| missed == Missed::RunOnce && *since <= now.wall_ms)
            .unwrap_or(now.wall_ms);
        let next = match &plan {
            Plan::Every(period) => Some(from.saturating_add(*period)),
            Plan::Cron(cron) => (self.next_cron)(cron, from),
        };
        if self.entries.is_empty() {
            // Nothing was being tracked: an old reading would look like a clock jump.
            self.last = Some(now);
        }
        self.entries.insert(key, Entry { plan, missed, next });
    }

    pub fn remove(&mut self, key: &TriggerKey) {
        self.entries.remove(key);
    }

    /// When the schedule fires next (wall clock, ms). `None` if it is not armed or never fires.
    pub fn next_for(&self, key: &TriggerKey) -> Option<i64> {
        self.entries.get(key).and_then(|entry| entry.next)
    }

    /// How long the timer may sleep. `None` when there is nothing to wait for.
    pub fn wake_in(&self, now: Reading) -> Option<Duration> {
        if self.entries.is_empty() {
            return None;
        }
        let soonest = self.entries.values().filter_map(|entry| entry.next).min();
        let wait = soonest.map_or(RESYNC, |next| {
            Duration::from_millis(u64::try_from(next.saturating_sub(now.wall_ms)).unwrap_or(0))
        });
        Some(wait.min(RESYNC))
    }

    /// Returns what is due at `now` and moves those schedules on to their next time.
    pub fn poll(&mut self, now: Reading) -> Poll {
        if let Some(last) = self.last {
            let wall = now.wall_ms.saturating_sub(last.wall_ms);
            let mono = millis(now.mono.saturating_sub(last.mono));
            let drift = wall.saturating_sub(mono);
            if drift < -JUMP_MS {
                // The clock was set back: without this, every schedule would sit idle until the
                // old due time comes round again.
                for entry in self.entries.values_mut() {
                    entry.next = match &entry.plan {
                        Plan::Every(_) => entry.next.map(|next| next.saturating_add(drift)),
                        Plan::Cron(cron) => (self.next_cron)(cron, now.wall_ms),
                    };
                }
            }
        }
        self.last = Some(now);

        let mut poll = Poll::default();
        for (key, entry) in &mut self.entries {
            let Some(scheduled) = entry.next.filter(|next| *next <= now.wall_ms) else {
                continue;
            };
            let late = now.wall_ms - scheduled;
            let on_time = late <= self.grace_ms;
            if on_time || entry.missed == Missed::RunOnce {
                // However many due times went by, this is the one run that makes up for them.
                poll.due.push(Due {
                    key: key.clone(),
                    scheduled_ms: scheduled,
                });
            } else {
                poll.missed.push(key.clone());
            }
            entry.next = match &entry.plan {
                // On time: keep the rhythm. Behind: jump over everything that was missed.
                Plan::Every(period) if on_time => {
                    Some(scheduled.saturating_add((late / period + 1).saturating_mul(*period)))
                }
                Plan::Every(period) => Some(now.wall_ms.saturating_add(*period)),
                Plan::Cron(cron) => (self.next_cron)(cron, now.wall_ms),
            };
        }
        poll
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use chrono_tz::America::New_York;
    use chrono_tz::Europe::Berlin;

    fn key(node: &str) -> TriggerKey {
        TriggerKey::new("wf", node)
    }

    /// A clock where wall and monotonic time advance together unless told otherwise.
    struct FakeClock {
        wall_ms: i64,
        mono_ms: u64,
    }

    impl FakeClock {
        fn at(wall_ms: i64) -> Self {
            Self {
                wall_ms,
                mono_ms: 0,
            }
        }

        fn now(&self) -> Reading {
            Reading {
                wall_ms: self.wall_ms,
                mono: Duration::from_millis(self.mono_ms),
            }
        }

        fn advance(&mut self, ms: i64) -> Reading {
            self.wall_ms += ms;
            self.mono_ms += u64::try_from(ms).expect("forward");
            self.now()
        }

        /// The wall clock changes while the monotonic clock does not (clock set, or sleep on a
        /// system whose monotonic clock pauses).
        fn jump_wall(&mut self, ms: i64) -> Reading {
            self.wall_ms += ms;
            self.now()
        }
    }

    fn utc(text: &str) -> i64 {
        DateTime::parse_from_rfc3339(text)
            .expect("timestamp parses")
            .with_timezone(&Utc)
            .timestamp_millis()
    }

    fn table() -> Timetable {
        Timetable::new(cron_in(Utc), DEFAULT_GRACE)
    }

    fn cron(expression: &str) -> Plan {
        Plan::cron(expression).expect("cron parses")
    }

    #[test]
    fn interval_fires_every_period_from_arming() {
        let mut clock = FakeClock::at(1_000_000);
        let mut table = table();
        table.insert(
            key("a"),
            Plan::every_ms(5_000),
            Missed::Skip,
            None,
            clock.now(),
        );
        assert_eq!(table.next_for(&key("a")), Some(1_005_000));
        assert_eq!(table.wake_in(clock.now()), Some(Duration::from_secs(5)));

        assert!(table.poll(clock.advance(4_999)).due.is_empty());
        let poll = table.poll(clock.advance(1));
        assert_eq!(
            poll.due,
            vec![Due {
                key: key("a"),
                scheduled_ms: 1_005_000
            }]
        );
        assert_eq!(table.next_for(&key("a")), Some(1_010_000));

        // 300 ms late: fires, and the rhythm is kept.
        let poll = table.poll(clock.advance(5_300));
        assert_eq!(poll.due[0].scheduled_ms, 1_010_000);
        assert_eq!(table.next_for(&key("a")), Some(1_015_000));
    }

    #[test]
    fn a_late_interval_fires_once_not_once_per_missed_period() {
        let mut clock = FakeClock::at(0);
        let mut table = table();
        table.insert(
            key("a"),
            Plan::every_ms(1_000),
            Missed::Skip,
            None,
            clock.now(),
        );
        // 30 s late is inside the grace period: one catch-up run, then back on the grid.
        let poll = table.poll(clock.advance(31_250));
        assert_eq!(poll.due.len(), 1);
        assert!(poll.missed.is_empty());
        assert_eq!(table.next_for(&key("a")), Some(32_000));
        assert!(table.poll(clock.now()).due.is_empty());
    }

    #[test]
    fn runs_missed_during_sleep_are_skipped() {
        let mut clock = FakeClock::at(utc("2026-06-01T08:00:00Z"));
        let mut table = table();
        table.insert(
            key("cron"),
            cron("0 9 * * *"),
            Missed::Skip,
            None,
            clock.now(),
        );
        table.insert(
            key("every"),
            Plan::every_ms(600_000),
            Missed::Skip,
            None,
            clock.now(),
        );
        assert_eq!(
            table.next_for(&key("cron")),
            Some(utc("2026-06-01T09:00:00Z"))
        );

        // Asleep for five hours on a system whose monotonic clock stood still.
        let woke = clock.jump_wall(5 * 3_600_000);
        let poll = table.poll(woke);
        assert!(poll.due.is_empty(), "nothing is replayed");
        assert_eq!(poll.missed, vec![key("cron"), key("every")]);
        assert_eq!(
            table.next_for(&key("cron")),
            Some(utc("2026-06-02T09:00:00Z"))
        );
        assert_eq!(table.next_for(&key("every")), Some(woke.wall_ms + 600_000));

        // The same when the monotonic clock kept running during the sleep.
        let woke = clock.advance(26 * 3_600_000);
        let poll = table.poll(woke);
        assert!(poll.due.is_empty());
        assert_eq!(
            table.next_for(&key("cron")),
            Some(utc("2026-06-03T09:00:00Z"))
        );
    }

    /// Review finding 6: the computer slept through several due times. One run, not one per
    /// missed time, and the schedule continues from now.
    #[test]
    fn a_schedule_that_slept_through_its_time_runs_once_on_waking() {
        let mut clock = FakeClock::at(utc("2026-06-01T08:00:00Z"));
        let mut table = table();
        let start = clock.now();
        table.insert(key("cron"), cron("0 9 * * *"), Missed::RunOnce, None, start);
        let every = Plan::every_ms(6 * 3_600_000);
        table.insert(key("every"), every, Missed::RunOnce, None, start);

        // Asleep for two days on a system whose monotonic clock stood still.
        let woke = clock.jump_wall(50 * 3_600_000);
        assert_eq!(table.wake_in(woke), Some(Duration::ZERO));
        let poll = table.poll(woke);
        assert!(poll.missed.is_empty());
        assert_eq!(
            poll.due,
            vec![
                Due {
                    key: key("cron"),
                    scheduled_ms: utc("2026-06-01T09:00:00Z")
                },
                Due {
                    key: key("every"),
                    scheduled_ms: utc("2026-06-01T14:00:00Z")
                },
            ],
            "each schedule runs once, for the first time it missed"
        );
        assert!(table.poll(woke).due.is_empty(), "and only once");
        assert_eq!(
            table.next_for(&key("cron")),
            Some(utc("2026-06-04T09:00:00Z"))
        );
        assert_eq!(
            table.next_for(&key("every")),
            Some(woke.wall_ms + 6 * 3_600_000)
        );

        // The same when the monotonic clock kept running during the sleep.
        let woke = clock.advance(26 * 3_600_000);
        assert_eq!(table.poll(woke).due.len(), 2);
        assert!(table.poll(clock.advance(1_000)).due.is_empty());
    }

    /// Review finding 6: the application was restarted. The time since the last run counts.
    #[test]
    fn a_restarted_interval_waits_for_what_is_left_of_its_period() {
        let day = 24 * 3_600_000;
        let armed = utc("2026-06-01T09:00:00Z");
        let plan = || Plan::every_ms(day);

        // Restarted six hours after the schedule was armed: eighteen hours to go, not 24.
        let mut clock = FakeClock::at(armed + day / 4);
        let mut table = table();
        table.insert(key("a"), plan(), Missed::RunOnce, Some(armed), clock.now());
        assert_eq!(table.next_for(&key("a")), Some(armed + day));
        assert!(table.poll(clock.now()).due.is_empty());
        assert!(table.poll(clock.advance(day * 3 / 4 - 1)).due.is_empty());
        assert_eq!(table.poll(clock.advance(1)).due.len(), 1);
        assert_eq!(table.next_for(&key("a")), Some(armed + 2 * day));
    }

    /// Review finding 6: a computer that is switched on for a few hours a day still gets its
    /// daily run, once, when more than a period has gone by since the last one.
    #[test]
    fn a_restarted_schedule_whose_time_has_passed_runs_once_at_once() {
        let day = 24 * 3_600_000;
        let last_run = utc("2026-06-01T09:00:00Z");

        // Ten days later.
        let clock = FakeClock::at(last_run + 10 * day + 3_600_000);
        let mut table = table();
        let now = clock.now();
        let every = Plan::every_ms(day);
        table.insert(key("every"), every, Missed::RunOnce, Some(last_run), now);
        let daily = cron("0 9 * * *");
        table.insert(key("cron"), daily, Missed::RunOnce, Some(last_run), now);
        assert_eq!(table.wake_in(now), Some(Duration::ZERO));
        let poll = table.poll(now);
        assert_eq!(poll.due.len(), 2, "one run each for ten missed days");
        assert_eq!(poll.due[0].key, key("cron"));
        assert_eq!(poll.due[0].scheduled_ms, utc("2026-06-02T09:00:00Z"));
        assert!(table.poll(now).due.is_empty());
        assert_eq!(table.next_for(&key("every")), Some(now.wall_ms + day));
        assert_eq!(
            table.next_for(&key("cron")),
            Some(utc("2026-06-12T09:00:00Z"))
        );
    }

    #[test]
    fn a_restart_without_a_missed_time_runs_nothing_early() {
        let last_run = utc("2026-06-01T09:00:00Z");
        let clock = FakeClock::at(utc("2026-06-01T15:00:00Z"));
        let mut table = table();
        let daily = cron("0 9 * * *");
        let now = clock.now();
        table.insert(
            key("cron"),
            daily.clone(),
            Missed::RunOnce,
            Some(last_run),
            now,
        );
        assert!(table.poll(now).due.is_empty());
        assert_eq!(
            table.next_for(&key("cron")),
            Some(utc("2026-06-02T09:00:00Z"))
        );

        // A schedule that skips missed runs ignores the remembered time.
        let later = FakeClock::at(utc("2026-06-05T15:00:00Z")).now();
        table.insert(
            key("skip"),
            daily.clone(),
            Missed::Skip,
            Some(last_run),
            later,
        );
        assert_eq!(
            table.next_for(&key("skip")),
            Some(utc("2026-06-06T09:00:00Z"))
        );
        // A remembered time in the future (the clock was set back) is ignored too.
        let ahead = Some(utc("2026-07-01T09:00:00Z"));
        table.insert(key("ahead"), daily, Missed::RunOnce, ahead, later);
        assert_eq!(
            table.next_for(&key("ahead")),
            Some(utc("2026-06-06T09:00:00Z"))
        );
    }

    #[test]
    fn waking_shortly_after_a_due_time_still_fires() {
        let mut clock = FakeClock::at(utc("2026-06-01T08:59:00Z"));
        let mut table = table();
        table.insert(
            key("cron"),
            cron("0 9 * * *"),
            Missed::Skip,
            None,
            clock.now(),
        );
        let poll = table.poll(clock.jump_wall(120_000));
        assert_eq!(poll.due[0].scheduled_ms, utc("2026-06-01T09:00:00Z"));
        assert_eq!(
            table.next_for(&key("cron")),
            Some(utc("2026-06-02T09:00:00Z"))
        );
    }

    #[test]
    fn setting_the_clock_back_recomputes_cron_and_keeps_interval_rhythm() {
        let mut clock = FakeClock::at(utc("2026-06-01T12:00:00Z"));
        let mut table = table();
        table.insert(
            key("cron"),
            cron("0 * * * *"),
            Missed::Skip,
            None,
            clock.now(),
        );
        table.insert(
            key("every"),
            Plan::every_ms(60_000),
            Missed::Skip,
            None,
            clock.now(),
        );
        assert!(table.poll(clock.advance(10_000)).due.is_empty());

        // Two hours back. Cron: the next full hour of the new time, not 13:00 of the old one.
        let now = clock.jump_wall(-2 * 3_600_000);
        assert!(table.poll(now).due.is_empty());
        assert_eq!(
            table.next_for(&key("cron")),
            Some(utc("2026-06-01T11:00:00Z"))
        );
        // Interval: still 50 s away.
        assert_eq!(table.next_for(&key("every")), Some(now.wall_ms + 50_000));
        let poll = table.poll(clock.advance(50_000));
        assert_eq!(poll.due.len(), 1);
        assert_eq!(poll.due[0].key, key("every"));
    }

    #[test]
    fn the_timer_never_sleeps_longer_than_the_resync_period() {
        let clock = FakeClock::at(utc("2026-06-01T12:00:00Z"));
        let mut table = table();
        assert_eq!(table.wake_in(clock.now()), None);
        table.insert(
            key("cron"),
            cron("0 9 1 1 *"),
            Missed::Skip,
            None,
            clock.now(),
        );
        assert_eq!(table.wake_in(clock.now()), Some(RESYNC));
        table.insert(
            key("soon"),
            Plan::every_ms(1_500),
            Missed::Skip,
            None,
            clock.now(),
        );
        assert_eq!(
            table.wake_in(clock.now()),
            Some(Duration::from_millis(1_500))
        );
        table.remove(&key("soon"));
        table.remove(&key("cron"));
        assert!(table.is_empty());
        assert_eq!(table.wake_in(clock.now()), None);
    }

    #[test]
    fn cron_next_runs_follow_the_local_calendar() {
        let next = cron_in(Berlin);
        let Plan::Cron(weekdays) = cron("0 9 * * 1-5") else {
            panic!("cron")
        };
        // Friday 10:00 in Berlin (CEST, UTC+2) -> Monday 09:00.
        let friday = utc("2026-06-05T10:00:00+02:00");
        assert_eq!(
            next(&weekdays, friday),
            Some(utc("2026-06-08T09:00:00+02:00"))
        );
        // Strictly after: asking at exactly 09:00 gives the next day.
        let monday = utc("2026-06-08T09:00:00+02:00");
        assert_eq!(
            next(&weekdays, monday),
            Some(utc("2026-06-09T09:00:00+02:00"))
        );

        let Plan::Cron(seconds) = cron("*/15 * * * * *") else {
            panic!("cron")
        };
        assert_eq!(next(&seconds, monday + 1), Some(monday + 15_000));
        assert!(Plan::cron("61 * * * *").is_err());
        assert!(Plan::cron("").is_err());
    }

    #[test]
    fn a_fixed_time_in_the_spring_gap_runs_at_the_first_valid_time() {
        // New York, 8 March 2026: 02:00 EST jumps to 03:00 EDT, so 02:30 does not exist.
        let next = cron_in(New_York);
        let Plan::Cron(job) = cron("30 2 * * *") else {
            panic!("cron")
        };
        let day_before = utc("2026-03-07T02:30:00-05:00");
        let on_gap_day = next(&job, day_before).expect("runs on the gap day");
        assert_eq!(on_gap_day, utc("2026-03-08T03:00:00-04:00"));
        // And back to 02:30 (now EDT) the day after: once per day, never twice.
        assert_eq!(
            next(&job, on_gap_day),
            Some(utc("2026-03-09T02:30:00-04:00"))
        );
    }

    #[test]
    fn a_fixed_time_in_the_autumn_overlap_runs_once() {
        // New York, 1 November 2026: 02:00 EDT falls back to 01:00 EST, so 01:30 happens twice.
        let next = cron_in(New_York);
        let Plan::Cron(job) = cron("30 1 * * *") else {
            panic!("cron")
        };
        let first = next(&job, utc("2026-10-31T12:00:00-04:00")).expect("runs");
        assert_eq!(first, utc("2026-11-01T01:30:00-04:00"));
        assert_eq!(next(&job, first), Some(utc("2026-11-02T01:30:00-05:00")));
    }

    #[test]
    fn a_repeating_job_keeps_running_through_the_autumn_overlap() {
        let next = cron_in(New_York);
        let Plan::Cron(job) = cron("*/30 * * * *") else {
            panic!("cron")
        };
        let mut time = utc("2026-11-01T00:45:00-04:00");
        let mut gaps = Vec::new();
        for _ in 0..6 {
            let following = next(&job, time).expect("runs");
            gaps.push(following - time);
            time = following;
        }
        // 01:00, 01:30 (EDT), 01:00, 01:30 (EST), 02:00, 02:30: thirty real minutes apart.
        assert_eq!(gaps[0], 15 * 60_000);
        assert!(gaps[1..].iter().all(|gap| *gap == 30 * 60_000), "{gaps:?}");
        assert_eq!(time, utc("2026-11-01T02:30:00-05:00"));
    }

    #[test]
    fn local_iso_is_rfc3339() {
        let text = local_iso(utc("2026-06-01T12:00:00Z"));
        assert_eq!(utc(&text), utc("2026-06-01T12:00:00Z"));
        assert!(local_iso(i64::MAX).is_empty());
    }
}
