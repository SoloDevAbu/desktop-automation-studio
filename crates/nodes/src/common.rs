//! Helpers shared by the nodes: conflict policy, paths, dates, globbing and blocking work.

use std::ffi::OsStr;
use std::fmt::Display;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use das_core::{CancellationToken, ConfigField, NodeContext, NodeError};
use serde_json::{Value, json};

/// `cannot <action> <path>: <reason>` — the shape of every file error shown to the user.
pub(crate) fn fail(action: &str, path: &Path, err: impl Display) -> NodeError {
    NodeError::new(format!("cannot {action} {}: {err}", path.display()))
}

pub(crate) fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Returns `Err(Cancelled)` once the execution was cancelled. For use on blocking threads.
pub(crate) fn check(token: &CancellationToken) -> Result<(), NodeError> {
    if token.is_cancelled() {
        Err(NodeError::Cancelled)
    } else {
        Ok(())
    }
}

/// Runs file or CPU work on the blocking pool, off the two async workers.
///
/// The closure gets the execution's cancellation token and should check it between steps: when
/// the execution is cancelled the node returns at once, and the closure stops at its next check.
pub(crate) async fn blocking<T, F>(ctx: &NodeContext<'_>, work: F) -> Result<T, NodeError>
where
    T: Send + 'static,
    F: FnOnce(&CancellationToken) -> Result<T, NodeError> + Send + 'static,
{
    let token = ctx.cancel_token().clone();
    let handle = tokio::task::spawn_blocking(move || work(&token));
    ctx.until_cancelled(handle)
        .await?
        .unwrap_or_else(|err| Err(NodeError::new(format!("the step crashed: {err}"))))
}

// --- conflict policy ----------------------------------------------------------------------------

/// What a writing node does when its destination already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnConflict {
    Skip,
    Overwrite,
    Rename,
}

impl OnConflict {
    pub fn parse(value: &Value) -> Self {
        match value.as_str() {
            Some("skip") => Self::Skip,
            Some("overwrite") => Self::Overwrite,
            _ => Self::Rename,
        }
    }

    pub fn from_ctx(ctx: &NodeContext<'_>) -> Self {
        Self::parse(ctx.get("on_conflict"))
    }
}

/// The `on_conflict` select every writing node has.
pub(crate) fn conflict_field(default: &str) -> ConfigField {
    ConfigField::select(
        "on_conflict",
        "If the destination exists",
        &[
            ("rename", "Keep both (add a number)"),
            ("overwrite", "Overwrite"),
            ("skip", "Skip"),
        ],
    )
    .default(default)
    .description("Keep both saves as \"name (1).ext\"; Skip leaves the existing item untouched.")
}

/// Where to write, after applying the conflict policy.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// Write here. `replaces` says whether something is already there (overwrite).
    Write { path: PathBuf, replaces: bool },
    /// The destination exists and the policy is to skip.
    Skip(PathBuf),
}

pub(crate) fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub(crate) fn resolve_conflict(dest: &Path, policy: OnConflict) -> Result<Target, NodeError> {
    if !exists(dest) {
        return Ok(Target::Write {
            path: dest.to_owned(),
            replaces: false,
        });
    }
    Ok(match policy {
        OnConflict::Skip => Target::Skip(dest.to_owned()),
        OnConflict::Overwrite => Target::Write {
            path: dest.to_owned(),
            replaces: true,
        },
        OnConflict::Rename => Target::Write {
            path: unique_path(dest)?,
            replaces: false,
        },
    })
}

/// The first of `name (1).ext`, `name (2).ext`, ... that does not exist.
pub(crate) fn unique_path(dest: &Path) -> Result<PathBuf, NodeError> {
    let stem = dest.file_stem().unwrap_or_default().to_string_lossy();
    let extension = dest.extension().map(|ext| ext.to_string_lossy());
    for n in 1..=9999u32 {
        let name = match &extension {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = dest.with_file_name(name);
        if !exists(&candidate) {
            return Ok(candidate);
        }
    }
    Err(NodeError::new(format!(
        "cannot find a free name next to {}",
        dest.display()
    )))
}

/// Interprets a destination field: an existing folder, or a path ending in a separator, means
/// "into this folder, keeping the name"; anything else is the full target path.
pub(crate) fn target_in(destination: &str, name: &OsStr) -> PathBuf {
    let path = clean(destination);
    if destination.ends_with(['/', '\\']) || path.is_dir() {
        path.join(name)
    } else {
        path
    }
}

/// A path from user text, with the platform's separators (`a/b` becomes `a\b` on Windows) and
/// without a trailing separator.
pub(crate) fn clean(path: &str) -> PathBuf {
    let cleaned: PathBuf = Path::new(path).components().collect();
    if cleaned.as_os_str().is_empty() {
        PathBuf::from(path)
    } else {
        cleaned
    }
}

pub(crate) fn create_parent(path: &Path) -> Result<(), NodeError> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            fs::create_dir_all(parent).map_err(|err| fail("create folder", parent, err))
        }
        _ => Ok(()),
    }
}

/// The name of a file or folder, or an error for paths such as `/` or `..` that have none.
pub(crate) fn file_name(path: &Path) -> Result<&OsStr, NodeError> {
    path.file_name()
        .ok_or_else(|| NodeError::new(format!("{} has no file name", path.display())))
}

// --- describing files ---------------------------------------------------------------------------

/// `{ path, name, stem, extension, parent }` — the fields every file-producing node outputs, so
/// nodes chain through `{{ input.path }}`.
pub(crate) fn path_json(path: &Path) -> Value {
    let part = |value: Option<&OsStr>| value.unwrap_or_default().to_string_lossy().into_owned();
    json!({
        "path": text(path),
        "name": part(path.file_name()),
        "stem": part(path.file_stem()),
        "extension": part(path.extension()).to_lowercase(),
        "parent": path.parent().map(text).unwrap_or_default(),
    })
}

fn millis(time: io::Result<SystemTime>) -> Value {
    time.ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(Value::Null, |d| json!(d.as_millis() as u64))
}

/// [`path_json`] plus size, kind and timestamps.
pub(crate) fn file_json(path: &Path, meta: &fs::Metadata) -> Value {
    let mut value = path_json(path);
    let modified = meta.modified().ok();
    value["size"] = json!(meta.len());
    value["is_dir"] = json!(meta.is_dir());
    value["is_file"] = json!(meta.is_file());
    value["modified_ms"] = millis(meta.modified());
    value["created_ms"] = millis(meta.created());
    value["modified"] = modified.map_or(Value::Null, |time| json!(DateParts::of(time).iso()));
    value
}

// --- dates --------------------------------------------------------------------------------------

/// A UTC calendar date and time. (No time-zone database is bundled, so dates are UTC.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DateParts {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl DateParts {
    pub fn of(time: SystemTime) -> Self {
        let secs = match time.duration_since(UNIX_EPOCH) {
            Ok(after) => after.as_secs() as i64,
            Err(before) => -(before.duration().as_secs() as i64),
        };
        Self::from_unix(secs)
    }

    /// Civil date from seconds since the Unix epoch (Howard Hinnant's `civil_from_days`).
    pub fn from_unix(secs: i64) -> Self {
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400) as u32;
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = yoe + era * 400 + i64::from(month <= 2);
        Self {
            year,
            month,
            day,
            hour: rem / 3600,
            minute: rem % 3600 / 60,
            second: rem % 60,
        }
    }

    pub fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn time(&self) -> String {
        format!("{:02}-{:02}-{:02}", self.hour, self.minute, self.second)
    }

    pub fn iso(&self) -> String {
        format!(
            "{}T{:02}:{:02}:{:02}Z",
            self.date(),
            self.hour,
            self.minute,
            self.second
        )
    }
}

// --- name templates -----------------------------------------------------------------------------

/// Replaces `{token}` placeholders using `lookup`. Unknown tokens are an error, so typos surface.
pub(crate) fn fill_template(
    template: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<String, NodeError> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            return Err(NodeError::new(format!(
                "`{template}` has a `{{` without a closing `}}`"
            )));
        };
        let token = after[..end].trim();
        let value = lookup(token)
            .ok_or_else(|| NodeError::new(format!("`{{{token}}}` is not a known placeholder")))?;
        out.push_str(&value);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The placeholders about a file that rename and organize templates share.
pub(crate) fn file_token(path: &Path, modified: Option<SystemTime>, token: &str) -> Option<String> {
    let part = |value: Option<&OsStr>| value.unwrap_or_default().to_string_lossy().into_owned();
    let date = DateParts::of(modified.unwrap_or(UNIX_EPOCH));
    Some(match token {
        "name" => part(path.file_stem()),
        "ext" => part(path.extension()).to_lowercase(),
        "parent" => part(path.parent().and_then(Path::file_name)),
        "date" => date.date(),
        "time" => date.time(),
        "datetime" => format!("{}_{}", date.date(), date.time()),
        "year" => format!("{:04}", date.year),
        "month" => format!("{:02}", date.month),
        "day" => format!("{:02}", date.day),
        "type" => file_type(&part(path.extension())).to_owned(),
        _ => return None,
    })
}

/// A coarse kind for a file extension, used by "organize by type".
pub(crate) fn file_type(extension: &str) -> &'static str {
    match extension.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "svg" | "heic" | "tif" | "tiff"
        | "ico" | "raw" | "avif" => "Images",
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "flv" | "m4v" | "mpg" | "mpeg" => "Videos",
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" | "wma" => "Audio",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
        | "txt" | "rtf" | "md" | "csv" | "epub" => "Documents",
        "zip" | "tar" | "gz" | "tgz" | "7z" | "rar" | "bz2" | "xz" | "zst" => "Archives",
        "exe" | "msi" | "dmg" | "pkg" | "deb" | "rpm" | "appimage" | "apk" => "Installers",
        "rs" | "js" | "ts" | "tsx" | "jsx" | "py" | "java" | "c" | "cpp" | "h" | "cs" | "go"
        | "rb" | "php" | "html" | "css" | "json" | "xml" | "yml" | "yaml" | "toml" | "sh"
        | "ps1" | "sql" => "Code",
        _ => "Other",
    }
}

/// Rejects names that would escape their folder.
pub(crate) fn check_plain_name(name: &str) -> Result<(), NodeError> {
    let bad = name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\'])
        || name.contains('\0');
    if bad {
        return Err(NodeError::new(format!(
            "`{name}` is not a valid file name (it must not be empty or contain path separators)"
        )));
    }
    Ok(())
}

/// A relative path made only of normal components (`a/b/c`), or `None` when it is absolute,
/// contains `..`, or is empty. This is the zip-slip guard for archive entries and the check for
/// sub-folder templates.
pub(crate) fn safe_relative(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

// --- globbing -----------------------------------------------------------------------------------

/// Case-insensitive wildcard match: `*` is any run of characters, `?` exactly one.
pub(crate) fn glob_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let name: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
    let (mut p, mut n) = (0, 0);
    let mut backtrack: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            backtrack = Some((p, n));
            p += 1;
        } else if let Some((star, matched)) = backtrack {
            p = star + 1;
            n = matched + 1;
            backtrack = Some((star, matched + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// Matches `name` against `;`-separated alternatives (`*.jpg;*.png`). An empty pattern matches
/// everything.
pub(crate) fn glob_any(patterns: &str, name: &str) -> bool {
    let mut alternatives = patterns
        .split(';')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .peekable();
    alternatives.peek().is_none() || alternatives.any(|pattern| glob_match(pattern, name))
}

// --- copying ------------------------------------------------------------------------------------

/// `io::copy` in 64 KiB steps with a cancellation check between them.
pub(crate) fn copy_stream(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    token: &CancellationToken,
) -> Result<u64, NodeError> {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        check(token)?;
        let read = match reader.read(&mut buffer) {
            Ok(0) => return Ok(total),
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(NodeError::new(format!("read failed: {err}"))),
        };
        writer
            .write_all(&buffer[..read])
            .map_err(|err| NodeError::new(format!("write failed: {err}")))?;
        total += read as u64;
    }
}

/// Totals of a recursive copy.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CopyStats {
    pub files: u64,
    pub bytes: u64,
}

/// Copies a file, or a folder with everything in it. An existing destination folder is merged
/// into; existing files are replaced. Symbolic links to folders are not followed.
pub(crate) fn copy_tree(
    source: &Path,
    dest: &Path,
    token: &CancellationToken,
    stats: &mut CopyStats,
) -> Result<(), NodeError> {
    check(token)?;
    let meta = fs::metadata(source).map_err(|err| fail("read", source, err))?;
    if !meta.is_dir() {
        stats.bytes += fs::copy(source, dest).map_err(|err| fail("copy", source, err))?;
        stats.files += 1;
        return Ok(());
    }
    fs::create_dir_all(dest).map_err(|err| fail("create folder", dest, err))?;
    for entry in fs::read_dir(source).map_err(|err| fail("list", source, err))? {
        let entry = entry.map_err(|err| fail("list", source, err))?;
        let kind = entry
            .file_type()
            .map_err(|err| fail("read", &entry.path(), err))?;
        if kind.is_symlink() && entry.path().is_dir() {
            continue;
        }
        copy_tree(&entry.path(), &dest.join(entry.file_name()), token, stats)?;
    }
    Ok(())
}

/// Removes a file or a whole folder.
pub(crate) fn remove_any(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Deletes a file when dropped, unless [`TempFile::keep`] was called. Used for partial outputs
/// and script files, so cancellation never leaves them behind.
pub(crate) struct TempFile(Option<PathBuf>);

impl TempFile {
    pub fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    pub fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or(Path::new(""))
    }

    /// Moves the file to its final place.
    pub fn persist(mut self, dest: &Path) -> Result<(), NodeError> {
        let path = self.0.take().unwrap_or_default();
        fs::rename(&path, dest).map_err(|err| {
            let _ = fs::remove_file(&path);
            fail("write", dest, err)
        })
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// A sibling of `dest` to write to before renaming it into place: `.name.<id>.tmp.ext`. It keeps
/// the extension because tools such as FFmpeg pick the format from it.
pub(crate) fn partial_path(dest: &Path) -> PathBuf {
    let stem = dest.file_stem().unwrap_or_default().to_string_lossy();
    let name = match dest.extension() {
        Some(ext) => format!(
            ".{stem}.{}.tmp.{}",
            das_core::new_id(),
            ext.to_string_lossy()
        ),
        None => format!(".{stem}.{}.tmp", das_core::new_id()),
    };
    dest.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_converted_from_unix_time() {
        let epoch = DateParts::from_unix(0);
        assert_eq!(epoch.iso(), "1970-01-01T00:00:00Z");
        // 2024-02-29 23:59:58 UTC, a leap day.
        let leap = DateParts::from_unix(1_709_251_198);
        assert_eq!(leap.iso(), "2024-02-29T23:59:58Z");
        assert_eq!(DateParts::from_unix(1_798_156_800).date(), "2026-12-25");
        assert_eq!(DateParts::from_unix(-1).iso(), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn globs_match_case_insensitively() {
        assert!(glob_match("*.jpg", "Photo.JPG"));
        assert!(glob_match("report-??.pdf", "report-01.pdf"));
        assert!(!glob_match("report-??.pdf", "report-1.pdf"));
        assert!(glob_match("*a*b*", "xxaxxbxx"));
        assert!(!glob_match("*.png", "a.png.txt"));
        assert!(glob_match("*", ""));
        assert!(glob_any("*.jpg; *.png", "a.png"));
        assert!(glob_any("", "anything"));
        assert!(!glob_any("*.jpg;*.png", "a.gif"));
    }

    #[test]
    fn templates_fill_known_tokens_and_reject_unknown_ones() {
        let path = Path::new("/photos/trip/IMG_1.JPG");
        let lookup = |token: &str| file_token(path, Some(UNIX_EPOCH), token);
        assert_eq!(
            fill_template("{date}_{name}.{ext}", lookup).expect("fills"),
            "1970-01-01_IMG_1.jpg"
        );
        assert_eq!(
            fill_template("{type}/{year}-{month} {parent}", lookup).expect("fills"),
            "Images/1970-01 trip"
        );
        assert!(fill_template("{nope}", lookup).is_err());
        assert!(fill_template("{name", lookup).is_err());
    }

    #[test]
    fn unsafe_relative_paths_are_rejected() {
        assert_eq!(
            safe_relative(Path::new("a/./b")),
            Some(PathBuf::from("a/b"))
        );
        assert_eq!(safe_relative(Path::new("../evil")), None);
        assert_eq!(safe_relative(Path::new("a/../../evil")), None);
        assert_eq!(safe_relative(Path::new("/etc/passwd")), None);
        assert_eq!(safe_relative(Path::new("")), None);
        #[cfg(windows)]
        assert_eq!(safe_relative(Path::new("C:\\Windows\\x")), None);
    }

    #[test]
    fn conflict_policy_picks_the_target() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("a.txt");
        let fresh = resolve_conflict(&file, OnConflict::Skip).expect("resolves");
        assert_eq!(
            fresh,
            Target::Write {
                path: file.clone(),
                replaces: false
            }
        );

        fs::write(&file, "x").expect("write");
        fs::write(dir.path().join("a (1).txt"), "x").expect("write");
        assert_eq!(
            resolve_conflict(&file, OnConflict::Skip).expect("resolves"),
            Target::Skip(file.clone())
        );
        assert_eq!(
            resolve_conflict(&file, OnConflict::Overwrite).expect("resolves"),
            Target::Write {
                path: file.clone(),
                replaces: true
            }
        );
        assert_eq!(
            resolve_conflict(&file, OnConflict::Rename).expect("resolves"),
            Target::Write {
                path: dir.path().join("a (2).txt"),
                replaces: false
            }
        );
    }

    #[test]
    fn destination_folder_keeps_the_name() {
        let dir = tempfile::tempdir().expect("temp dir");
        let name = OsStr::new("a.txt");
        assert_eq!(target_in(&text(dir.path()), name), dir.path().join("a.txt"));
        assert_eq!(
            target_in("new-folder/", name),
            Path::new("new-folder").join("a.txt")
        );
        assert_eq!(target_in("b.txt", name), Path::new("b.txt"));
    }
}
