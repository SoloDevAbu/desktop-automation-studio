//! The app-launch trigger: notices when a program starts or exits.
//!
//! # Why this one polls
//!
//! No desktop OS offers a cheap, unprivileged "a process started" notification that works for
//! every kind of program: Windows needs a WMI event subscription or an ETW session (the latter
//! needs administrator rights), Linux needs the netlink process connector (root), and macOS only
//! reports applications with a user interface. So the process list is compared every few seconds
//! instead, under three rules that keep it cheap:
//!
//! - It only happens while at least one enabled workflow has this trigger. Otherwise there is no
//!   timer and the process snapshot is freed.
//! - Only process ids and names are read: one system call on Windows, one small file per process
//!   on Linux. Nothing about memory, CPU, command lines or users is queried.
//! - The default interval is three seconds, so a program that starts and exits within one
//!   interval can be missed. That is the price of not burning CPU on a tighter loop.
//!
//! "Started" fires when the first process with the name appears, "exited" when the last one is
//! gone, so programs that run many processes (browsers) fire once, not once per process.

use std::collections::{BTreeMap, HashMap};

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

use crate::TriggerKey;

/// Which change of a program to react to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppEvent {
    Started,
    Exited,
}

impl AppEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Exited => "exited",
        }
    }
}

/// Lower case, without a trailing `.exe`.
pub fn normalize_process_name(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    lower
        .strip_suffix(".exe")
        .map(str::to_owned)
        .unwrap_or(lower)
}

/// One app trigger: a program name and the change to react to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSpec {
    /// The name as the user wrote it, for the payload.
    pub display: String,
    name: String,
    pub event: AppEvent,
}

impl AppSpec {
    pub fn new(name: &str, event: AppEvent) -> Self {
        Self {
            display: name.trim().to_owned(),
            name: normalize_process_name(name),
            event,
        }
    }

    /// Whether a process name (already normalized) is this program. Linux cuts process names at
    /// 15 characters, so a 15-character name also matches as a prefix.
    pub fn matches(&self, process: &str) -> bool {
        process == self.name || (process.len() == 15 && self.name.starts_with(process))
    }
}

/// Lists the names of all running processes. Injectable for tests.
pub trait ProcessLister: Send + 'static {
    /// One normalized name (see [`normalize_process_name`]) per running process.
    fn names(&mut self) -> Vec<String>;

    /// Frees whatever the lister keeps between calls. Called when the last app trigger is gone.
    fn release(&mut self) {}
}

/// The operating system's process list, through `sysinfo`.
#[derive(Default)]
pub struct SystemProcesses {
    system: Option<System>,
}

impl ProcessLister for SystemProcesses {
    fn names(&mut self) -> Vec<String> {
        if self.system.is_none() {
            self.system = System::new().ok();
        }
        let Some(system) = &mut self.system else {
            return Vec::new();
        };
        // Names and ids only; threads ("tasks" on Linux) are not processes.
        let kind = ProcessRefreshKind::nothing().without_tasks();
        system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        system
            .processes()
            .values()
            .map(|process| normalize_process_name(&process.name().to_string_lossy()))
            .collect()
    }

    fn release(&mut self) {
        self.system = None;
    }
}

/// A program started or exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppChange {
    pub key: TriggerKey,
    /// The program name as configured.
    pub name: String,
    pub event: AppEvent,
    /// Processes with that name running now.
    pub count: usize,
}

/// Compares successive process lists.
#[derive(Default)]
pub struct AppWatch {
    /// Each trigger with the process count it saw last; `None` until its first observation.
    specs: BTreeMap<TriggerKey, (AppSpec, Option<usize>)>,
}

impl AppWatch {
    pub fn insert(&mut self, key: TriggerKey, spec: AppSpec) {
        self.specs.insert(key, (spec, None));
    }

    pub fn remove(&mut self, key: &TriggerKey) {
        self.specs.remove(key);
    }

    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }

    /// Takes the current process names and reports the triggers whose program started or exited
    /// since the previous call. A trigger's first observation only records the state: a program
    /// that is already running when the trigger is armed does not fire.
    pub fn observe(&mut self, names: &[String]) -> Vec<AppChange> {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for name in names {
            *counts.entry(name.as_str()).or_default() += 1;
        }
        let mut changes = Vec::new();
        for (key, (spec, last)) in &mut self.specs {
            let count: usize = counts
                .iter()
                .filter(|(name, _)| spec.matches(name))
                .map(|(_, count)| *count)
                .sum();
            let fired = match (*last, spec.event) {
                (Some(0), AppEvent::Started) => count > 0,
                (Some(before), AppEvent::Exited) => before > 0 && count == 0,
                _ => false,
            };
            *last = Some(count);
            if fired {
                changes.push(AppChange {
                    key: key.clone(),
                    name: spec.display.clone(),
                    event: spec.event,
                    count,
                });
            }
        }
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter()
            .map(|name| normalize_process_name(name))
            .collect()
    }

    #[test]
    fn names_are_normalized() {
        assert_eq!(normalize_process_name(" Notepad.EXE "), "notepad");
        assert_eq!(normalize_process_name("code"), "code");
        let spec = AppSpec::new("Notepad.exe", AppEvent::Started);
        assert!(spec.matches("notepad") && !spec.matches("notepad2"));
        // Linux truncates to 15 characters.
        let long = AppSpec::new("gnome-calculator-beta", AppEvent::Started);
        assert!(long.matches("gnome-calculato"));
        assert!(!long.matches("gnome-calc"));
    }

    #[test]
    fn started_fires_once_when_the_first_process_appears() {
        let mut watch = AppWatch::default();
        let key = TriggerKey::new("wf", "n");
        watch.insert(key.clone(), AppSpec::new("chrome.exe", AppEvent::Started));

        assert!(
            watch.observe(&names(&["explorer.exe"])).is_empty(),
            "baseline"
        );
        assert!(watch.observe(&names(&["explorer.exe"])).is_empty());
        let changes = watch.observe(&names(&["explorer.exe", "Chrome.exe", "chrome.exe"]));
        assert_eq!(
            changes,
            vec![AppChange {
                key,
                name: "chrome.exe".into(),
                event: AppEvent::Started,
                count: 2
            }]
        );
        // More processes of a running program are not another start.
        assert!(
            watch
                .observe(&names(&["chrome.exe", "chrome.exe", "chrome.exe"]))
                .is_empty()
        );
        assert!(watch.observe(&names(&[])).is_empty(), "exit is not a start");
        assert_eq!(
            watch.observe(&names(&["chrome.exe"])).len(),
            1,
            "started again"
        );
    }

    #[test]
    fn a_program_already_running_when_armed_does_not_fire() {
        let mut watch = AppWatch::default();
        watch.insert(
            TriggerKey::new("wf", "n"),
            AppSpec::new("code", AppEvent::Started),
        );
        assert!(watch.observe(&names(&["code"])).is_empty());
        assert!(watch.observe(&names(&["code"])).is_empty());
    }

    #[test]
    fn exited_fires_when_the_last_process_is_gone() {
        let mut watch = AppWatch::default();
        let key = TriggerKey::new("wf", "n");
        watch.insert(key.clone(), AppSpec::new("game", AppEvent::Exited));
        assert!(watch.observe(&names(&["game", "game"])).is_empty());
        assert!(
            watch.observe(&names(&["game"])).is_empty(),
            "one is still running"
        );
        let changes = watch.observe(&names(&["other"]));
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].event, changes[0].count), (AppEvent::Exited, 0));
        assert!(watch.observe(&names(&["other"])).is_empty());

        watch.remove(&key);
        assert!(watch.is_empty());
    }

    #[test]
    fn the_system_lister_sees_this_process() {
        let mut lister = SystemProcesses::default();
        let listed = lister.names();
        let me = std::env::current_exe().expect("test binary path");
        let me = normalize_process_name(&me.file_name().expect("file name").to_string_lossy());
        let spec = AppSpec::new(&me, AppEvent::Started);
        assert!(
            listed.iter().any(|name| spec.matches(name)),
            "{me} not among {} processes",
            listed.len()
        );
        lister.release();
        assert!(lister.system.is_none());
    }
}
