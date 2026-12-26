//! Guard rails for triggered runs: overlap policy, concurrency caps, rate rules and loop
//! protection.
//!
//! The gate is pure bookkeeping. The manager offers it every fire and tells it when a run ends;
//! the gate answers whether to start a run now, hold it, or drop it.
//!
//! - **Overlap** (per trigger): what to do when the trigger fires while its previous run is
//!   still going. `Skip` drops the new fire, `Queue` keeps one (the newest) and runs it when the
//!   current run ends, `Parallel` runs it alongside.
//! - **Concurrency caps**: at most [`Limits::max_concurrent`] triggered runs at once, plus
//!   [`Limits::max_interactive`] for hotkeys, which have a pool of their own so that a key press
//!   never waits behind unrelated long runs. Further runs wait in line, in arrival order. Manual
//!   runs are not counted.
//! - **Waiting has an age limit** ([`Guard::max_wait`]): a hotkey or a scheduled run that could
//!   not start in time is dropped instead of starting when it no longer makes sense. Files wait
//!   as long as it takes: every file is processed.
//! - **Rate rule** (per trigger, [`RateRule`]): `Trip` switches the trigger off when it fires
//!   more often than allowed (hotkeys, app triggers). `Throttle` makes the excess wait its turn
//!   and never loses or refuses anything (folder watches: a big batch of files copied in from
//!   outside must all be processed). Schedules have no rate rule; their rate is their setting.
//! - **Self-trigger chain** (folder watches): a run reports the paths its steps produced. A file
//!   that fires the trigger, is among the paths a run of the same trigger reported, and appeared
//!   while that run was going (or just after) was made by that run. A chain of such generations
//!   longer than [`Limits::max_chain`] trips the trigger: the workflow feeds itself. Files that
//!   merely arrive while runs are going are never counted, however long the stream. A loop the
//!   gate cannot see (a script writing files without reporting them) is kept slow by the
//!   throttle instead.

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

/// What happens when a trigger fires very often. Counts are per [`Limits::rate_window`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateRule {
    Off,
    /// More fires than this switch the trigger off.
    Trip(u32),
    /// At most this many runs start per window; further fires wait.
    Throttle(u32),
}

/// Which concurrency cap a trigger's runs count against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pool {
    Shared,
    /// Started by the user's own hands (hotkeys).
    Interactive,
}

/// The per-trigger settings of the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guard {
    pub overlap: Overlap,
    pub rate: RateRule,
    pub pool: Pool,
    /// How long a fire may wait for a free slot before it is dropped. `None`: as long as needed.
    pub max_wait: Option<Duration>,
}

impl Guard {
    /// No rate rule, the shared pool, no age limit.
    pub fn plain(overlap: Overlap) -> Self {
        Self {
            overlap,
            rate: RateRule::Off,
            pool: Pool::Shared,
            max_wait: None,
        }
    }
}

/// Global limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Triggered runs that may be in progress at once (hotkeys not counted).
    pub max_concurrent: usize,
    /// Hotkey runs that may be in progress at once, on top of `max_concurrent`.
    pub max_interactive: usize,
    /// Fires that may wait; fires beyond that are dropped.
    pub max_waiting: usize,
    /// Window of the rate rules.
    pub rate_window: Duration,
    /// Longest chain of runs that were each started by a file the run before produced.
    pub max_chain: u32,
    /// How long after a run ended a file it reported still counts as made by it (file events
    /// arrive a little late).
    pub chain_grace: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_concurrent: 4,
            max_interactive: 4,
            max_waiting: 100_000,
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
    /// is earlier than the fire itself by the quiet time; used for the self-trigger chain
    /// together with the payload's `path`.
    pub seen_at: Option<Duration>,
}

/// Identifies a run the gate let through.
pub type RunId = u64;

/// Why a fire did not lead to a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dropped {
    /// The previous run is still going and the policy is `Skip`.
    Busy,
    /// Too many fires are already waiting.
    LineFull,
    /// The trigger is tripped or not configured.
    Refused,
}

/// The gate's answer to a fire.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Start a run now; report its end with [`Gate::finished`].
    Start(RunId, Fire),
    /// Kept for later; it comes back from [`Gate::finished`] or [`Gate::release`].
    Held,
    Dropped(Dropped),
    /// Loop protection switched the trigger off. The message is for the user.
    Tripped(String),
}

/// What changed when a run ended or time passed.
#[derive(Debug, Default, PartialEq)]
pub struct Progress {
    /// Runs to start now.
    pub started: Vec<(RunId, Fire)>,
    /// Fires that waited longer than their trigger allows and were dropped.
    pub expired: Vec<TriggerKey>,
    /// Triggers that loop protection switched off, with the message for the user.
    pub tripped: Vec<(TriggerKey, String)>,
}

/// Brings a path into the form paths are compared in: one separator, and no case on Windows.
pub fn path_key(path: &str) -> String {
    let unified = path.replace('\\', "/");
    let trimmed = unified.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_owned()
    }
}

/// A fire that has not started yet.
struct Waiting {
    fire: Fire,
    /// When it was offered.
    since: Duration,
}

/// A run of a folder watch, for the self-trigger chain.
struct RunRecord {
    id: RunId,
    /// The file that started it, and when that file was first noticed.
    cause: Option<(String, Duration)>,
    start: Duration,
    end: Option<Duration>,
    /// The run that made the file which started this one.
    parent: Option<RunId>,
}

struct Trigger {
    guard: Guard,
    /// Runs in progress or waiting.
    busy: u32,
    queued: Option<Waiting>,
    /// Fires held back by the throttle, oldest first.
    delayed: VecDeque<Waiting>,
    /// Times of recent fires (trip) or starts (throttle).
    recent: VecDeque<Duration>,
    runs: VecDeque<RunRecord>,
    /// Paths reported by runs of this trigger, and the latest run that reported each.
    made: HashMap<String, RunId>,
    made_order: VecDeque<String>,
    tripped: bool,
}

const RUNS_KEPT: usize = 256;
const MADE_KEPT: usize = 2_048;

impl Trigger {
    fn new(guard: Guard, busy: u32) -> Self {
        Self {
            guard,
            busy,
            queued: None,
            delayed: VecDeque::new(),
            recent: VecDeque::new(),
            runs: VecDeque::new(),
            made: HashMap::new(),
            made_order: VecDeque::new(),
            tripped: false,
        }
    }

    fn run(&self, id: RunId) -> Option<&RunRecord> {
        self.runs.iter().find(|run| run.id == id)
    }

    /// Whether a file first noticed at `seen` can have been made by `run`.
    fn within(run: &RunRecord, seen: Duration, grace: Duration) -> bool {
        run.start <= seen && run.end.is_none_or(|end| seen <= end + grace)
    }

    /// The run that made the file `path`, noticed at `seen`, if a run reported it.
    fn maker(&self, path: &str, seen: Duration, grace: Duration) -> Option<RunId> {
        let id = *self.made.get(path)?;
        self.run(id)
            .filter(|run| Self::within(run, seen, grace))
            .map(|run| run.id)
    }

    /// How many generations of runs lead up to `run`.
    fn depth(&self, mut run: Option<RunId>, limit: u32) -> u32 {
        let mut depth = 0;
        while let Some(id) = run {
            depth += 1;
            if depth > limit {
                break;
            }
            run = self.run(id).and_then(|record| record.parent);
        }
        depth
    }

    fn forget_old_fires(&mut self, now: Duration, window: Duration) {
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_sub(*at) >= window)
        {
            self.recent.pop_front();
        }
    }

    fn remember_made(&mut self, path: String, run: RunId) {
        if self.made.insert(path.clone(), run).is_none() {
            self.made_order.push_back(path);
            if self.made_order.len() > MADE_KEPT
                && let Some(oldest) = self.made_order.pop_front()
            {
                self.made.remove(&oldest);
            }
        }
    }
}

fn cause_of(fire: &Fire) -> Option<(String, Duration)> {
    let seen = fire.seen_at?;
    let path = fire.payload.get("path")?.as_str()?;
    Some((path_key(path), seen))
}

fn chain_message(chain: u32) -> String {
    format!(
        "Switched off: {chain} runs in a row were each started by a file the run before it \
         produced, so the workflow triggers itself (does it write into the folder it watches?). \
         Fix the workflow, then save or re-enable it."
    )
}

const POOLS: usize = 2;

fn pool_index(pool: Pool) -> usize {
    match pool {
        Pool::Shared => 0,
        Pool::Interactive => 1,
    }
}

/// See the module documentation.
pub struct Gate {
    limits: Limits,
    triggers: HashMap<TriggerKey, Trigger>,
    /// Runs in progress, with the pool each occupies.
    active: HashMap<RunId, (TriggerKey, usize)>,
    in_pool: [usize; POOLS],
    /// Fires waiting for a free slot, oldest first, per pool.
    lines: [VecDeque<Waiting>; POOLS],
    /// The earliest moment a waiting fire may become too old, if any can. May be stale (early).
    next_expiry: Option<Duration>,
    next_run: RunId,
}

impl Gate {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            triggers: HashMap::new(),
            active: HashMap::new(),
            in_pool: [0; POOLS],
            lines: [VecDeque::new(), VecDeque::new()],
            next_expiry: None,
            next_run: 1,
        }
    }

    fn capacity(&self, pool: usize) -> usize {
        if pool == 0 {
            self.limits.max_concurrent
        } else {
            self.limits.max_interactive
        }
    }

    /// Adds a trigger, or resets one: its history and a trip are forgotten. Runs of it that are
    /// still in progress keep counting against the concurrency cap.
    pub fn configure(&mut self, key: TriggerKey, guard: Guard) {
        self.forget_waiting(&key);
        let busy = self
            .active
            .values()
            .filter(|(active, _)| *active == key)
            .count();
        let busy = u32::try_from(busy).unwrap_or(u32::MAX);
        self.triggers.insert(key, Trigger::new(guard, busy));
    }

    /// Removes a trigger and everything of it that has not started yet.
    pub fn remove(&mut self, key: &TriggerKey) {
        self.forget_waiting(key);
        self.triggers.remove(key);
    }

    fn forget_waiting(&mut self, key: &TriggerKey) {
        for line in &mut self.lines {
            line.retain(|waiting| waiting.fire.key != *key);
        }
    }

    fn trip(&mut self, key: &TriggerKey) {
        if let Some(trigger) = self.triggers.get_mut(key) {
            trigger.tripped = true;
            trigger.queued = None;
            trigger.delayed.clear();
            let running = self.active.values().filter(|(k, _)| k == key).count();
            trigger.busy = u32::try_from(running).unwrap_or(u32::MAX);
        }
        self.forget_waiting(key);
    }

    /// Runs in progress.
    pub fn running(&self) -> usize {
        self.active.len()
    }

    /// Fires waiting for a free slot or for the throttle.
    pub fn waiting(&self) -> usize {
        let delayed: usize = self.triggers.values().map(|t| t.delayed.len()).sum();
        self.lines.iter().map(VecDeque::len).sum::<usize>() + delayed
    }

    fn note_expiry(&mut self, key: &TriggerKey, since: Duration) {
        if let Some(max_wait) = self.triggers.get(key).and_then(|t| t.guard.max_wait) {
            let at = since + max_wait;
            self.next_expiry = Some(self.next_expiry.map_or(at, |next| next.min(at)));
        }
    }

    /// Decides what happens with `fire` at monotonic time `now`.
    pub fn offer(&mut self, fire: Fire, now: Duration) -> Verdict {
        let limits = self.limits.clone();
        let Some(trigger) = self.triggers.get_mut(&fire.key) else {
            return Verdict::Dropped(Dropped::Refused);
        };
        if trigger.tripped {
            return Verdict::Dropped(Dropped::Refused);
        }
        if trigger.busy > 0 && trigger.guard.overlap == Overlap::Skip {
            return Verdict::Dropped(Dropped::Busy);
        }

        // A file a run of this trigger produced, generation after generation.
        if let Some((path, seen)) = cause_of(&fire) {
            let maker = trigger.maker(&path, seen, limits.chain_grace);
            let chain = trigger.depth(maker, limits.max_chain + 1);
            if chain > limits.max_chain {
                self.trip(&fire.key);
                return Verdict::Tripped(chain_message(chain));
            }
        }

        trigger.forget_old_fires(now, limits.rate_window);
        if let RateRule::Trip(limit) = trigger.guard.rate {
            trigger.recent.push_back(now);
            if trigger.recent.len() > limit as usize {
                self.trip(&fire.key);
                return Verdict::Tripped(format!(
                    "Switched off: it fired more than {limit} times in {} seconds, which looks \
                     like a loop. Check the workflow, then save or re-enable it to switch the \
                     trigger back on. The safety limit can be raised in the trigger's settings.",
                    limits.rate_window.as_secs()
                ));
            }
        }

        if trigger.busy > 0 && trigger.guard.overlap == Overlap::Queue {
            let key = fire.key.clone();
            trigger.queued = Some(Waiting { fire, since: now });
            self.note_expiry(&key, now);
            return Verdict::Held;
        }

        if let RateRule::Throttle(limit) = trigger.guard.rate {
            if !trigger.delayed.is_empty() || trigger.recent.len() >= limit as usize {
                if trigger.delayed.len() >= limits.max_waiting {
                    return Verdict::Dropped(Dropped::LineFull);
                }
                trigger.busy += 1;
                trigger.delayed.push_back(Waiting { fire, since: now });
                return Verdict::Held;
            }
            trigger.recent.push_back(now);
        }
        trigger.busy += 1;
        self.admit(Waiting { fire, since: now }, now)
    }

    /// Starts the run if a slot is free, otherwise puts it in line. The caller has counted it in
    /// `busy`.
    fn admit(&mut self, waiting: Waiting, now: Duration) -> Verdict {
        let key = waiting.fire.key.clone();
        let pool = self
            .triggers
            .get(&key)
            .map_or(0, |trigger| pool_index(trigger.guard.pool));
        if self.in_pool[pool] >= self.capacity(pool) {
            if self.lines[pool].len() >= self.limits.max_waiting {
                if let Some(trigger) = self.triggers.get_mut(&key) {
                    trigger.busy = trigger.busy.saturating_sub(1);
                }
                return Verdict::Dropped(Dropped::LineFull);
            }
            self.note_expiry(&key, waiting.since);
            self.lines[pool].push_back(waiting);
            return Verdict::Held;
        }
        let (run, fire) = self.begin(waiting.fire, pool, now);
        Verdict::Start(run, fire)
    }

    /// Marks a run as in progress.
    fn begin(&mut self, fire: Fire, pool: usize, now: Duration) -> (RunId, Fire) {
        let run = self.next_run;
        self.next_run += 1;
        self.active.insert(run, (fire.key.clone(), pool));
        self.in_pool[pool] += 1;
        let grace = self.limits.chain_grace;
        if let Some(trigger) = self.triggers.get_mut(&fire.key)
            && let Some((path, seen)) = cause_of(&fire)
        {
            let parent = trigger.maker(&path, seen, grace);
            if trigger.runs.len() == RUNS_KEPT {
                trigger.runs.pop_front();
            }
            trigger.runs.push_back(RunRecord {
                id: run,
                cause: Some((path, seen)),
                start: now,
                end: None,
                parent,
            });
        }
        (run, fire)
    }

    /// Whether `waiting` has waited longer than its trigger allows.
    fn too_old(&self, waiting: &Waiting, now: Duration) -> bool {
        self.triggers
            .get(&waiting.fire.key)
            .and_then(|trigger| trigger.guard.max_wait)
            .is_some_and(|max_wait| now.saturating_sub(waiting.since) > max_wait)
    }

    /// Records the end of a run. `produced` are the paths its steps reported.
    pub fn finished(&mut self, run: RunId, produced: &[String], now: Duration) -> Progress {
        let mut progress = Progress::default();
        let Some((key, pool)) = self.active.remove(&run) else {
            return progress;
        };
        self.in_pool[pool] = self.in_pool[pool].saturating_sub(1);
        let limits = self.limits.clone();

        let mut next = None;
        let mut longest = 0;
        if let Some(trigger) = self.triggers.get_mut(&key) {
            trigger.busy = trigger.busy.saturating_sub(1);
            let mut span = None;
            if let Some(record) = trigger.runs.iter_mut().find(|record| record.id == run) {
                record.end = Some(now);
                span = Some(record.start);
            }
            if let Some(start) = span {
                let produced: Vec<String> = produced.iter().map(|path| path_key(path)).collect();
                // Runs that were started by one of these files while this run was going: now it
                // is known who made their file.
                let mut children = Vec::new();
                for record in &trigger.runs {
                    let Some((path, seen)) = &record.cause else {
                        continue;
                    };
                    if record.id == run
                        || !produced.contains(path)
                        || *seen < start
                        || *seen > now + limits.chain_grace
                    {
                        continue;
                    }
                    // The latest maker wins: with parallel runs several may report one path.
                    let later = record
                        .parent
                        .and_then(|parent| trigger.run(parent))
                        .is_none_or(|parent| parent.start < start);
                    if later {
                        children.push(record.id);
                    }
                }
                for child in &children {
                    if let Some(record) = trigger.runs.iter_mut().find(|r| r.id == *child) {
                        record.parent = Some(run);
                    }
                }
                for path in produced {
                    trigger.remember_made(path, run);
                }
                longest = children
                    .iter()
                    .map(|child| trigger.depth(Some(*child), limits.max_chain + 2) - 1)
                    .max()
                    .unwrap_or(0);
            }
            if trigger.busy == 0 {
                next = trigger.queued.take();
            }
        }

        if longest > limits.max_chain {
            self.trip(&key);
            progress.tripped.push((key, chain_message(longest)));
        } else if let Some(waiting) = next {
            if self.too_old(&waiting, now) {
                progress.expired.push(waiting.fire.key);
            } else {
                if let Some(trigger) = self.triggers.get_mut(&waiting.fire.key) {
                    trigger.busy += 1;
                }
                // Goes to the back of the line if no slot is free, like any other run.
                if let Verdict::Start(run, fire) = self.admit(waiting, now) {
                    progress.started.push((run, fire));
                }
            }
        }
        self.fill(now, &mut progress);
        progress
    }

    /// Gives free slots to the fires in line, dropping those that waited too long.
    fn fill(&mut self, now: Duration, progress: &mut Progress) {
        for pool in 0..POOLS {
            while self.in_pool[pool] < self.capacity(pool) {
                let Some(waiting) = self.lines[pool].pop_front() else {
                    break;
                };
                if self.too_old(&waiting, now) {
                    self.expire(waiting, progress);
                    continue;
                }
                progress.started.push(self.begin(waiting.fire, pool, now));
            }
        }
    }

    fn expire(&mut self, waiting: Waiting, progress: &mut Progress) {
        if let Some(trigger) = self.triggers.get_mut(&waiting.fire.key) {
            trigger.busy = trigger.busy.saturating_sub(1);
        }
        progress.expired.push(waiting.fire.key);
    }

    /// When [`Gate::release`] has something to do next (monotonic); `None` if nothing waits on
    /// time.
    pub fn next_release(&self) -> Option<Duration> {
        let throttled = self
            .triggers
            .values()
            .filter(|trigger| !trigger.delayed.is_empty())
            .filter_map(|trigger| trigger.recent.front())
            .map(|oldest| *oldest + self.limits.rate_window)
            .min();
        [throttled, self.next_expiry].into_iter().flatten().min()
    }

    /// Lets time pass: throttled fires whose turn has come start, and fires that waited too long
    /// are dropped.
    pub fn release(&mut self, now: Duration) -> Progress {
        let mut progress = Progress::default();

        if self.next_expiry.is_some_and(|at| at <= now) {
            let mut soonest: Option<Duration> = None;
            for pool in 0..POOLS {
                let line = std::mem::take(&mut self.lines[pool]);
                for waiting in line {
                    let max_wait = self
                        .triggers
                        .get(&waiting.fire.key)
                        .and_then(|trigger| trigger.guard.max_wait);
                    match max_wait {
                        Some(max_wait) if now.saturating_sub(waiting.since) > max_wait => {
                            self.expire(waiting, &mut progress);
                        }
                        Some(max_wait) => {
                            let at = waiting.since + max_wait;
                            soonest = Some(soonest.map_or(at, |s| s.min(at)));
                            self.lines[pool].push_back(waiting);
                        }
                        None => self.lines[pool].push_back(waiting),
                    }
                }
            }
            for (key, trigger) in &mut self.triggers {
                let Some(max_wait) = trigger.guard.max_wait else {
                    continue;
                };
                match &trigger.queued {
                    Some(waiting) if now.saturating_sub(waiting.since) > max_wait => {
                        trigger.queued = None;
                        progress.expired.push(key.clone());
                    }
                    Some(waiting) => {
                        let at = waiting.since + max_wait;
                        soonest = Some(soonest.map_or(at, |s| s.min(at)));
                    }
                    None => {}
                }
            }
            // Strictly later than now, so the caller's timer always moves on.
            self.next_expiry = soonest.map(|at| at.max(now + Duration::from_millis(1)));
        }

        let window = self.limits.rate_window;
        let keys: Vec<TriggerKey> = self
            .triggers
            .iter()
            .filter(|(_, trigger)| !trigger.delayed.is_empty())
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            while let Some(trigger) = self.triggers.get_mut(&key) {
                trigger.forget_old_fires(now, window);
                let RateRule::Throttle(limit) = trigger.guard.rate else {
                    break;
                };
                if trigger.recent.len() >= limit as usize {
                    break;
                }
                let Some(waiting) = trigger.delayed.pop_front() else {
                    break;
                };
                trigger.recent.push_back(now);
                // Already counted in `busy` when it was held back.
                if let Verdict::Start(run, fire) = self.admit(waiting, now) {
                    progress.started.push((run, fire));
                }
            }
        }
        progress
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

    /// A folder-watch fire for `path`, first noticed at `seen_ms`.
    fn file_fire(node: &str, path: &str, seen_ms: u64) -> Fire {
        Fire {
            key: key(node),
            type_id: "trigger.file_watch".into(),
            payload: json!({ "path": path }),
            seen_at: Some(ms(seen_ms)),
        }
    }

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn secs(value: u64) -> Duration {
        Duration::from_secs(value)
    }

    fn guard(overlap: Overlap, rate: RateRule) -> Guard {
        Guard {
            rate,
            ..Guard::plain(overlap)
        }
    }

    fn gate_with(node: &str, overlap: Overlap, rate: RateRule) -> Gate {
        let mut gate = Gate::new(Limits::default());
        gate.configure(key(node), guard(overlap, rate));
        gate
    }

    fn started(verdict: Verdict) -> RunId {
        match verdict {
            Verdict::Start(run, _) => run,
            other => panic!("expected a start, got {other:?}"),
        }
    }

    fn done(gate: &mut Gate, run: RunId, at: Duration) -> Vec<(RunId, Fire)> {
        let progress = gate.finished(run, &[], at);
        assert!(progress.tripped.is_empty() && progress.expired.is_empty());
        progress.started
    }

    fn done_with(gate: &mut Gate, run: RunId, produced: &[String], at: Duration) {
        let progress = gate.finished(run, produced, at);
        assert_eq!(progress.tripped, Vec::new());
    }

    #[test]
    fn skip_drops_fires_while_a_run_is_in_progress() {
        let mut gate = gate_with("a", Overlap::Skip, RateRule::Off);
        let run = started(gate.offer(fire("a", 1), ms(0)));
        assert_eq!(
            gate.offer(fire("a", 2), ms(10)),
            Verdict::Dropped(Dropped::Busy)
        );
        assert!(done(&mut gate, run, ms(20)).is_empty());
        started(gate.offer(fire("a", 3), ms(30)));
    }

    #[test]
    fn queue_keeps_only_the_newest_fire() {
        let mut gate = gate_with("a", Overlap::Queue, RateRule::Off);
        let run = started(gate.offer(fire("a", 1), ms(0)));
        assert_eq!(gate.offer(fire("a", 2), ms(10)), Verdict::Held);
        assert_eq!(gate.offer(fire("a", 3), ms(20)), Verdict::Held);
        let next = done(&mut gate, run, ms(30));
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].1.payload, json!({ "n": 3 }));
        assert!(done(&mut gate, next[0].0, ms(40)).is_empty());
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
        gate.configure(key("a"), Guard::plain(Overlap::Parallel));
        gate.configure(key("b"), Guard::plain(Overlap::Parallel));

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
        let next = done(&mut gate, first, ms(10));
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].1.payload, json!({ "n": 3 }));
        let next = done(&mut gate, second, ms(11));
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
        gate.configure(key("a"), Guard::plain(Overlap::Parallel));
        gate.configure(key("b"), Guard::plain(Overlap::Skip));
        let run = started(gate.offer(fire("a", 1), ms(0)));
        assert_eq!(gate.offer(fire("b", 2), ms(1)), Verdict::Held);
        assert_eq!(
            gate.offer(fire("b", 3), ms(2)),
            Verdict::Dropped(Dropped::Busy)
        );
        let next = done(&mut gate, run, ms(3));
        assert_eq!(next[0].1.key, key("b"));
    }

    #[test]
    fn the_trip_rule_switches_the_trigger_off_until_it_is_configured_again() {
        let mut gate = gate_with("a", Overlap::Parallel, RateRule::Trip(3));
        for n in 0..3 {
            let run = started(gate.offer(fire("a", n), ms(n * 100)));
            done(&mut gate, run, ms(n * 100 + 1));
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

        gate.configure(key("a"), guard(Overlap::Parallel, RateRule::Trip(3)));
        started(gate.offer(fire("a", 5), ms(600)));
    }

    #[test]
    fn fires_spread_over_time_do_not_trip() {
        let mut gate = gate_with("a", Overlap::Parallel, RateRule::Trip(3));
        for n in 0..50 {
            let at = ms(n * 25_000);
            let run = started(gate.offer(fire("a", n), at));
            done(&mut gate, run, at + ms(5));
        }
    }

    /// Review finding 3: a fire exactly one window old no longer counts, so a trigger that fires
    /// exactly as often as its limit allows keeps running.
    #[test]
    fn firing_exactly_at_the_limit_never_trips() {
        let mut gate = gate_with("a", Overlap::Skip, RateRule::Trip(60));
        for second in 0..600 {
            let run = started(gate.offer(fire("a", second), secs(second)));
            done(&mut gate, run, secs(second) + ms(100));
        }
    }

    #[test]
    fn skipped_fires_do_not_count_towards_the_trip_rule() {
        let mut gate = gate_with("a", Overlap::Skip, RateRule::Trip(2));
        let run = started(gate.offer(fire("a", 0), ms(0)));
        for n in 1..100 {
            assert_eq!(
                gate.offer(fire("a", n), ms(n)),
                Verdict::Dropped(Dropped::Busy)
            );
        }
        done(&mut gate, run, ms(200));
        started(gate.offer(fire("a", 100), ms(300)));
    }

    /// Review finding 2: a batch far larger than the limit is slowed down, never refused.
    #[test]
    fn the_throttle_spreads_a_big_batch_and_loses_nothing() {
        let mut gate = gate_with("a", Overlap::Parallel, RateRule::Throttle(120));
        let mut running = VecDeque::new();
        let mut held = 0;
        for n in 0..500_u64 {
            let name = format!("/in/{n}.jpg");
            match gate.offer(file_fire("a", &name, n), ms(500 + n)) {
                Verdict::Start(run, _) => running.push_back(run),
                Verdict::Held => held += 1,
                other => panic!("file {n}: {other:?}"),
            }
        }
        // Four run at once, 116 more of the first minute's allowance wait for a slot, the rest
        // wait for the next minutes.
        assert_eq!((running.len(), held), (4, 496));
        assert_eq!(gate.waiting(), 496);

        let mut finished = 0;
        let mut at = ms(1_000);
        let mut windows = 0;
        while finished < 500 {
            while let Some(run) = running.pop_front() {
                at += ms(10);
                finished += 1;
                running.extend(done(&mut gate, run, at).into_iter().map(|(run, _)| run));
            }
            if finished < 500 {
                let due = gate
                    .next_release()
                    .expect("the rest waits for the throttle");
                assert!(due > at, "nothing is due before time passes");
                // A little later, so the whole of the last burst has left the window.
                at = due + secs(1);
                windows += 1;
                let progress = gate.release(at);
                assert!(progress.expired.is_empty() && progress.tripped.is_empty());
                running.extend(progress.started.into_iter().map(|(run, _)| run));
                assert!(!running.is_empty(), "time passing lets runs start");
            }
        }
        assert_eq!((gate.running(), gate.waiting()), (0, 0));
        assert_eq!(windows, 4, "120 a minute: 500 files take four more windows");
        assert_eq!(gate.next_release(), None);
    }

    #[test]
    fn a_batch_below_the_throttle_all_starts_at_once() {
        let limits = Limits {
            max_concurrent: 1_000,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        gate.configure(key("a"), guard(Overlap::Parallel, RateRule::Throttle(600)));
        for n in 0..500_u64 {
            started(gate.offer(file_fire("a", &format!("/in/{n}"), n), ms(500 + n)));
        }
        assert_eq!(gate.running(), 500);
    }

    /// Review finding 1: files arriving from outside while runs are going are not a chain,
    /// however long the stream lasts.
    #[test]
    fn a_steady_stream_from_outside_is_never_a_chain() {
        let mut gate = gate_with("a", Overlap::Parallel, RateRule::Throttle(600));
        let mut previous: Option<(RunId, String)> = None;
        for n in 0..100_u64 {
            // File n appears at n seconds and fires half a second later; its run takes one
            // second and moves the file to an archive. So every file appears while the run for
            // the file before it is still going.
            let seen = n * 1_000;
            let offered = seen + 500;
            if let Some((run, moved_to)) = previous.take() {
                done_with(&mut gate, run, &[moved_to], ms(offered));
            }
            let path = format!("/in/{n}.csv");
            let run = started(gate.offer(file_fire("a", &path, seen), ms(offered)));
            previous = Some((run, format!("/archive/{n}.csv")));
        }
    }

    #[test]
    fn a_workflow_that_feeds_itself_trips_the_chain_limit() {
        let limits = Limits {
            max_chain: 5,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        gate.configure(key("a"), guard(Overlap::Parallel, RateRule::Throttle(600)));

        // Each run takes 100 ms and writes a new file into the watched folder 50 ms in; that
        // file fires 2 s later. Far too slow for any rate rule, but every fire was produced by
        // the run before it.
        let mut at = 0;
        let mut verdict = gate.offer(file_fire("a", "/in/0", at), ms(at));
        let mut runs = 0;
        while let Verdict::Start(run, _) = verdict {
            runs += 1;
            assert!(runs < 50, "the chain limit never tripped");
            let written = at + 50;
            let path = format!("/in/{runs}");
            done_with(&mut gate, run, std::slice::from_ref(&path), ms(at + 100));
            at += 2_050;
            verdict = gate.offer(file_fire("a", &path, written), ms(at));
        }
        assert_eq!(
            runs, 6,
            "generations 0 to 5 run, the sixth descendant trips"
        );
        let Verdict::Tripped(message) = verdict else {
            panic!("trips, got {verdict:?}")
        };
        assert!(message.contains("triggers itself"), "{message}");
        assert_eq!(
            gate.offer(file_fire("a", "/in/x", at), ms(at)),
            Verdict::Dropped(Dropped::Refused)
        );
    }

    /// The file a long run wrote fires while that run is still going; who made it is only known
    /// when the run ends.
    #[test]
    fn a_slow_workflow_that_feeds_itself_trips_when_its_runs_end() {
        let limits = Limits {
            max_chain: 3,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        gate.configure(key("a"), guard(Overlap::Parallel, RateRule::Throttle(600)));

        // Run n starts at n seconds, writes `/in/{n+1}` at once and ends 1.5 s later. The file
        // fires one second after it was written, so run n+1 starts before run n has ended.
        let mut previous: Option<RunId> = None;
        let mut tripped = None;
        for n in 0..20_u64 {
            let at = n * 1_000;
            let seen = at.saturating_sub(1_000);
            let run = started(gate.offer(file_fire("a", &format!("/in/{n}"), seen), ms(at)));
            if let Some(parent) = previous.replace(run) {
                let progress = gate.finished(parent, &[format!("/in/{n}")], ms(at + 500));
                if let Some((key, message)) = progress.tripped.into_iter().next() {
                    tripped = Some((n, key, message));
                    break;
                }
            }
        }
        let (generation, tripped_key, message) = tripped.expect("the chain limit trips");
        assert_eq!(tripped_key, key("a"));
        assert!(message.contains("triggers itself"), "{message}");
        assert_eq!(generation, 4, "generations 0 to 3 may run");
    }

    #[test]
    fn a_file_that_only_shares_its_name_with_an_old_output_is_not_a_chain_link() {
        let limits = Limits {
            max_chain: 0,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        gate.configure(key("a"), Guard::plain(Overlap::Parallel));
        let run = started(gate.offer(file_fire("a", "/in/a", 0), ms(500)));
        done_with(&mut gate, run, &["/in/out.txt".to_owned()], ms(1_000));
        // Someone else writes a file of that name a minute later.
        started(gate.offer(file_fire("a", "/in/out.txt", 60_000), ms(60_500)));
    }

    #[test]
    fn paths_are_compared_the_way_the_file_system_does() {
        assert_eq!(path_key("C:\\in\\a.txt"), path_key("C:/in/a.txt"));
        assert_eq!(path_key("/in/folder/"), path_key("/in/folder"));
        assert_eq!(path_key("/In/A") == path_key("/in/a"), cfg!(windows));
    }

    fn hotkey_guard() -> Guard {
        Guard {
            overlap: Overlap::Skip,
            rate: RateRule::Trip(60),
            pool: Pool::Interactive,
            max_wait: Some(secs(10)),
        }
    }

    /// Review finding 8: a hotkey does not wait behind unrelated long runs.
    #[test]
    fn a_hotkey_starts_at_once_while_every_shared_slot_is_taken() {
        let mut gate = Gate::new(Limits::default());
        gate.configure(key("files"), Guard::plain(Overlap::Parallel));
        gate.configure(key("hotkey"), hotkey_guard());
        for n in 0..6 {
            let _ = gate.offer(fire("files", n), ms(n));
        }
        assert_eq!((gate.running(), gate.waiting()), (4, 2));
        started(gate.offer(fire("hotkey", 1), ms(100)));
        assert_eq!((gate.running(), gate.waiting()), (5, 2));
    }

    /// Review finding 8: a key press that could not start within its age limit is dropped, not
    /// started minutes later.
    #[test]
    fn a_hotkey_that_waited_too_long_is_dropped() {
        let mut gate = Gate::new(Limits {
            max_interactive: 2,
            ..Limits::default()
        });
        for node in ["h1", "h2", "h3"] {
            gate.configure(key(node), hotkey_guard());
        }
        let first = started(gate.offer(fire("h1", 1), ms(0)));
        let _second = started(gate.offer(fire("h2", 2), ms(0)));
        assert_eq!(gate.offer(fire("h3", 3), secs(1)), Verdict::Held);
        assert_eq!(gate.next_release(), Some(secs(11)));

        // Still young enough at 11 s exactly; a slot that frees up in time would be used.
        assert_eq!(gate.release(secs(11)), Progress::default());
        assert_eq!(gate.waiting(), 1);

        let progress = gate.release(secs(11) + ms(1));
        assert_eq!(progress.expired, vec![key("h3")]);
        assert!(progress.started.is_empty());
        assert_eq!(gate.waiting(), 0);
        assert_eq!(gate.next_release(), None);

        // The slot frees twenty minutes later: nothing starts, and the key works again.
        assert_eq!(gate.finished(first, &[], secs(1_200)), Progress::default());
        started(gate.offer(fire("h3", 4), secs(1_201)));
    }

    #[test]
    fn a_waiting_run_that_is_too_old_when_a_slot_frees_is_dropped_then() {
        let limits = Limits {
            max_concurrent: 1,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        gate.configure(key("long"), Guard::plain(Overlap::Parallel));
        let schedule = Guard {
            max_wait: Some(secs(300)),
            ..Guard::plain(Overlap::Skip)
        };
        gate.configure(key("s1"), schedule);
        gate.configure(key("s2"), schedule);
        let run = started(gate.offer(fire("long", 0), ms(0)));
        assert_eq!(gate.offer(fire("s1", 1), secs(10)), Verdict::Held);
        assert_eq!(gate.offer(fire("s2", 2), secs(200)), Verdict::Held);

        // Nobody called `release` in between: the age is checked again when the slot frees.
        let progress = gate.finished(run, &[], secs(400));
        assert_eq!(progress.expired, vec![key("s1")]);
        assert_eq!(progress.started.len(), 1);
        assert_eq!(progress.started[0].1.key, key("s2"));
        // The dropped fire no longer makes its trigger look busy.
        let run = progress.started[0].0;
        assert_eq!(gate.offer(fire("s1", 3), secs(401)), Verdict::Held);
        let progress = gate.finished(run, &[], secs(402));
        assert_eq!(progress.started[0].1.key, key("s1"));
    }

    #[test]
    fn a_queued_fire_has_the_same_age_limit() {
        let mut gate = Gate::new(Limits::default());
        gate.configure(
            key("a"),
            Guard {
                max_wait: Some(secs(60)),
                ..Guard::plain(Overlap::Queue)
            },
        );
        let run = started(gate.offer(fire("a", 1), ms(0)));
        assert_eq!(gate.offer(fire("a", 2), secs(5)), Verdict::Held);
        let progress = gate.finished(run, &[], secs(70));
        assert_eq!(progress.expired, vec![key("a")]);
        assert!(progress.started.is_empty());
    }

    #[test]
    fn files_wait_as_long_as_it_takes() {
        let limits = Limits {
            max_concurrent: 1,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        gate.configure(key("a"), Guard::plain(Overlap::Parallel));
        let run = started(gate.offer(fire("a", 1), ms(0)));
        assert_eq!(gate.offer(fire("a", 2), ms(1)), Verdict::Held);
        assert_eq!(gate.next_release(), None);
        let next = done(&mut gate, run, secs(86_400));
        assert_eq!(next.len(), 1);
    }

    #[test]
    fn removing_a_trigger_drops_what_has_not_started() {
        let limits = Limits {
            max_concurrent: 1,
            ..Limits::default()
        };
        let mut gate = Gate::new(limits);
        let guard = Guard::plain(Overlap::Parallel);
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
        let next = done(&mut gate, run, ms(5));
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].1.payload, json!({ "n": 5 }));
        // An unknown run id is ignored.
        assert_eq!(gate.finished(999, &[], ms(6)), Progress::default());
    }
}
