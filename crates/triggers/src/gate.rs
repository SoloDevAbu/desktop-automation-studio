//! Guard rails for triggered runs: overlap policy, a global concurrency cap and loop protection.
//!
//! The gate is pure bookkeeping. The manager offers it every fire and tells it when a run ends;
//! the gate answers whether to start a run now, hold it, or drop it.
//!
//! - **Overlap** (per trigger): what to do when the trigger fires while its previous run is
//!   still going. `Skip` drops the new fire, `Queue` keeps one (the newest) and runs it when the
//!   current run ends, `Parallel` runs it alongside.
//! - **Concurrency cap** (global): at most [`Limits::max_concurrent`] triggered runs at once.
//!   Further runs wait in line, in arrival order. Manual runs are not counted.
//! - **Rate limit** (per trigger): more than `rate_limit` fires within [`Limits::rate_window`]
//!   trips the trigger. A tripped trigger is refused until it is configured again, which the
//!   manager does when the workflow is saved or re-enabled.
//! - **Self-trigger chain** (folder watches): a file that first appeared while a run of the same
//!   trigger was in progress was probably written by that run. Each such generation adds one to
//!   the chain; a chain longer than [`Limits::max_chain`] trips the trigger. This catches a
//!   workflow that writes into the folder it watches even when it is slower than the rate limit,
//!   and it does not punish a burst of files copied in from outside, which all arrive before
//!   their runs start. A `rate_limit` of 0 turns both loop checks off for that trigger.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use serde_json::Value;

use crate::TriggerKey;

/// What to do when a trigger fires while its previous run is still going.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overlap {
    Skip,
    Queue,
    Parallel,
}

/// The per-trigger settings of the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guard {
    pub overlap: Overlap,
    /// Fires allowed per [`Limits::rate_window`]; 0 turns the limit off.
    pub rate_limit: u32,
}

/// Global limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Triggered runs that may be in progress at once.
    pub max_concurrent: usize,
    /// Runs that may wait for a free slot; fires beyond that are dropped.
    pub max_waiting: usize,
    /// Window of the per-trigger rate limit.
    pub rate_window: Duration,
    /// Longest chain of runs that each seem to have been caused by the one before.
    pub max_chain: u32,
    /// How long after a run ended a new file still counts as possibly written by it.
    pub chain_grace: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_concurrent: 4,
            max_waiting: 1_000,
            rate_window: Duration::from_secs(60),
            max_chain: 20,
            chain_grace: Duration::from_secs(2),
        }
    }
}

/// One event of one trigger, ready to start a run.
#[derive(Debug, Clone, PartialEq)]
pub struct Fire {
    pub key: TriggerKey,
    pub type_id: String,
    /// Becomes `{{ trigger }}` and the output of the trigger node.
    pub payload: Value,
    /// When the cause of this fire was first noticed (monotonic). Set by folder watches, where it
    /// is earlier than the fire itself by the quiet time; used for the self-trigger chain.
    pub seen_at: Option<Duration>,
}

/// Identifies a run the gate let through.
pub type RunId = u64;

/// Why a fire did not lead to a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dropped {
    /// The previous run is still going and the policy is `Skip`.
    Busy,
    /// Too many runs are already waiting for a free slot.
    LineFull,
    /// The trigger is tripped or not configured.
    Refused,
}

/// The gate's answer to a fire.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Start a run now; report its end with [`Gate::finished`].
    Start(RunId, Fire),
    /// Kept for later; it comes back from [`Gate::finished`].
    Held,
    Dropped(Dropped),
    /// Loop protection switched the trigger off. The message is for the user.
    Tripped(String),
}

struct Span {
    start: Duration,
    end: Option<Duration>,
    chain: u32,
}

struct Trigger {
    guard: Guard,
    /// Runs in progress or waiting in line.
    busy: u32,
    queued: Option<(Fire, u32)>,
    /// Times of recent fires, for the rate limit.
    recent: VecDeque<Duration>,
    /// Recent runs, for the self-trigger chain.
    spans: VecDeque<(RunId, Span)>,
    tripped: bool,
}

const SPANS_KEPT: usize = 64;

/// How many generations of runs lead up to a file first seen at `seen`.
///
/// A file that appeared while runs were in progress descends from the oldest generation among
/// them (the cautious guess, so files copied in during a long run do not climb quickly). A file
/// that appeared just after a run ended descends from that run. Any other file starts at zero.
fn chain_of(spans: &VecDeque<(RunId, Span)>, seen: Duration, grace: Duration) -> u32 {
    let during = spans
        .iter()
        .filter(|(_, span)| span.start <= seen && span.end.is_none_or(|end| seen <= end))
        .map(|(_, span)| span.chain)
        .min();
    let just_after = || {
        spans
            .iter()
            .filter(|(_, span)| {
                span.end
                    .is_some_and(|end| end < seen && seen <= end + grace)
            })
            .max_by_key(|(_, span)| span.end)
            .map(|(_, span)| span.chain)
    };
    during.or_else(just_after).map_or(0, |chain| chain + 1)
}

/// See the module documentation.
pub struct Gate {
    limits: Limits,
    triggers: HashMap<TriggerKey, Trigger>,
    /// Runs in progress.
    active: HashMap<RunId, TriggerKey>,
    /// Runs waiting for a free slot, oldest first.
    line: VecDeque<(Fire, u32)>,
    next_run: RunId,
}

impl Gate {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            triggers: HashMap::new(),
            active: HashMap::new(),
            line: VecDeque::new(),
            next_run: 1,
        }
    }

    /// Adds a trigger, or resets one: its history and a trip are forgotten. Runs of it that are
    /// still in progress keep counting against the concurrency cap.
    pub fn configure(&mut self, key: TriggerKey, guard: Guard) {
        self.forget_waiting(&key);
        let busy = self
            .active
            .values()
            .filter(|active| **active == key)
            .count();
        self.triggers.insert(
            key,
            Trigger {
                guard,
                busy: u32::try_from(busy).unwrap_or(u32::MAX),
                queued: None,
                recent: VecDeque::new(),
                spans: VecDeque::new(),
                tripped: false,
            },
        );
    }

    /// Removes a trigger and everything of it that has not started yet.
    pub fn remove(&mut self, key: &TriggerKey) {
        self.forget_waiting(key);
        self.triggers.remove(key);
    }

    fn forget_waiting(&mut self, key: &TriggerKey) {
        self.line.retain(|(fire, _)| fire.key != *key);
    }

    /// Runs in progress.
    pub fn running(&self) -> usize {
        self.active.len()
    }

    /// Runs waiting for a free slot.
    pub fn waiting(&self) -> usize {
        self.line.len()
    }

    /// Decides what happens with `fire` at monotonic time `now`.
    pub fn offer(&mut self, fire: Fire, now: Duration) -> Verdict {
        let limits = &self.limits;
        let Some(trigger) = self.triggers.get_mut(&fire.key) else {
            return Verdict::Dropped(Dropped::Refused);
        };
        if trigger.tripped {
            return Verdict::Dropped(Dropped::Refused);
        }

        if trigger.busy > 0 && trigger.guard.overlap == Overlap::Skip {
            return Verdict::Dropped(Dropped::Busy);
        }

        // Loop protection looks at every fire that would lead to a run.
        while trigger
            .recent
            .front()
            .is_some_and(|at| now.saturating_sub(*at) > limits.rate_window)
        {
            trigger.recent.pop_front();
        }
        trigger.recent.push_back(now);
        let limit = trigger.guard.rate_limit as usize;
        if limit > 0 && trigger.recent.len() > limit {
            trigger.tripped = true;
            trigger.queued = None;
            let message = format!(
                "Switched off: it fired more than {limit} times in {} seconds, which looks like \
                 a loop. Check the workflow, then save or re-enable it to switch the trigger \
                 back on. The safety limit can be raised in the trigger's settings.",
                limits.rate_window.as_secs()
            );
            self.forget_waiting(&fire.key);
            return Verdict::Tripped(message);
        }

        let chain = match fire.seen_at {
            Some(seen) if limit > 0 => chain_of(&trigger.spans, seen, limits.chain_grace),
            _ => 0,
        };
        if chain > limits.max_chain {
            trigger.tripped = true;
            trigger.queued = None;
            let message = format!(
                "Switched off: {chain} runs in a row were each started by a file that appeared \
                 during the run before, so the workflow seems to trigger itself (does it write \
                 into the folder it watches?). Fix the workflow, then save or re-enable it."
            );
            self.forget_waiting(&fire.key);
            return Verdict::Tripped(message);
        }

        if trigger.busy > 0 && trigger.guard.overlap == Overlap::Queue {
            trigger.queued = Some((fire, chain));
            return Verdict::Held;
        }
        self.admit(fire, chain, now)
    }

    /// Starts the run if a slot is free, otherwise puts it in line.
    fn admit(&mut self, fire: Fire, chain: u32, now: Duration) -> Verdict {
        if self.active.len() >= self.limits.max_concurrent {
            if self.line.len() >= self.limits.max_waiting {
                return Verdict::Dropped(Dropped::LineFull);
            }
            if let Some(trigger) = self.triggers.get_mut(&fire.key) {
                trigger.busy += 1;
            }
            self.line.push_back((fire, chain));
            return Verdict::Held;
        }
        if let Some(trigger) = self.triggers.get_mut(&fire.key) {
            trigger.busy += 1;
        }
        let (run, fire) = self.begin(fire, chain, now);
        Verdict::Start(run, fire)
    }

    /// Marks a run as in progress. The caller has already counted it in `busy`.
    fn begin(&mut self, fire: Fire, chain: u32, now: Duration) -> (RunId, Fire) {
        let run = self.next_run;
        self.next_run += 1;
        self.active.insert(run, fire.key.clone());
        if let Some(trigger) = self.triggers.get_mut(&fire.key) {
            if trigger.spans.len() == SPANS_KEPT {
                trigger.spans.pop_front();
            }
            let span = Span {
                start: now,
                end: None,
                chain,
            };
            trigger.spans.push_back((run, span));
        }
        (run, fire)
    }

    /// Records the end of a run and returns the runs that can start now.
    pub fn finished(&mut self, run: RunId, now: Duration) -> Vec<(RunId, Fire)> {
        let Some(key) = self.active.remove(&run) else {
            return Vec::new();
        };
        let mut next = None;
        if let Some(trigger) = self.triggers.get_mut(&key) {
            trigger.busy = trigger.busy.saturating_sub(1);
            if let Some((_, span)) = trigger.spans.iter_mut().find(|(id, _)| *id == run) {
                span.end = Some(now);
            }
            if trigger.busy == 0 {
                next = trigger.queued.take();
            }
        }

        let mut started = Vec::new();
        if let Some((fire, chain)) = next {
            // Goes to the back of the line if no slot is free, like any other run.
            if let Verdict::Start(run, fire) = self.admit(fire, chain, now) {
                started.push((run, fire));
            }
        }
        while self.active.len() < self.limits.max_concurrent {
            let Some((fire, chain)) = self.line.pop_front() else {
                break;
            };
            // Already counted in `busy` when it joined the line.
            started.push(self.begin(fire, chain, now));
        }
        started
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(node: &str) -> TriggerKey {
        TriggerKey::new("wf", node)
    }

    fn fire(node: &str, n: u64) -> Fire {
        Fire {
            key: key(node),
            type_id: "trigger.schedule".into(),
            payload: json!({ "n": n }),
            seen_at: None,
        }
    }

    fn file_fire(node: &str, seen_ms: u64) -> Fire {
        Fire {
            seen_at: Some(ms(seen_ms)),
            ..fire(node, seen_ms)
        }
    }

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn gate_with(node: &str, overlap: Overlap, rate_limit: u32) -> Gate {
        let mut gate = Gate::new(Limits::default());
        gate.configure(
            key(node),
            Guard {
                overlap,
                rate_limit,
            },
        );
        gate
    }

    fn started(verdict: Verdict) -> RunId {
        match verdict {
            Verdict::Start(run, _) => run,
            other => panic!("expected a start, got {other:?}"),
        }
    }

    #[test]
    fn skip_drops_fires_while_a_run_is_in_progress() {
        let mut gate = gate_with("a", Overlap::Skip, 0);
        let run = started(gate.offer(fire("a", 1), ms(0)));
        assert_eq!(
            gate.offer(fire("a", 2), ms(10)),
            Verdict::Dropped(Dropped::Busy)
        );
        assert!(gate.finished(run, ms(20)).is_empty());
        started(gate.offer(fire("a", 3), ms(30)));
    }

    #[test]
    fn queue_keeps_only_the_newest_fire() {
        let mut gate = gate_with("a", Overlap::Queue, 0);
        let run = started(gate.offer(fire("a", 1), ms(0)));
        assert_eq!(gate.offer(fire("a", 2), ms(10)), Verdict::Held);
        assert_eq!(gate.offer(fire("a", 3), ms(20)), Verdict::Held);
        let next = gate.finished(run, ms(30));
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].1.payload, json!({ "n": 3 }));
        assert!(gate.finished(next[0].0, ms(40)).is_empty());
        assert_eq!(gate.running(), 0);
    }

    #[test]
    fn parallel_runs_side_by_side_up_to_the_global_cap() {
        let limits = Limits {
            max_concurrent: 2,
            max_waiting: 2,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        let guard = Guard {
            overlap: Overlap::Parallel,
            rate_limit: 0,
        };
        gate.configure(key("a"), guard);
        gate.configure(key("b"), guard);

        let first = started(gate.offer(fire("a", 1), ms(0)));
        let second = started(gate.offer(fire("b", 2), ms(1)));
        assert_eq!(gate.offer(fire("a", 3), ms(2)), Verdict::Held);
        assert_eq!(gate.offer(fire("b", 4), ms(3)), Verdict::Held);
        assert_eq!(
            gate.offer(fire("a", 5), ms(4)),
            Verdict::Dropped(Dropped::LineFull)
        );
        assert_eq!((gate.running(), gate.waiting()), (2, 2));

        // A free slot goes to the oldest waiting run, whichever trigger it belongs to.
        let next = gate.finished(first, ms(10));
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].1.payload, json!({ "n": 3 }));
        let next = gate.finished(second, ms(11));
        assert_eq!(next[0].1.payload, json!({ "n": 4 }));
        assert_eq!((gate.running(), gate.waiting()), (2, 0));
    }

    #[test]
    fn a_waiting_run_counts_as_busy_for_skip() {
        let limits = Limits {
            max_concurrent: 1,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        gate.configure(
            key("a"),
            Guard {
                overlap: Overlap::Parallel,
                rate_limit: 0,
            },
        );
        gate.configure(
            key("b"),
            Guard {
                overlap: Overlap::Skip,
                rate_limit: 0,
            },
        );
        let run = started(gate.offer(fire("a", 1), ms(0)));
        assert_eq!(gate.offer(fire("b", 2), ms(1)), Verdict::Held);
        assert_eq!(
            gate.offer(fire("b", 3), ms(2)),
            Verdict::Dropped(Dropped::Busy)
        );
        let next = gate.finished(run, ms(3));
        assert_eq!(next[0].1.key, key("b"));
    }

    #[test]
    fn the_rate_limit_trips_the_trigger_until_it_is_configured_again() {
        let mut gate = gate_with("a", Overlap::Parallel, 3);
        for n in 0..3 {
            let run = started(gate.offer(fire("a", n), ms(n * 100)));
            gate.finished(run, ms(n * 100 + 1));
        }
        let Verdict::Tripped(message) = gate.offer(fire("a", 3), ms(400)) else {
            panic!("trips on the fourth fire inside the window");
        };
        assert!(
            message.contains("more than 3 times in 60 seconds"),
            "{message}"
        );
        assert_eq!(
            gate.offer(fire("a", 4), ms(500)),
            Verdict::Dropped(Dropped::Refused)
        );

        gate.configure(
            key("a"),
            Guard {
                overlap: Overlap::Parallel,
                rate_limit: 3,
            },
        );
        started(gate.offer(fire("a", 5), ms(600)));
    }

    #[test]
    fn fires_spread_over_time_do_not_trip_the_rate_limit() {
        let mut gate = gate_with("a", Overlap::Parallel, 3);
        for n in 0..50 {
            let at = ms(n * 25_000);
            let run = started(gate.offer(fire("a", n), at));
            gate.finished(run, at + ms(5));
        }
    }

    #[test]
    fn skipped_fires_do_not_count_towards_the_rate_limit() {
        let mut gate = gate_with("a", Overlap::Skip, 2);
        let run = started(gate.offer(fire("a", 0), ms(0)));
        for n in 1..100 {
            assert_eq!(
                gate.offer(fire("a", n), ms(n)),
                Verdict::Dropped(Dropped::Busy)
            );
        }
        gate.finished(run, ms(200));
        started(gate.offer(fire("a", 100), ms(300)));
    }

    #[test]
    fn a_workflow_that_feeds_itself_trips_the_chain_limit() {
        let limits = Limits {
            max_chain: 5,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        gate.configure(
            key("a"),
            Guard {
                overlap: Overlap::Parallel,
                rate_limit: 10_000,
            },
        );

        // Each run takes 100 ms and writes a file 50 ms in; the file fires 2 s later. Far too
        // slow for a rate limit, but every fire descends from the run before it.
        let mut at = 0;
        let mut verdict = gate.offer(file_fire("a", at), ms(at));
        let mut runs = 0;
        while let Verdict::Start(run, _) = verdict {
            runs += 1;
            assert!(runs < 50, "the chain limit never tripped");
            let written = at + 50;
            gate.finished(run, ms(at + 100));
            at += 2_050;
            verdict = gate.offer(file_fire("a", written), ms(at));
        }
        assert_eq!(
            runs, 6,
            "generations 0 to 5 run, the sixth descendant trips"
        );
        let Verdict::Tripped(message) = verdict else {
            panic!("trips, got {verdict:?}")
        };
        assert!(message.contains("trigger itself"), "{message}");
    }

    #[test]
    fn a_burst_of_files_from_outside_is_not_a_chain() {
        let limits = Limits {
            max_chain: 3,
            max_concurrent: 2,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        gate.configure(
            key("a"),
            Guard {
                overlap: Overlap::Parallel,
                rate_limit: 10_000,
            },
        );

        // 200 files copied in within 100 ms; their runs start 500 ms later, two at a time.
        let mut running = VecDeque::new();
        let mut done = 0;
        for n in 0..200_u64 {
            match gate.offer(file_fire("a", n / 2), ms(500 + n)) {
                Verdict::Start(run, _) => running.push_back(run),
                Verdict::Held => {}
                other => panic!("file {n}: {other:?}"),
            }
        }
        let mut at = 1_000;
        while let Some(run) = running.pop_front() {
            at += 10;
            done += 1;
            running.extend(gate.finished(run, ms(at)).into_iter().map(|(run, _)| run));
        }
        assert_eq!(done, 200);
    }

    #[test]
    fn removing_a_trigger_drops_what_has_not_started() {
        let limits = Limits {
            max_concurrent: 1,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        let guard = Guard {
            overlap: Overlap::Parallel,
            rate_limit: 0,
        };
        gate.configure(key("a"), guard);
        gate.configure(key("b"), guard);
        let run = started(gate.offer(fire("a", 1), ms(0)));
        assert_eq!(gate.offer(fire("b", 2), ms(1)), Verdict::Held);
        assert_eq!(gate.offer(fire("a", 3), ms(2)), Verdict::Held);
        gate.remove(&key("b"));
        assert_eq!(
            gate.offer(fire("b", 4), ms(3)),
            Verdict::Dropped(Dropped::Refused)
        );

        // The run of a removed or reconfigured trigger still occupies its slot until it ends.
        gate.configure(key("a"), guard);
        assert_eq!(gate.waiting(), 0);
        assert_eq!(gate.offer(fire("a", 5), ms(4)), Verdict::Held);
        let next = gate.finished(run, ms(5));
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].1.payload, json!({ "n": 5 }));
        // An unknown run id is ignored.
        assert!(gate.finished(999, ms(6)).is_empty());
    }
}
