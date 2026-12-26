//! Folder watches: OS file events, debounced, with an optional wait for the file to be complete.
//!
//! Three layers, from the OS up:
//!
//! 1. [`Watcher`] owns the OS watcher (`notify`): one watch per folder, shared by every trigger
//!    on that folder, created with the first folder watch and dropped with the last.
//! 2. [`translate`] reduces an OS event to the few kinds that matter here.
//! 3. [`Debouncer`] is the logic, with no I/O and no clock of its own: it collects changes per
//!    trigger and file, merges what belongs together, and decides when a file is ready.
//!
//! # What counts as which change
//!
//! - **created**: a new file, including one moved in from outside the watched folder.
//! - **renamed**: a file renamed or moved inside the watched folder. `old_path` has its previous
//!   path. Browsers finish a download this way, so this is on by default.
//! - **modified**: the content of an existing file changed. A file that is created and then
//!   written counts as created, not as created and modified.
//! - **removed**: a file was deleted or moved out of the folder.
//!
//! Changes to one file within the quiet time are merged into one event. A file that appears and
//! disappears again within the quiet time causes nothing. Folders themselves never fire (but a
//! removed folder cannot be told from a removed file and does).
//!
//! # Folders moved or copied in
//!
//! Moving a folder into a watched folder is one event for the folder and none for the files in
//! it. So when something appears under a watch that includes subfolders, and it turns out to be a
//! folder, the folder is read once ([`walk_files`]) and every file in it counts as created. The
//! same catches files copied into a new subfolder faster than the OS starts reporting on it.
//!
//! # A watched folder that disappears
//!
//! The OS stops reporting when the watched folder itself is deleted, renamed or unmounted, and
//! not every OS says so. [`RootId`] tells whether the folder at a path is still the one being
//! watched; the manager compares it when an event names the folder, when the watcher reports an
//! error, and on a slow timer.
//!
//! # Waiting for a complete file
//!
//! With "wait until the file is complete" a file fires only once its size and modification time
//! have stayed the same across two looks one quiet time apart **and** it can be opened for
//! reading. A file that stays locked without changing fires anyway after [`LOCK_PATIENCE`].
//! Each look is one `stat` and one open of a single file, and only files with a pending change
//! are looked at.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use notify::event::{AccessKind, AccessMode, ModifyKind, RenameMode};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use serde_json::{Value, json};

use crate::TriggerKey;
use crate::pattern::NamePattern;

/// Whether the OS repeats a file's creation with its later events (FSEvents does).
const STALE_CREATES: bool = cfg!(target_os = "macos");
/// How many reported files are remembered to recognise such repeats.
const REPORTED_KEPT: usize = 10_000;
/// Shortest wait before a rename's old name is reported as removed, so the new name can arrive.
const RENAME_PAIRING: Duration = Duration::from_millis(200);
/// How long after the old name the new name of a rename may arrive.
const RENAME_WINDOW: Duration = Duration::from_secs(2);
/// Shortest time between two looks at a file that is being waited for.
const MIN_SETTLE: Duration = Duration::from_millis(250);
/// A file that cannot be opened but has not changed for this long fires anyway.
pub const LOCK_PATIENCE: Duration = Duration::from_secs(30);
/// Most entries [`walk_files`] looks at in one folder that was moved in.
pub const WALK_LIMIT: usize = 20_000;
/// Deepest level of subfolders [`walk_files`] follows.
const WALK_DEPTH: usize = 32;

/// The files in `folder` and its subfolders, without following links. Empty when `folder` is
/// not a folder. Stops after [`WALK_LIMIT`] entries, so a huge tree costs a bounded amount of
/// work; what lies beyond is not reported.
pub fn walk_files(folder: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut seen = 0;
    let mut todo = VecDeque::from([(folder.to_path_buf(), 0_usize)]);
    while let Some((dir, depth)) = todo.pop_front() {
        // `symlink_metadata` semantics: `file_type` of an entry does not follow links, and the
        // start folder is only read if it is a real folder.
        if depth == 0 && !std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
            return files;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > WALK_LIMIT {
                return files;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if depth < WALK_DEPTH {
                    todo.push_back((entry.path(), depth + 1));
                }
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    files
}

/// Tells one folder from another that later has the same path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootId {
    created: Option<SystemTime>,
    /// Device and inode on Unix; zero elsewhere.
    node: (u64, u64),
}

/// Identifies the folder at `path`. `None` when there is no folder there (any more).
pub fn root_id(path: &Path) -> Option<RootId> {
    let meta = std::fs::metadata(path).ok().filter(|meta| meta.is_dir())?;
    #[cfg(unix)]
    let node = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let node = (0, 0);
    Some(RootId {
        created: meta.created().ok(),
        node,
    })
}

/// Settings of one folder watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSpec {
    pub folder: PathBuf,
    pub recursive: bool,
    pub on_created: bool,
    pub on_renamed: bool,
    pub on_modified: bool,
    pub on_removed: bool,
    pub pattern: NamePattern,
    /// The quiet time.
    pub debounce: Duration,
    pub wait_stable: bool,
}

impl FileSpec {
    fn wants(&self, change: Change) -> bool {
        match change {
            Change::Created => self.on_created,
            Change::Renamed => self.on_renamed,
            Change::Modified => self.on_modified,
            Change::Removed => self.on_removed,
        }
    }

    fn settle(&self) -> Duration {
        self.debounce.max(MIN_SETTLE)
    }
}

/// An OS file event, reduced to what the debouncer needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawKind {
    Create,
    Modify,
    Remove,
    /// The old name of a rename.
    RenameFrom,
    /// The new name of a rename.
    RenameTo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raw {
    pub kind: RawKind,
    pub path: PathBuf,
}

/// Reduces an OS event to zero or more [`Raw`] changes.
///
/// macOS reports both sides of a rename the same way; there the side is decided by whether the
/// path exists.
pub fn translate(event: &notify::Event) -> Vec<Raw> {
    let kind = match event.kind {
        // macOS remembers what happened to a file and repeats it with later changes: a file
        // that is deleted is reported as created (again) and removed. A creation of something
        // that is not there is that echo, and taking it at its word would turn the removal
        // into "appeared and vanished: nothing happened".
        EventKind::Create(_)
            if STALE_CREATES && event.paths.first().is_some_and(|path| !path.exists()) =>
        {
            return Vec::new();
        }
        EventKind::Create(_) => RawKind::Create,
        EventKind::Remove(_) => RawKind::Remove,
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => RawKind::RenameFrom,
        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => RawKind::RenameTo,
        // Linux sends this in addition to the separate From and To events.
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => return Vec::new(),
        EventKind::Modify(ModifyKind::Name(_)) => {
            return event
                .paths
                .iter()
                .map(|path| Raw {
                    kind: if path.exists() {
                        RawKind::RenameTo
                    } else {
                        RawKind::RenameFrom
                    },
                    path: path.clone(),
                })
                .collect();
        }
        // Permission and timestamp changes are not content changes.
        EventKind::Modify(ModifyKind::Metadata(_)) => return Vec::new(),
        EventKind::Modify(_) => RawKind::Modify,
        // Linux: a writer closed the file.
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => RawKind::Modify,
        _ => return Vec::new(),
    };
    event
        .paths
        .first()
        .map(|path| Raw {
            kind,
            path: path.clone(),
        })
        .into_iter()
        .collect()
}

/// What happened to a file, as reported in the payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Created,
    Renamed,
    Modified,
    Removed,
}

impl Change {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Renamed => "renamed",
            Self::Modified => "modified",
            Self::Removed => "removed",
        }
    }
}

/// What a look at a path found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    Missing,
    Folder,
    File {
        len: u64,
        modified_ms: i64,
        /// Whether the file could be opened for reading (not locked by its writer).
        readable: bool,
    },
}

/// Looks at `path`: one `stat` and, for a file, one open.
pub fn probe(path: &Path) -> Probe {
    let Ok(meta) = std::fs::metadata(path) else {
        return Probe::Missing;
    };
    if meta.is_dir() {
        return Probe::Folder;
    }
    let modified_ms = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        });
    Probe::File {
        len: meta.len(),
        modified_ms,
        readable: std::fs::File::open(path).is_ok(),
    }
}

/// Brings a configured folder into the form events are compared against. Fails when the folder
/// does not exist.
pub fn resolve_root(folder: &Path) -> Result<PathBuf, String> {
    match std::fs::metadata(folder) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(format!("{} is not a folder", folder.display())),
        Err(_) => return Err(format!("The folder {} does not exist", folder.display())),
    }
    // One separator style, no trailing separator.
    let tidy: PathBuf = folder.components().collect();
    if cfg!(windows) {
        // Windows reports events below the path as it was given; canonicalizing would add the
        // `\\?\` prefix to every path a workflow sees.
        Ok(tidy)
    } else {
        // macOS reports canonical paths (`/private/var/...` for `/var/...`).
        Ok(std::fs::canonicalize(&tidy).unwrap_or(tidy))
    }
}

struct Watch {
    spec: FileSpec,
    root: PathBuf,
}

impl Watch {
    fn covers(&self, path: &Path) -> bool {
        let inside = if self.spec.recursive {
            path != self.root && path.starts_with(&self.root)
        } else {
            path.parent() == Some(self.root.as_path())
        };
        inside
            && path
                .file_name()
                .is_some_and(|name| self.spec.pattern.matches(&name.to_string_lossy()))
    }
}

struct Pending {
    change: Change,
    old_path: Option<PathBuf>,
    /// A removal that is the old name of a rename; cancelled if the new name shows up.
    rename_from: bool,
    seen_at: Duration,
    due: Duration,
    /// Size and modification time at the last look, and since when they have been the same.
    stamp: Option<((u64, i64), Duration)>,
}

/// A pending change whose quiet time is over. Look at the file ([`Candidate::needs_probe`]) and
/// hand it back to [`Debouncer::settle`].
#[derive(Debug)]
pub struct Candidate {
    key: TriggerKey,
    pub path: PathBuf,
    change: Change,
    old_path: Option<PathBuf>,
    seen_at: Duration,
    stamp: Option<((u64, i64), Duration)>,
}

impl Candidate {
    /// Removed files cannot be looked at.
    pub fn needs_probe(&self) -> bool {
        self.change != Change::Removed
    }
}

/// A file change that should start a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFire {
    pub key: TriggerKey,
    pub path: PathBuf,
    pub change: Change,
    pub old_path: Option<PathBuf>,
    /// The watched folder.
    pub folder: PathBuf,
    /// Size of the file in bytes when it was looked at; `None` for a removed file.
    pub size: Option<u64>,
    /// When the change was first noticed.
    pub seen_at: Duration,
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl FileFire {
    /// The trigger payload. The first five fields match what file nodes output, so a folder
    /// watch chains into them without any wiring.
    pub fn payload(&self) -> Value {
        let part = |value: Option<&std::ffi::OsStr>| {
            value.unwrap_or_default().to_string_lossy().into_owned()
        };
        json!({
            "path": text(&self.path),
            "name": part(self.path.file_name()),
            "stem": part(self.path.file_stem()),
            "extension": part(self.path.extension()).to_lowercase(),
            "parent": self.path.parent().map(text).unwrap_or_default(),
            "event": self.change.as_str(),
            "old_path": self.old_path.as_deref().map(text),
            "folder": text(&self.folder),
            "size": self.size,
        })
    }
}

/// See the module documentation.
#[derive(Default)]
pub struct Debouncer {
    watches: BTreeMap<TriggerKey, Watch>,
    pending: HashMap<(TriggerKey, PathBuf), Pending>,
    /// The old name of the rename in progress, and when it was seen.
    last_from: Option<(PathBuf, Duration)>,
    /// Paths that appeared under a watch with subfolders and may be folders, with the time to
    /// look at them.
    arrivals: Vec<(PathBuf, Duration)>,
    /// Size and modification time of the files that were reported as new, where the OS repeats
    /// creations (see [`Debouncer::settle`]).
    reported: HashMap<(TriggerKey, PathBuf), (u64, i64)>,
    reported_order: VecDeque<(TriggerKey, PathBuf)>,
    /// Treat the OS as one that repeats creations, whatever it is (tests).
    repeats_creations: bool,
}

impl Debouncer {
    /// Adds a folder watch. `root` comes from [`resolve_root`].
    pub fn insert(&mut self, key: TriggerKey, spec: FileSpec, root: PathBuf) {
        self.remove(&key);
        self.watches.insert(key, Watch { spec, root });
    }

    /// Removes a folder watch and its pending changes.
    pub fn remove(&mut self, key: &TriggerKey) {
        if self.watches.remove(key).is_some() {
            self.pending.retain(|(owner, _), _| owner != key);
            self.reported.retain(|(owner, _), _| owner != key);
            self.reported_order.retain(|(owner, _)| owner != key);
        }
        if !self.watches.values().any(|watch| watch.spec.recursive) {
            self.arrivals.clear();
        }
    }

    /// Rewrites a path given in terms of a watched folder as it was configured into the form
    /// events are reported in (see [`resolve_root`]), so the two can be compared.
    pub fn as_reported(&self, path: &str) -> String {
        let given = Path::new(path);
        for watch in self.watches.values() {
            if watch.spec.folder != watch.root
                && let Ok(rest) = given.strip_prefix(&watch.spec.folder)
            {
                return text(&watch.root.join(rest));
            }
        }
        path.to_owned()
    }

    /// Whether `path` is one of the watched folders itself.
    pub fn is_root(&self, path: &Path) -> bool {
        self.watches.values().any(|watch| watch.root == path)
    }

    /// Removes and returns the paths that appeared under a watch with subfolders and should now
    /// be looked at: those that are folders are read with [`walk_files`] and their files handed
    /// to [`Debouncer::found`].
    pub fn take_arrivals(&mut self, now: Duration) -> Vec<PathBuf> {
        let mut due = Vec::new();
        self.arrivals.retain(|(path, at)| {
            let ready = *at <= now;
            if ready {
                due.push(path.clone());
            }
            !ready
        });
        due
    }

    /// Reports a file found inside a folder that was moved or copied in. It counts as created
    /// unless a change of it is already pending (its own event came too).
    pub fn found(&mut self, path: &Path, now: Duration) {
        for (key, watch) in &self.watches {
            let slot = (key.clone(), path.to_path_buf());
            if !watch.covers(path) || self.pending.contains_key(&slot) {
                continue;
            }
            let entry = Pending {
                change: Change::Created,
                old_path: None,
                rename_from: false,
                seen_at: now,
                due: now + watch.spec.debounce,
                stamp: None,
            };
            self.pending.insert(slot, entry);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.watches.is_empty()
    }

    /// The folders that need an OS watch, and whether each needs to be recursive.
    pub fn roots(&self) -> BTreeMap<PathBuf, bool> {
        let mut roots = BTreeMap::new();
        for watch in self.watches.values() {
            *roots.entry(watch.root.clone()).or_default() |= watch.spec.recursive;
        }
        roots
    }

    /// The triggers watching `root`.
    pub fn keys_on(&self, root: &Path) -> Vec<TriggerKey> {
        self.watches
            .iter()
            .filter(|(_, watch)| watch.root == root)
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Changes waiting for their quiet time.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Takes in one change at monotonic time `now`.
    pub fn raw(&mut self, raw: &Raw, now: Duration) {
        let renamed_from = match raw.kind {
            RawKind::RenameTo => self
                .last_from
                .take()
                .filter(|(_, at)| now.saturating_sub(*at) <= RENAME_WINDOW)
                .map(|(path, _)| path),
            _ => None,
        };
        if raw.kind == RawKind::RenameFrom {
            self.last_from = Some((raw.path.clone(), now));
        }
        // Whatever its name: a folder that appears may bring files with it.
        if matches!(raw.kind, RawKind::Create | RawKind::RenameTo)
            && self.watches.values().any(|watch| {
                watch.spec.recursive && raw.path != watch.root && raw.path.starts_with(&watch.root)
            })
            && !self.arrivals.iter().any(|(path, _)| *path == raw.path)
        {
            // A moment later, so files copied in right behind it are there to be found.
            self.arrivals.push((raw.path.clone(), now + MIN_SETTLE));
        }

        for (key, watch) in &self.watches {
            if !watch.covers(&raw.path) {
                continue;
            }
            let slot = (key.clone(), raw.path.clone());
            if matches!(raw.kind, RawKind::Remove | RawKind::RenameFrom) {
                // Whatever has this name next is another file.
                self.reported.remove(&slot);
            }
            let debounce = watch.spec.debounce;
            let (change, old_path, rename_from, wait) = match raw.kind {
                RawKind::Create => (Change::Created, None, false, debounce),
                RawKind::Modify => (Change::Modified, None, false, debounce),
                RawKind::Remove => (Change::Removed, None, false, debounce),
                RawKind::RenameFrom => (Change::Removed, None, true, debounce.max(RENAME_PAIRING)),
                RawKind::RenameTo => match &renamed_from {
                    Some(old) => {
                        // The old name was not removed after all.
                        let old_slot = (key.clone(), old.clone());
                        if self.pending.get(&old_slot).is_some_and(|p| p.rename_from) {
                            self.pending.remove(&old_slot);
                        }
                        (Change::Renamed, Some(old.clone()), false, debounce)
                    }
                    None => (Change::Created, None, false, debounce),
                },
            };

            let merged = match self.pending.get(&slot) {
                None => Some((change, old_path, now)),
                Some(before) => match (before.change, change) {
                    // Appeared and vanished within the quiet time: nothing happened.
                    (Change::Created | Change::Renamed, Change::Removed) => None,
                    // Still a new file, however often it is written.
                    (Change::Created | Change::Renamed, Change::Modified) => {
                        Some((before.change, before.old_path.clone(), before.seen_at))
                    }
                    // Replaced by a rename onto it (how many editors save): the content changed.
                    (Change::Modified, Change::Renamed) => {
                        Some((Change::Modified, None, before.seen_at))
                    }
                    (_, later) => Some((later, old_path, before.seen_at)),
                },
            };
            match merged {
                None => {
                    self.pending.remove(&slot);
                }
                Some((change, old_path, seen_at)) => {
                    let entry = Pending {
                        change,
                        old_path,
                        rename_from: rename_from && change == Change::Removed,
                        seen_at,
                        due: now + wait,
                        stamp: None,
                    };
                    self.pending.insert(slot, entry);
                }
            }
        }
    }

    /// When the next pending change is due (monotonic).
    pub fn next_due(&self) -> Option<Duration> {
        let arrivals = self.arrivals.iter().map(|(_, at)| *at);
        self.pending
            .values()
            .map(|pending| pending.due)
            .chain(arrivals)
            .min()
    }

    /// Removes and returns the changes whose quiet time is over at `now`. Changes of a kind the
    /// trigger does not react to are dropped here.
    pub fn pop_due(&mut self, now: Duration) -> Vec<Candidate> {
        let due: Vec<(TriggerKey, PathBuf)> = self
            .pending
            .iter()
            .filter(|(_, pending)| pending.due <= now)
            .map(|(slot, _)| slot.clone())
            .collect();
        let mut candidates = Vec::new();
        for slot in due {
            let Some(pending) = self.pending.remove(&slot) else {
                continue;
            };
            let wanted = self
                .watches
                .get(&slot.0)
                .is_some_and(|watch| watch.spec.wants(pending.change));
            if wanted {
                candidates.push(Candidate {
                    key: slot.0,
                    path: slot.1,
                    change: pending.change,
                    old_path: pending.old_path,
                    seen_at: pending.seen_at,
                    stamp: pending.stamp,
                });
            }
        }
        // Oldest first, so files fire in the order they appeared.
        candidates.sort_by(|a, b| a.seen_at.cmp(&b.seen_at).then_with(|| a.path.cmp(&b.path)));
        candidates
    }

    /// Decides about a due change after looking at the file: fire, wait longer or forget it.
    ///
    /// macOS repeats a file's creation with every later event for it, and merely reading a file
    /// (copying it, for one) is such an event. Taken at its word, a workflow that reads the file
    /// it was started for would be started for it again, without end. So where the OS does
    /// this, a file that was already reported as new and is reported as new again is looked
    /// at: unchanged, nothing happened; changed, it was modified.
    pub fn settle(
        &mut self,
        mut candidate: Candidate,
        probe: Probe,
        now: Duration,
    ) -> Option<FileFire> {
        let watch = self.watches.get(&candidate.key)?;
        let repeats = STALE_CREATES || self.repeats_creations;
        let fire = |candidate: Candidate, size: Option<u64>| FileFire {
            size,
            key: candidate.key,
            path: candidate.path,
            change: candidate.change,
            old_path: candidate.old_path,
            folder: watch.root.clone(),
            seen_at: candidate.seen_at,
        };
        if candidate.change == Change::Removed {
            return Some(fire(candidate, None));
        }
        let (stamp, readable) = match probe {
            // Gone again, or a folder.
            Probe::Missing | Probe::Folder => return None,
            Probe::File {
                len,
                modified_ms,
                readable,
            } => ((len, modified_ms), readable),
        };
        let slot = (candidate.key.clone(), candidate.path.clone());
        if repeats
            && matches!(candidate.change, Change::Created | Change::Renamed)
            && let Some(before) = self.reported.get(&slot)
        {
            if *before == stamp {
                return None;
            }
            candidate.change = Change::Modified;
            candidate.old_path = None;
            if !watch.spec.wants(Change::Modified) {
                self.reported.insert(slot, stamp);
                return None;
            }
        }
        let unchanged_since = match candidate.stamp {
            Some((before, since)) if before == stamp => Some(since),
            _ => None,
        };
        let ready = !watch.spec.wait_stable
            || unchanged_since
                .is_some_and(|since| readable || now.saturating_sub(since) >= LOCK_PATIENCE);
        if ready {
            if repeats && self.reported.insert(slot.clone(), stamp).is_none() {
                self.reported_order.push_back(slot);
                while self.reported_order.len() > REPORTED_KEPT {
                    if let Some(oldest) = self.reported_order.pop_front() {
                        self.reported.remove(&oldest);
                    }
                }
            }
            return Some(fire(candidate, Some(stamp.0)));
        }
        let entry = Pending {
            change: candidate.change,
            old_path: candidate.old_path,
            rename_from: false,
            seen_at: candidate.seen_at,
            due: now + watch.spec.settle(),
            stamp: Some((stamp, unchanged_since.unwrap_or(now))),
        };
        self.pending.insert((candidate.key, candidate.path), entry);
        None
    }
}

/// The OS watcher: one watch per folder.
#[derive(Default)]
pub struct Watcher {
    inner: Option<RecommendedWatcher>,
    watched: BTreeMap<PathBuf, bool>,
    /// Which folder each watch was put on.
    ids: BTreeMap<PathBuf, Option<RootId>>,
}

impl Watcher {
    /// Folders being watched.
    pub fn len(&self) -> usize {
        self.watched.len()
    }

    pub fn is_empty(&self) -> bool {
        self.watched.is_empty()
    }

    /// The watched folders and what each was when its watch was set up.
    pub fn roots(&self) -> Vec<(PathBuf, Option<RootId>)> {
        self.watched
            .keys()
            .map(|root| (root.clone(), self.ids.get(root).copied().flatten()))
            .collect()
    }

    /// Gives up the watch on `root`, whose folder is gone or was replaced. The next
    /// [`Watcher::sync`] sets up a new one if the folder is still wanted.
    pub fn forget(&mut self, root: &Path) {
        if self.watched.remove(root).is_some() {
            if let Some(watcher) = &mut self.inner {
                let _ = watcher.unwatch(root);
            }
            self.ids.remove(root);
        }
        if self.watched.is_empty() {
            self.inner = None;
        }
    }

    /// Makes the OS watches match `wanted` (folder → recursive). `handler` receives the events
    /// on the watcher's own thread, so it must only pass them on. Returns the folders that could
    /// not be watched, with the reason.
    pub fn sync<F>(
        &mut self,
        wanted: &BTreeMap<PathBuf, bool>,
        handler: F,
    ) -> Vec<(PathBuf, String)>
    where
        F: Fn(notify::Result<notify::Event>) + Send + 'static,
    {
        let mut failed = Vec::new();
        let stale: Vec<PathBuf> = self
            .watched
            .iter()
            .filter(|(root, recursive)| wanted.get(*root) != Some(recursive))
            .map(|(root, _)| root.clone())
            .collect();
        for root in stale {
            if let Some(watcher) = &mut self.inner {
                let _ = watcher.unwatch(&root);
            }
            self.watched.remove(&root);
            self.ids.remove(&root);
        }

        let missing: Vec<(&PathBuf, bool)> = wanted
            .iter()
            .filter(|(root, _)| !self.watched.contains_key(*root))
            .map(|(root, recursive)| (root, *recursive))
            .collect();
        if !missing.is_empty() && self.inner.is_none() {
            match notify::recommended_watcher(handler) {
                Ok(watcher) => self.inner = Some(watcher),
                Err(err) => {
                    let message = format!("File watching is not available: {err}");
                    return missing
                        .into_iter()
                        .map(|(root, _)| (root.clone(), message.clone()))
                        .collect();
                }
            }
        }
        for (root, recursive) in missing {
            let mode = if recursive {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            let watcher = self.inner.as_mut().expect("created above");
            match watcher.watch(root, mode) {
                Ok(()) => {
                    self.watched.insert(root.clone(), recursive);
                    self.ids.insert(root.clone(), root_id(root));
                }
                Err(err) => failed.push((
                    root.clone(),
                    format!("Cannot watch {}: {err}", root.display()),
                )),
            }
        }
        if self.watched.is_empty() {
            // Stops the watcher's thread.
            self.inner = None;
        }
        failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn key(node: &str) -> TriggerKey {
        TriggerKey::new("wf", node)
    }

    fn spec() -> FileSpec {
        FileSpec {
            folder: PathBuf::from("/in"),
            recursive: false,
            on_created: true,
            on_renamed: true,
            on_modified: true,
            on_removed: true,
            pattern: NamePattern::default(),
            debounce: ms(500),
            wait_stable: false,
        }
    }

    fn raw(kind: RawKind, path: &str) -> Raw {
        Raw {
            kind,
            path: PathBuf::from(path),
        }
    }

    fn file(len: u64) -> Probe {
        Probe::File {
            len,
            modified_ms: 1,
            readable: true,
        }
    }

    fn debouncer(spec: FileSpec) -> Debouncer {
        let mut debouncer = Debouncer::default();
        debouncer.insert(key("a"), spec, PathBuf::from("/in"));
        debouncer
    }

    /// Settles everything due at `now`, treating every file as present with `probe`.
    fn fires(debouncer: &mut Debouncer, now: Duration, probe: Probe) -> Vec<FileFire> {
        debouncer
            .pop_due(now)
            .into_iter()
            .filter_map(|candidate| debouncer.settle(candidate, probe, now))
            .collect()
    }

    /// macOS reports a file as created again whenever something touches it, reading included.
    #[test]
    fn a_creation_the_system_repeats_is_not_a_new_file() {
        let mut d = debouncer(FileSpec {
            on_modified: false,
            ..spec()
        });
        d.repeats_creations = true;
        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(0));
        assert_eq!(fires(&mut d, ms(500), file(4)).len(), 1);

        // A workflow copied it: the same file, reported as created once more.
        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(600));
        assert!(fires(&mut d, ms(1100), file(4)).is_empty());
        // Written to: a modification, which this trigger does not react to.
        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(2000));
        assert!(fires(&mut d, ms(2500), file(9)).is_empty());
        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(3000));
        assert!(fires(&mut d, ms(3500), file(9)).is_empty());

        // Deleted and made again: a new file.
        d.raw(&raw(RawKind::Remove, "/in/a.txt"), ms(4000));
        d.pop_due(ms(4500));
        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(5000));
        let fired = fires(&mut d, ms(5500), file(9));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].change, Change::Created);
    }

    #[test]
    fn a_repeated_creation_of_a_changed_file_is_a_modification() {
        let mut d = debouncer(spec());
        d.repeats_creations = true;
        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(0));
        assert_eq!(fires(&mut d, ms(500), file(4))[0].change, Change::Created);
        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(1000));
        let fired = fires(&mut d, ms(1500), file(9));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].change, Change::Modified);
        // And the same once more is nothing.
        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(2000));
        assert!(fires(&mut d, ms(2500), file(9)).is_empty());
    }

    /// Where creations are not repeated, a second one is taken at its word.
    #[test]
    fn elsewhere_a_second_creation_is_a_new_file() {
        if STALE_CREATES {
            return;
        }
        let mut d = debouncer(spec());
        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(0));
        assert_eq!(fires(&mut d, ms(500), file(4)).len(), 1);
        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(1000));
        assert_eq!(fires(&mut d, ms(1500), file(4))[0].change, Change::Created);
    }

    #[test]
    fn several_writes_to_a_new_file_are_one_created_event() {
        let mut d = debouncer(spec());
        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(0));
        d.raw(&raw(RawKind::Modify, "/in/a.txt"), ms(100));
        d.raw(&raw(RawKind::Modify, "/in/a.txt"), ms(400));
        assert_eq!(
            d.next_due(),
            Some(ms(900)),
            "each change restarts the quiet time"
        );
        assert!(fires(&mut d, ms(899), file(1)).is_empty());

        let fired = fires(&mut d, ms(900), file(1));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].change, Change::Created);
        assert_eq!(fired[0].seen_at, ms(0), "first seen when it was created");
        assert_eq!(d.pending(), 0);
        assert_eq!(d.next_due(), None);
    }

    #[test]
    fn payload_has_the_file_fields() {
        let mut d = debouncer(spec());
        d.raw(&raw(RawKind::Create, "/in/Photo.JPG"), ms(0));
        let fired = fires(&mut d, ms(500), file(1));
        let payload = fired[0].payload();
        assert_eq!(payload["name"], "Photo.JPG");
        assert_eq!(payload["stem"], "Photo");
        assert_eq!(payload["extension"], "jpg");
        assert_eq!(payload["event"], "created");
        assert_eq!(payload["old_path"], Value::Null);
        assert_eq!(
            payload["size"], 1,
            "the size the file had when it was looked at"
        );
        assert_eq!(
            PathBuf::from(payload["path"].as_str().unwrap()),
            PathBuf::from("/in/Photo.JPG")
        );
        assert_eq!(
            PathBuf::from(payload["parent"].as_str().unwrap()),
            PathBuf::from("/in")
        );
        assert_eq!(
            PathBuf::from(payload["folder"].as_str().unwrap()),
            PathBuf::from("/in")
        );
    }

    #[test]
    fn a_file_that_vanishes_within_the_quiet_time_causes_nothing() {
        let mut d = debouncer(spec());
        d.raw(&raw(RawKind::Create, "/in/tmp1"), ms(0));
        d.raw(&raw(RawKind::Remove, "/in/tmp1"), ms(50));
        assert_eq!(d.pending(), 0);

        // Created, but gone by the time it is looked at.
        d.raw(&raw(RawKind::Create, "/in/tmp2"), ms(100));
        assert!(fires(&mut d, ms(700), Probe::Missing).is_empty());
        assert_eq!(d.pending(), 0);
    }

    #[test]
    fn folders_do_not_fire() {
        let mut d = debouncer(spec());
        d.raw(&raw(RawKind::Create, "/in/sub"), ms(0));
        assert!(fires(&mut d, ms(500), Probe::Folder).is_empty());
    }

    #[test]
    fn only_wanted_changes_fire() {
        let mut d = debouncer(FileSpec {
            on_modified: false,
            on_removed: false,
            ..spec()
        });
        d.raw(&raw(RawKind::Modify, "/in/a.txt"), ms(0));
        d.raw(&raw(RawKind::Remove, "/in/b.txt"), ms(0));
        d.raw(&raw(RawKind::Create, "/in/c.txt"), ms(0));
        let fired = fires(&mut d, ms(500), file(1));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].path, PathBuf::from("/in/c.txt"));
        assert_eq!(d.pending(), 0, "unwanted changes are dropped, not kept");
    }

    #[test]
    fn pattern_and_depth_decide_which_paths_count() {
        let mut d = debouncer(FileSpec {
            pattern: NamePattern::parse("*.jpg"),
            ..spec()
        });
        d.raw(&raw(RawKind::Create, "/in/a.jpg"), ms(0));
        d.raw(&raw(RawKind::Create, "/in/a.png"), ms(0));
        d.raw(&raw(RawKind::Create, "/in/sub/b.jpg"), ms(0));
        d.raw(&raw(RawKind::Create, "/elsewhere/c.jpg"), ms(0));
        d.raw(&raw(RawKind::Modify, "/in"), ms(0));
        assert_eq!(d.pending(), 1);

        let mut deep = debouncer(FileSpec {
            recursive: true,
            ..spec()
        });
        deep.raw(&raw(RawKind::Create, "/in/sub/deeper/b.jpg"), ms(0));
        deep.raw(&raw(RawKind::Modify, "/in"), ms(0));
        deep.raw(&raw(RawKind::Create, "/inside/c.jpg"), ms(0));
        assert_eq!(deep.pending(), 1);
    }

    #[test]
    fn a_rename_fires_once_for_the_new_name() {
        let mut d = debouncer(spec());
        d.raw(&raw(RawKind::RenameFrom, "/in/old.txt"), ms(0));
        d.raw(&raw(RawKind::RenameTo, "/in/new.txt"), ms(5));
        let fired = fires(&mut d, ms(600), file(1));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].change, Change::Renamed);
        assert_eq!(fired[0].path, PathBuf::from("/in/new.txt"));
        assert_eq!(fired[0].old_path, Some(PathBuf::from("/in/old.txt")));
        assert_eq!(fired[0].payload()["event"], "renamed");
    }

    /// Firefox creates the final name as an empty placeholder next to `name.part`, then moves
    /// the finished download over it. The placeholder fires with size 0, so a workflow can tell
    /// it from the finished file, which fires again with its real size.
    #[test]
    fn an_empty_placeholder_and_the_finished_download_report_their_sizes() {
        let mut d = debouncer(spec());
        d.raw(&raw(RawKind::Create, "/in/report.pdf"), ms(0));
        let placeholder = fires(&mut d, ms(500), file(0));
        assert_eq!(placeholder.len(), 1);
        assert_eq!(placeholder[0].payload()["size"], 0);

        d.raw(&raw(RawKind::RenameFrom, "/in/report.pdf.part"), ms(9_000));
        d.raw(&raw(RawKind::RenameTo, "/in/report.pdf"), ms(9_005));
        let finished = fires(&mut d, ms(9_600), file(48_213));
        assert_eq!(finished.len(), 1, "the finished file fires again");
        assert_eq!(finished[0].path, PathBuf::from("/in/report.pdf"));
        assert_eq!(finished[0].payload()["size"], 48_213);
        // Where the OS repeats creations (macOS) the second report is a modification.
        assert!(matches!(
            finished[0].change,
            Change::Renamed | Change::Modified
        ));

        // A removed file has no size.
        d.raw(&raw(RawKind::Remove, "/in/report.pdf"), ms(20_000));
        let removed = fires(&mut d, ms(20_600), Probe::Missing);
        assert_eq!(removed[0].payload()["size"], Value::Null);
    }

    #[test]
    fn a_download_renamed_to_its_final_name_matches_the_pattern() {
        // Only *.jpg is watched: the partial file is invisible, its final name is a rename.
        let mut d = debouncer(FileSpec {
            pattern: NamePattern::parse("*.jpg"),
            ..spec()
        });
        d.raw(&raw(RawKind::Create, "/in/pic.jpg.crdownload"), ms(0));
        d.raw(&raw(RawKind::Modify, "/in/pic.jpg.crdownload"), ms(100));
        assert_eq!(d.pending(), 0);
        d.raw(
            &raw(RawKind::RenameFrom, "/in/pic.jpg.crdownload"),
            ms(3_000),
        );
        d.raw(&raw(RawKind::RenameTo, "/in/pic.jpg"), ms(3_001));
        let fired = fires(&mut d, ms(3_600), file(9));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].change, Change::Renamed);
    }

    #[test]
    fn moved_out_is_removed_and_moved_in_is_created() {
        let mut d = debouncer(spec());
        d.raw(&raw(RawKind::RenameFrom, "/in/gone.txt"), ms(0));
        let fired = fires(&mut d, ms(600), Probe::Missing);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].change, Change::Removed);

        // Long after any old name: a file moved in from somewhere else.
        d.raw(&raw(RawKind::RenameTo, "/in/arrived.txt"), ms(10_000));
        let fired = fires(&mut d, ms(10_500), file(1));
        assert_eq!(fired[0].change, Change::Created);
        assert_eq!(fired[0].old_path, None);
    }

    #[test]
    fn saving_by_renaming_over_a_file_is_a_modification() {
        let mut d = debouncer(spec());
        d.raw(&raw(RawKind::Modify, "/in/doc.txt"), ms(0));
        d.raw(&raw(RawKind::RenameFrom, "/in/doc.tmp"), ms(10));
        d.raw(&raw(RawKind::RenameTo, "/in/doc.txt"), ms(11));
        let fired = fires(&mut d, ms(600), file(1));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].change, Change::Modified);
    }

    #[test]
    fn waits_until_a_growing_file_has_stopped_changing() {
        let mut d = debouncer(FileSpec {
            wait_stable: true,
            ..spec()
        });
        d.raw(&raw(RawKind::Create, "/in/big.zip"), ms(0));

        // First look: nothing to compare with yet.
        assert!(fires(&mut d, ms(500), file(100)).is_empty());
        assert_eq!(d.next_due(), Some(ms(1_000)));
        // Second look: it grew.
        assert!(fires(&mut d, ms(1_000), file(250)).is_empty());
        // Third look: unchanged and readable.
        let fired = fires(&mut d, ms(1_500), file(250));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].seen_at, ms(0));
    }

    #[test]
    fn a_new_write_restarts_the_wait() {
        let mut d = debouncer(FileSpec {
            wait_stable: true,
            ..spec()
        });
        d.raw(&raw(RawKind::Create, "/in/big.zip"), ms(0));
        assert!(fires(&mut d, ms(500), file(100)).is_empty());
        d.raw(&raw(RawKind::Modify, "/in/big.zip"), ms(900));
        assert_eq!(d.next_due(), Some(ms(1_400)));
        assert!(
            fires(&mut d, ms(1_400), file(100)).is_empty(),
            "the earlier look is forgotten"
        );
        let fired = fires(&mut d, ms(1_900), file(100));
        assert_eq!(fired[0].change, Change::Created);
    }

    #[test]
    fn a_locked_file_waits_but_not_forever() {
        let mut d = debouncer(FileSpec {
            wait_stable: true,
            ..spec()
        });
        let locked = Probe::File {
            len: 7,
            modified_ms: 1,
            readable: false,
        };
        d.raw(&raw(RawKind::Create, "/in/locked.db"), ms(0));
        let mut now = ms(500);
        let mut looks = 0;
        let fired = loop {
            let fired = fires(&mut d, now, locked);
            looks += 1;
            if !fired.is_empty() {
                break fired;
            }
            assert!(now < ms(60_000), "never gave up on the lock");
            now = d.next_due().expect("still waiting");
        };
        assert_eq!(fired.len(), 1);
        assert!(now >= ms(500) + LOCK_PATIENCE);
        assert!(looks > 3);
    }

    #[test]
    fn two_triggers_on_one_folder_are_independent() {
        let mut d = debouncer(spec());
        d.insert(
            key("b"),
            FileSpec {
                debounce: ms(50),
                on_created: false,
                ..spec()
            },
            PathBuf::from("/in"),
        );
        assert_eq!(d.roots(), BTreeMap::from([(PathBuf::from("/in"), false)]));
        assert_eq!(d.keys_on(Path::new("/in")), vec![key("a"), key("b")]);

        d.raw(&raw(RawKind::Create, "/in/a.txt"), ms(0));
        assert_eq!(d.pending(), 2);
        assert!(
            fires(&mut d, ms(50), file(1)).is_empty(),
            "b does not want created"
        );
        let fired = fires(&mut d, ms(500), file(1));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].key, key("a"));

        d.raw(&raw(RawKind::Remove, "/in/a.txt"), ms(600));
        d.remove(&key("a"));
        assert_eq!(d.pending(), 1, "removing a watch drops its pending changes");
        assert_eq!(fires(&mut d, ms(650), Probe::Missing)[0].key, key("b"));
    }

    #[test]
    fn a_recursive_trigger_makes_the_shared_watch_recursive() {
        let mut d = debouncer(spec());
        d.insert(
            key("b"),
            FileSpec {
                recursive: true,
                ..spec()
            },
            PathBuf::from("/in"),
        );
        d.insert(key("c"), spec(), PathBuf::from("/other"));
        assert_eq!(
            d.roots(),
            BTreeMap::from([
                (PathBuf::from("/in"), true),
                (PathBuf::from("/other"), false)
            ])
        );
    }

    #[test]
    fn translate_reduces_os_events() {
        use notify::event::{CreateKind, DataChange, MetadataKind, RemoveKind};
        let event = |kind: EventKind| notify::Event::new(kind).add_path(PathBuf::from("/in/a"));
        let kind_of = |kind: EventKind| translate(&event(kind)).first().map(|raw| raw.kind);

        // The path does not exist: on macOS that is the echo of an old creation.
        assert_eq!(
            kind_of(EventKind::Create(CreateKind::File)),
            if STALE_CREATES {
                None
            } else {
                Some(RawKind::Create)
            }
        );
        assert_eq!(
            kind_of(EventKind::Remove(RemoveKind::Any)),
            Some(RawKind::Remove)
        );
        assert_eq!(
            kind_of(EventKind::Modify(ModifyKind::Data(DataChange::Content))),
            Some(RawKind::Modify)
        );
        assert_eq!(
            kind_of(EventKind::Modify(ModifyKind::Any)),
            Some(RawKind::Modify)
        );
        assert_eq!(
            kind_of(EventKind::Access(AccessKind::Close(AccessMode::Write))),
            Some(RawKind::Modify)
        );
        assert_eq!(
            kind_of(EventKind::Modify(ModifyKind::Name(RenameMode::From))),
            Some(RawKind::RenameFrom)
        );
        assert_eq!(
            kind_of(EventKind::Modify(ModifyKind::Name(RenameMode::To))),
            Some(RawKind::RenameTo)
        );
        // A path that does not exist is the old side of an undirected rename.
        assert_eq!(
            kind_of(EventKind::Modify(ModifyKind::Name(RenameMode::Any))),
            Some(RawKind::RenameFrom)
        );
        assert_eq!(
            kind_of(EventKind::Modify(ModifyKind::Name(RenameMode::Both))),
            None
        );
        assert_eq!(
            kind_of(EventKind::Modify(ModifyKind::Metadata(
                MetadataKind::Permissions
            ))),
            None
        );
        assert_eq!(kind_of(EventKind::Access(AccessKind::Read)), None);
        assert!(translate(&notify::Event::new(EventKind::Create(CreateKind::Any))).is_empty());
    }

    #[test]
    fn probe_and_resolve_root_look_at_the_real_file_system() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = resolve_root(dir.path()).expect("exists");
        assert!(root.is_dir());
        assert_eq!(probe(&root), Probe::Folder);
        assert_eq!(probe(&root.join("missing")), Probe::Missing);

        let path = root.join("a.txt");
        std::fs::write(&path, b"hello").expect("writes");
        let Probe::File {
            len,
            readable,
            modified_ms,
        } = probe(&path)
        else {
            panic!("a file");
        };
        assert_eq!(len, 5);
        assert!(readable && modified_ms > 0);

        assert!(resolve_root(&path).unwrap_err().contains("is not a folder"));
        assert!(
            resolve_root(&root.join("missing"))
                .unwrap_err()
                .contains("does not exist")
        );
    }

    fn recursive(pattern: &str) -> FileSpec {
        FileSpec {
            recursive: true,
            pattern: NamePattern::parse(pattern),
            ..spec()
        }
    }

    /// Review finding 7: a folder that appears under a watch with subfolders is looked at,
    /// whatever its name, and the files found in it count as created.
    #[test]
    fn files_in_a_folder_that_was_moved_in_count_as_created() {
        let mut d = debouncer(recursive("*.jpg"));
        d.raw(&raw(RawKind::RenameTo, "/in/album"), ms(0));
        assert_eq!(d.pending(), 0, "the folder itself does not match *.jpg");
        assert_eq!(d.next_due(), Some(ms(250)));
        assert!(d.take_arrivals(ms(249)).is_empty());
        assert_eq!(d.take_arrivals(ms(250)), vec![PathBuf::from("/in/album")]);
        assert!(d.take_arrivals(ms(300)).is_empty(), "looked at once");

        // What reading the folder found.
        for name in [
            "/in/album/a.jpg",
            "/in/album/deep/b.jpg",
            "/in/album/notes.txt",
        ] {
            d.found(Path::new(name), ms(260));
        }
        let fired = fires(&mut d, ms(760), file(10));
        let paths: Vec<_> = fired.iter().map(|fire| fire.path.clone()).collect();
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/in/album/a.jpg"),
                PathBuf::from("/in/album/deep/b.jpg")
            ]
        );
        assert!(fired.iter().all(|fire| fire.change == Change::Created));
    }

    #[test]
    fn a_file_found_in_a_new_folder_does_not_fire_twice_when_its_own_event_came_too() {
        let mut d = debouncer(recursive(""));
        d.raw(&raw(RawKind::Create, "/in/sub"), ms(0));
        d.raw(&raw(RawKind::RenameTo, "/in/sub/a.txt"), ms(10));
        assert_eq!(d.take_arrivals(ms(300)).len(), 2);
        d.found(Path::new("/in/sub/a.txt"), ms(300));
        d.found(Path::new("/in/sub/b.txt"), ms(300));
        // The folder's own pending change is dropped when it turns out to be a folder.
        let fired: Vec<_> = d
            .pop_due(ms(900))
            .into_iter()
            .filter_map(|candidate| {
                let probe = if candidate.path.ends_with("sub") {
                    Probe::Folder
                } else {
                    file(1)
                };
                d.settle(candidate, probe, ms(900))
            })
            .collect();
        assert_eq!(fired.len(), 2);
        assert_eq!(fired[0].path, PathBuf::from("/in/sub/a.txt"));
        assert_eq!(fired[0].change, Change::Created, "its own event is kept");
        assert_eq!(fired[1].path, PathBuf::from("/in/sub/b.txt"));
    }

    #[test]
    fn without_subfolders_nothing_is_looked_at() {
        let mut d = debouncer(spec());
        d.raw(&raw(RawKind::Create, "/in/sub"), ms(0));
        d.raw(&raw(RawKind::Create, "/elsewhere/sub"), ms(0));
        assert!(d.take_arrivals(ms(10_000)).is_empty());
        assert!(d.is_root(Path::new("/in")) && !d.is_root(Path::new("/in/sub")));
    }

    #[test]
    fn walk_files_lists_the_files_below_a_folder() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("album");
        std::fs::create_dir_all(root.join("deep/er")).expect("folders");
        for name in ["a.jpg", "deep/b.jpg", "deep/er/c.jpg"] {
            std::fs::write(root.join(name), b"x").expect("writes");
        }
        let mut found = walk_files(&root);
        found.sort();
        assert_eq!(
            found,
            vec![
                root.join("a.jpg"),
                root.join("deep").join("b.jpg"),
                root.join("deep").join("er").join("c.jpg")
            ]
        );
        assert!(walk_files(&root.join("a.jpg")).is_empty(), "not a folder");
        assert!(walk_files(&root.join("missing")).is_empty());
    }

    /// Review finding 4: a folder that was deleted and made again is not the folder that was
    /// being watched.
    #[test]
    fn root_id_tells_a_folder_from_its_replacement() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("inbox");
        assert_eq!(root_id(&root), None);
        std::fs::create_dir(&root).expect("creates");
        let first = root_id(&root).expect("a folder");
        assert_eq!(root_id(&root), Some(first));

        std::fs::remove_dir(&root).expect("removes");
        assert_eq!(root_id(&root), None);
        std::fs::write(&root, b"a file now").expect("writes");
        assert_eq!(root_id(&root), None, "a file is not a folder");
    }
}
