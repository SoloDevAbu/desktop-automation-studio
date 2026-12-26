//! Where schedules remember when they last ran: the `settings` table, one key per trigger.
//!
//! Without this an "every 24 hours" schedule would start counting from zero every time the
//! application starts, and never run on a computer that is restarted every day. Only schedules
//! whose next run is at least a minute away are kept (see [`das_triggers::MARK_MIN_GAP`]), so
//! this writes at most about once a minute per such schedule and usually far less.

use das_store::Store;
use das_triggers::{ScheduleMark, ScheduleMemory, TriggerKey};

/// Prefix of the settings keys; the rest is `<workflow id>/<node id>`.
pub const KEY_PREFIX: &str = "trigger.last_run.";

pub fn setting_key(key: &TriggerKey) -> String {
    format!("{KEY_PREFIX}{}/{}", key.workflow_id, key.node_id)
}

/// Keeps schedule marks in the application's database.
///
/// The manager calls this from its task. Each call is one statement on one small row, made when
/// a schedule is armed or a long schedule runs, so it uses the database directly rather than
/// going through a blocking thread: the order of "remember" and "forget" then always holds.
pub struct StoreMemory(pub Store);

impl ScheduleMemory for StoreMemory {
    fn load(&self, key: &TriggerKey) -> Option<ScheduleMark> {
        let name = setting_key(key);
        // A damaged value reads as nothing: the schedule then counts from now.
        self.0
            .call_blocking(move |db| Ok(db.setting::<ScheduleMark>(&name).ok().flatten()))
            .ok()
            .flatten()
    }

    fn save(&self, key: &TriggerKey, mark: &ScheduleMark) {
        let (name, mark) = (setting_key(key), mark.clone());
        // Not being able to remember costs a late run after the next restart, nothing more.
        let _ = self.0.call_blocking(move |db| db.set_setting(&name, &mark));
    }

    fn forget(&self, key: &TriggerKey) {
        let name = setting_key(key);
        let _ = self.0.call_blocking(move |db| db.remove_setting(&name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_are_kept_per_trigger_and_can_be_forgotten() {
        let store = Store::open_in_memory().expect("opens");
        let memory = StoreMemory(store.clone());
        let daily = TriggerKey::new("wf", "daily");
        let weekly = TriggerKey::new("wf", "weekly");
        assert_eq!(memory.load(&daily), None);

        let mark = ScheduleMark {
            plan: "\"interval\"|24|\"hours\"|".into(),
            at_ms: 1_780_000_000_000,
        };
        memory.save(&daily, &mark);
        assert_eq!(memory.load(&daily), Some(mark.clone()));
        assert_eq!(memory.load(&weekly), None);

        // Another handle on the same database (the next start of the application) sees it.
        assert_eq!(StoreMemory(store.clone()).load(&daily), Some(mark));

        memory.forget(&daily);
        assert_eq!(memory.load(&daily), None);
        memory.forget(&daily);

        // A damaged value never stops the application.
        store
            .call_blocking(|db| db.set_setting(&setting_key(&TriggerKey::new("wf", "x")), &42))
            .expect("writes");
        assert_eq!(memory.load(&TriggerKey::new("wf", "x")), None);
    }
}
