//! Archive nodes: compress to zip / tar.gz, extract zip / tar / tar.gz.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};

use das_core::{
    CancellationToken, ConfigField, Node, NodeCategory, NodeContext, NodeError, NodeMeta,
    NodeOutput, PathMode, async_trait,
};
use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use serde_json::{Value, json};

use crate::common::{
    DateParts, OnConflict, Target, TempFile, blocking, check, conflict_field, copy_stream,
    create_parent, fail, file_name, partial_path, path_json, resolve_conflict, text,
};

/// Extracted paths listed in the output; the counts always cover everything.
const MAX_LISTED: usize = 500;
/// Default for the "Maximum extracted size" field: 10 GB.
const DEFAULT_MAX_SIZE_MB: u64 = 10 * 1024;
/// Hard ceiling on the entries of one archive, so a crafted archive cannot fill a disk with
/// millions of empty files and folders. Not configurable.
const MAX_ENTRIES: u64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Zip,
    Tar,
    TarGz,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
        }
    }

    fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        if name.ends_with(".zip") {
            Some(Self::Zip)
        } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            Some(Self::TarGz)
        } else if name.ends_with(".tar") {
            Some(Self::Tar)
        } else {
            None
        }
    }

    /// The configured format, or the one the file name implies when it is `auto`.
    fn resolve(choice: &Value, path: &Path) -> Result<Self, NodeError> {
        match choice.as_str() {
            Some("zip") => Ok(Self::Zip),
            Some("tar") => Ok(Self::Tar),
            Some("tar.gz") => Ok(Self::TarGz),
            _ => Self::from_path(path).ok_or_else(|| {
                NodeError::new(format!(
                    "cannot tell the archive format of {} from its name; choose the format",
                    path.display()
                ))
            }),
        }
    }
}

/// One thing to put into an archive: a file or folder on disk and its name inside the archive.
struct Item {
    path: PathBuf,
    name: String,
    is_dir: bool,
}

/// Expands the sources into every file and folder below them, with `/`-separated archive names
/// rooted at each source's own name.
fn collect(sources: &[PathBuf], token: &CancellationToken) -> Result<Vec<Item>, NodeError> {
    let mut items = Vec::new();
    let mut roots: Vec<String> = Vec::new();
    for source in sources {
        let root = file_name(source)?.to_string_lossy().into_owned();
        if roots.contains(&root) {
            return Err(NodeError::new(format!(
                "two sources are both named `{root}`; they would overwrite each other in the archive"
            )));
        }
        roots.push(root.clone());
        let mut pending = vec![(source.clone(), root)];
        while let Some((path, name)) = pending.pop() {
            check(token)?;
            let meta = fs::metadata(&path).map_err(|err| fail("read", &path, err))?;
            if meta.is_dir() {
                let mut children: Vec<_> = fs::read_dir(&path)
                    .map_err(|err| fail("list", &path, err))?
                    .flatten()
                    .map(|entry| entry.file_name())
                    .collect();
                children.sort();
                for child in children.into_iter().rev() {
                    let child_name = format!("{name}/{}", child.to_string_lossy());
                    pending.push((path.join(child), child_name));
                }
            }
            items.push(Item {
                path,
                name,
                is_dir: meta.is_dir(),
            });
        }
    }
    Ok(items)
}

#[cfg(unix)]
fn unix_mode(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o777
}

#[cfg(not(unix))]
fn unix_mode(meta: &fs::Metadata) -> u32 {
    if meta.is_dir() { 0o755 } else { 0o644 }
}

fn write_zip(items: &[Item], out: File, token: &CancellationToken) -> Result<(), NodeError> {
    let io_err =
        |err: zip::result::ZipError| NodeError::new(format!("cannot write the zip: {err}"));
    let mut writer = zip::ZipWriter::new(BufWriter::new(out));
    for item in items {
        check(token)?;
        let meta = fs::metadata(&item.path).map_err(|err| fail("read", &item.path, err))?;
        let mut options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(unix_mode(&meta))
            .large_file(meta.len() >= u64::from(u32::MAX));
        if let Ok(modified) = meta.modified() {
            let date = DateParts::of(modified);
            if let Ok(stamp) = zip::DateTime::from_date_and_time(
                u16::try_from(date.year).unwrap_or(1980),
                date.month as u8,
                date.day as u8,
                date.hour as u8,
                date.minute as u8,
                date.second as u8,
            ) {
                options = options.last_modified_time(stamp);
            }
        }
        if item.is_dir {
            writer
                .add_directory(item.name.as_str(), options)
                .map_err(io_err)?;
        } else {
            writer
                .start_file(item.name.as_str(), options)
                .map_err(io_err)?;
            let mut file = File::open(&item.path).map_err(|err| fail("read", &item.path, err))?;
            copy_stream(&mut file, &mut writer, token)?;
        }
    }
    let mut out = writer.finish().map_err(io_err)?;
    out.flush()
        .map_err(|err| NodeError::new(format!("cannot write the zip: {err}")))
}

fn write_tar_gz(items: &[Item], out: File, token: &CancellationToken) -> Result<(), NodeError> {
    let io_err = |err: io::Error| NodeError::new(format!("cannot write the archive: {err}"));
    let encoder = GzEncoder::new(BufWriter::new(out), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    for item in items {
        check(token)?;
        if item.is_dir {
            builder.append_dir(&item.name, &item.path).map_err(io_err)?;
        } else {
            let mut file = File::open(&item.path).map_err(|err| fail("read", &item.path, err))?;
            builder.append_file(&item.name, &mut file).map_err(io_err)?;
        }
    }
    let encoder = builder.into_inner().map_err(io_err)?;
    encoder.finish().map_err(io_err)?.flush().map_err(io_err)
}

/// `archive.compress`
pub struct Compress;

#[async_trait]
impl Node for Compress {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("archive.compress", "Compress", NodeCategory::Archive)
            .description("Packs files and folders into a .zip or .tar.gz archive.")
            .icon("file-archive")
            .field(
                ConfigField::list("sources", "Files and folders")
                    .required()
                    .placeholder("{{ input.path }}")
                    .description("Each item is added under its own name; folders are added with their contents."),
            )
            .field(
                ConfigField::path("destination", "Archive file", PathMode::File)
                    .for_writing()
                    .required()
                    .placeholder("backup.zip"),
            )
            .field(
                ConfigField::select(
                    "format",
                    "Format",
                    &[
                        ("auto", "From the file name"),
                        ("zip", "Zip"),
                        ("tar.gz", "Tar (gzip)"),
                    ],
                )
                .default("auto"),
            )
            .field(conflict_field("rename"))
            .output_field("path", "string", "The archive that was written.")
            .output_field("name", "string", "File name of the archive.")
            .output_field("format", "string", "`zip` or `tar.gz`.")
            .output_field("files", "number", "Number of files packed.")
            .output_field("size", "number", "Size of the archive in bytes.")
            .output_field("skipped", "boolean", "True when the archive existed and was left alone.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let sources: Vec<PathBuf> = ctx
            .get("sources")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|source| !source.is_empty())
            .map(PathBuf::from)
            .collect();
        if sources.is_empty() {
            return Err(NodeError::new("Files and folders is required"));
        }
        let destination = PathBuf::from(ctx.str("destination")?);
        let format = Format::resolve(ctx.get("format"), &destination)?;
        if format == Format::Tar {
            return Err(NodeError::new(
                "plain .tar archives are not written; use .tar.gz or .zip",
            ));
        }
        let policy = OnConflict::from_ctx(ctx);
        let output = blocking(ctx, move |token| {
            let dest = match resolve_conflict(&destination, policy)? {
                Target::Skip(existing) => {
                    let mut output = path_json(&existing);
                    output["skipped"] = json!(true);
                    return Ok(output);
                }
                Target::Write { path, .. } => path,
            };
            let items = collect(&sources, token)?;
            create_parent(&dest)?;
            // Written next to the destination and renamed, so a failed or cancelled run leaves
            // no half archive behind.
            let partial = TempFile::new(partial_path(&dest));
            let out = File::create(partial.path()).map_err(|err| fail("write", &dest, err))?;
            match format {
                Format::Zip => write_zip(&items, out, token)?,
                _ => write_tar_gz(&items, out, token)?,
            }
            partial.persist(&dest)?;
            let mut output = path_json(&dest);
            output["skipped"] = json!(false);
            output["files"] = json!(items.iter().filter(|item| !item.is_dir).count());
            output["size"] = json!(fs::metadata(&dest).map(|meta| meta.len()).unwrap_or(0));
            Ok(output)
        })
        .await?;
        let mut output = output;
        output["format"] = json!(format.name());
        if output["skipped"] == true {
            ctx.info(format!(
                "skipped: {} already exists",
                output["path"].as_str().unwrap_or("")
            ));
        } else {
            ctx.info(format!(
                "packed {} file(s) into {} ({} bytes)",
                output["files"],
                output["path"].as_str().unwrap_or(""),
                output["size"]
            ));
        }
        Ok(NodeOutput::new(output))
    }
}

/// Totals of an extraction.
#[derive(Debug, Default)]
struct Extracted {
    files: Vec<String>,
    count: u64,
    skipped: u64,
    ignored: u64,
    bytes: u64,
}

/// What an extraction may write at most.
#[derive(Debug, Clone, Copy)]
struct Limits {
    /// Total bytes of all extracted files.
    bytes: u64,
    /// Entries (files, folders and ignored entries) in the archive.
    entries: u64,
}

/// Writes archive entries below one folder and nowhere else.
struct Extractor<'a> {
    root: PathBuf,
    /// `root` with links resolved, for the containment check.
    canonical: PathBuf,
    policy: OnConflict,
    limits: Limits,
    token: &'a CancellationToken,
    entries: u64,
    done: Extracted,
}

impl Extractor<'_> {
    fn refused(&self, name: &Path) -> NodeError {
        NodeError::new(format!(
            "extraction refused: the entry `{}` would be written outside {}",
            name.display(),
            self.root.display()
        ))
    }

    /// Counts one archive entry against the entry ceiling.
    fn entry(&mut self) -> Result<(), NodeError> {
        check(self.token)?;
        self.entries += 1;
        if self.entries > self.limits.entries {
            return Err(NodeError::new(format!(
                "extraction stopped: the archive has more than {} entries, which is the fixed \
                 safety limit of this step; what was extracted so far is in {}",
                self.limits.entries,
                self.root.display()
            )));
        }
        Ok(())
    }

    /// Maps an entry name to a path below the destination, or `None` for an entry that names
    /// the destination itself (`./`, as written by `tar -C dir .`).
    ///
    /// Names that are absolute or climb out with `..` fail the whole extraction (zip-slip), as
    /// does a path that leaves the destination through a link that is already on disk. The
    /// check runs before any folder is created, so nothing is ever created outside either.
    fn target(&self, name: &Path) -> Result<Option<PathBuf>, NodeError> {
        let mut relative = PathBuf::new();
        for component in name.components() {
            match component {
                Component::Normal(part) => relative.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(self.refused(name));
                }
            }
        }
        if relative.as_os_str().is_empty() {
            return Ok(None);
        }
        let target = self.root.join(relative);
        // The nearest ancestor that exists (as a file, folder or link, dangling or not) decides
        // where the missing folders below it would be created.
        let mut existing = target.parent().unwrap_or(&self.root);
        while fs::symlink_metadata(existing).is_err() {
            existing = existing.parent().ok_or_else(|| self.refused(name))?;
        }
        let inside =
            fs::canonicalize(existing).is_ok_and(|existing| existing.starts_with(&self.canonical));
        if !inside {
            return Err(self.refused(name));
        }
        create_parent(&target)?;
        Ok(Some(target))
    }

    fn directory(&mut self, name: &Path) -> Result<(), NodeError> {
        self.entry()?;
        match self.target(name)? {
            Some(target) => {
                fs::create_dir_all(&target).map_err(|err| fail("create folder", &target, err))
            }
            None => Ok(()),
        }
    }

    /// Opens `path` for writing without ever following a link that is already there: opening a
    /// link would write to whatever it points at, which can be outside the destination.
    fn create(&self, path: &Path) -> Result<File, NodeError> {
        let is_link = |path: &Path| {
            fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
        };
        if is_link(path) {
            if self.policy != OnConflict::Overwrite {
                return Err(NodeError::new(format!(
                    "cannot extract to {}: a link with that name is in the way",
                    path.display()
                )));
            }
            // Replace the link itself, not its target.
            fs::remove_file(path)
                .or_else(|_| fs::remove_dir(path))
                .map_err(|err| fail("replace", path, err))?;
        }
        let opened = if fs::symlink_metadata(path).is_ok() {
            // A regular file that is being overwritten.
            OpenOptions::new().write(true).truncate(true).open(path)
        } else {
            OpenOptions::new().write(true).create_new(true).open(path)
        };
        opened.map_err(|err| fail("write", path, err))
    }

    /// Writes one file entry; returns the file so the caller can restore metadata, or `None`
    /// when the entry was skipped.
    fn file(
        &mut self,
        name: &Path,
        data: &mut dyn Read,
    ) -> Result<Option<(PathBuf, File)>, NodeError> {
        self.entry()?;
        let Some(target) = self.target(name)? else {
            // A file cannot be the destination folder itself.
            self.done.ignored += 1;
            return Ok(None);
        };
        let path = match resolve_conflict(&target, self.policy)? {
            Target::Skip(_) => {
                self.done.skipped += 1;
                return Ok(None);
            }
            Target::Write { path, replaces } => {
                if replaces && path.is_dir() {
                    return Err(NodeError::new(format!(
                        "cannot overwrite the folder {} with a file from the archive",
                        path.display()
                    )));
                }
                path
            }
        };
        let mut out = self.create(&path)?;
        // One byte more than what is left of the budget is enough to notice an overrun.
        let room = self.limits.bytes.saturating_sub(self.done.bytes);
        let mut limited = data.take(room.saturating_add(1));
        let copied = match copy_stream(&mut limited, &mut out, self.token) {
            Ok(bytes) if bytes > room => Err(NodeError::new(format!(
                "extraction stopped: the archive unpacks to more than {} MB. If that is \
                 expected, raise \"Maximum extracted size (MB)\" on this step. What was \
                 extracted so far is in {}",
                self.limits.bytes / (1024 * 1024),
                self.root.display()
            ))),
            other => other,
        };
        match copied {
            Ok(bytes) => self.done.bytes += bytes,
            Err(err) => {
                drop(out);
                let _ = fs::remove_file(&path);
                return Err(err);
            }
        }
        self.done.count += 1;
        if self.done.files.len() < MAX_LISTED {
            self.done.files.push(text(&path));
        }
        Ok(Some((path, out)))
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: Option<u32>) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(mode) = mode {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777));
    }
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: Option<u32>) {}

fn extract_zip(archive: &Path, extractor: &mut Extractor<'_>) -> Result<(), NodeError> {
    let bad = |err: zip::result::ZipError| fail("read", archive, err);
    let file = File::open(archive).map_err(|err| fail("open", archive, err))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(bad)?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(bad)?;
        // Use the raw name: `enclosed_name` would silently drop unsafe entries, and a refused
        // extraction is the clearer outcome.
        let name = PathBuf::from(entry.name().map_err(bad)?.replace('\\', "/"));
        if entry.is_symlink() {
            extractor.entry()?;
            extractor.done.ignored += 1;
        } else if entry.is_dir() {
            extractor.directory(&name)?;
        } else {
            let mode = entry.unix_mode();
            if let Some((path, _)) = extractor.file(&name, &mut entry)? {
                set_mode(&path, mode);
            }
        }
    }
    Ok(())
}

fn extract_tar(
    reader: impl Read,
    archive: &Path,
    extractor: &mut Extractor<'_>,
) -> Result<(), NodeError> {
    let bad = |err: io::Error| fail("read", archive, err);
    let mut tar = tar::Archive::new(reader);
    for entry in tar.entries().map_err(bad)? {
        let mut entry = entry.map_err(bad)?;
        let name = entry.path().map_err(bad)?.into_owned();
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            extractor.directory(&name)?;
        } else if kind.is_file() {
            let mode = entry.header().mode().ok();
            let modified = entry.header().mtime().ok();
            if let Some((path, out)) = extractor.file(&name, &mut entry)? {
                if let Some(secs) = modified {
                    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
                    let _ = out.set_modified(time);
                }
                set_mode(&path, mode);
            }
        } else if !matches!(
            kind,
            tar::EntryType::XGlobalHeader | tar::EntryType::XHeader | tar::EntryType::GNULongName
        ) {
            // Links and device files are never created: they are how archives escape a folder.
            extractor.entry()?;
            extractor.done.ignored += 1;
        }
    }
    Ok(())
}

/// Unpacks `source` into `dest` (created if missing).
fn extract(
    source: &Path,
    dest: PathBuf,
    format: Format,
    policy: OnConflict,
    limits: Limits,
    token: &CancellationToken,
) -> Result<Extracted, NodeError> {
    if !source.is_file() {
        return Err(NodeError::new(format!(
            "cannot open {}: it is not a file",
            source.display()
        )));
    }
    fs::create_dir_all(&dest).map_err(|err| fail("create folder", &dest, err))?;
    let mut extractor = Extractor {
        canonical: fs::canonicalize(&dest).map_err(|err| fail("open", &dest, err))?,
        root: dest,
        policy,
        limits,
        token,
        entries: 0,
        done: Extracted::default(),
    };
    match format {
        Format::Zip => extract_zip(source, &mut extractor)?,
        Format::Tar | Format::TarGz => {
            let file = File::open(source).map_err(|err| fail("open", source, err))?;
            let reader = BufReader::new(file);
            if format == Format::TarGz {
                extract_tar(MultiGzDecoder::new(reader), source, &mut extractor)?;
            } else {
                extract_tar(reader, source, &mut extractor)?;
            }
        }
    }
    Ok(extractor.done)
}

/// `archive.extract`
pub struct Extract;

#[async_trait]
impl Node for Extract {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("archive.extract", "Extract", NodeCategory::Archive)
            .description("Unpacks a .zip, .tar or .tar.gz archive into a folder.")
            .icon("package-open")
            .field(
                ConfigField::path("archive", "Archive", PathMode::File)
                    .required()
                    .default("{{ input.path }}"),
            )
            .field(
                ConfigField::path("destination", "Extract into", PathMode::Directory)
                    .required()
                    .description(
                        "Created if missing. Nothing is ever written outside this folder.",
                    ),
            )
            .field(
                ConfigField::select(
                    "format",
                    "Format",
                    &[
                        ("auto", "From the file name"),
                        ("zip", "Zip"),
                        ("tar", "Tar"),
                        ("tar.gz", "Tar (gzip)"),
                    ],
                )
                .default("auto"),
            )
            .field(conflict_field("rename"))
            .field(
                ConfigField::number("max_size_mb", "Maximum extracted size (MB)")
                    .default(DEFAULT_MAX_SIZE_MB)
                    .integer()
                    .range(Some(1.0), None)
                    .description(
                        "Extraction stops with an error once the unpacked files add up to more \
                         than this (default 10240 MB = 10 GB). It protects the disk from \
                         archives that are tiny to download and huge to unpack; raise it for \
                         archives that really are larger. An archive may also hold at most \
                         1,000,000 entries.",
                    ),
            )
            .output_field(
                "path",
                "string",
                "The folder the archive was extracted into.",
            )
            .output_field("count", "number", "Files extracted.")
            .output_field(
                "skipped",
                "number",
                "Files left alone because they existed.",
            )
            .output_field(
                "ignored",
                "number",
                "Links and special entries that were not extracted.",
            )
            .output_field("size", "number", "Total bytes extracted.")
            .output_field("files", "array", "Paths of the first 500 extracted files.")
            .output_field("archive", "string", "The archive that was read.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let archive = PathBuf::from(ctx.str("archive")?);
        let destination = PathBuf::from(ctx.str("destination")?);
        let format = Format::resolve(ctx.get("format"), &archive)?;
        let policy = OnConflict::from_ctx(ctx);
        let (source, dest) = (archive.clone(), destination.clone());
        let max_mb = ctx
            .get("max_size_mb")
            .as_f64()
            .filter(|mb| *mb >= 1.0)
            .unwrap_or(DEFAULT_MAX_SIZE_MB as f64);
        let limits = Limits {
            bytes: (max_mb * 1024.0 * 1024.0) as u64,
            entries: MAX_ENTRIES,
        };
        let done = blocking(ctx, move |token| {
            extract(&source, dest, format, policy, limits, token)
        })
        .await?;
        ctx.info(format!(
            "extracted {} file(s) ({} bytes) into {}",
            done.count,
            done.bytes,
            destination.display()
        ));
        if done.skipped > 0 {
            ctx.info(format!("skipped {} existing file(s)", done.skipped));
        }
        if done.ignored > 0 {
            ctx.warn(format!(
                "ignored {} link or special entr(ies); only files and folders are extracted",
                done.ignored
            ));
        }
        Ok(NodeOutput::new(json!({
            "path": text(&destination),
            "archive": text(&archive),
            "count": done.count,
            "skipped": done.skipped,
            "ignored": done.ignored,
            "size": done.bytes,
            "files": done.files,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use das_core::testing::NodeTester;
    use tempfile::tempdir;

    fn run(node: &dyn Node, config: Value) -> Result<Value, NodeError> {
        NodeTester::new()
            .config(config)
            .run(node)
            .map(|out| out.data)
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
    }

    /// `<dir>/data/{a.txt, sub/b.txt, empty/}` and `<dir>/single.txt`.
    fn seed(dir: &Path) -> (PathBuf, PathBuf) {
        let data = dir.join("data");
        fs::create_dir_all(data.join("sub")).expect("mkdir");
        fs::create_dir_all(data.join("empty")).expect("mkdir");
        fs::write(data.join("a.txt"), "alpha").expect("write");
        fs::write(data.join("sub").join("b.txt"), "beta".repeat(5000)).expect("write");
        let single = dir.join("single.txt");
        fs::write(&single, "single").expect("write");
        (data, single)
    }

    fn round_trip(archive_name: &str, format: &str) {
        let dir = tempdir().expect("temp dir");
        let (data, single) = seed(dir.path());
        let archive = dir.path().join(archive_name);

        let out = run(
            &Compress,
            json!({ "sources": [text(&data), text(&single)], "destination": text(&archive) }),
        )
        .expect("compresses");
        assert_eq!(out["format"], format);
        assert_eq!(out["files"], 3);
        assert_eq!(out["path"], text(&archive));
        let size = out["size"].as_u64().expect("size");
        assert!(
            size > 0 && size < 20_000,
            "repetitive data compresses: {size}"
        );
        let leftovers = fs::read_dir(dir.path())
            .expect("list")
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
            .count();
        assert_eq!(leftovers, 0, "no partial file is left behind");

        let dest = dir.path().join("out");
        let out = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dest) }),
        )
        .expect("extracts");
        assert_eq!(out["count"], 3);
        assert_eq!(out["size"], 5 + 20_000 + 6);
        assert_eq!(read(&dest.join("data").join("a.txt")), "alpha");
        assert_eq!(
            read(&dest.join("data").join("sub").join("b.txt")).len(),
            20_000
        );
        assert_eq!(read(&dest.join("single.txt")), "single");
        assert!(dest.join("data").join("empty").is_dir());
        assert_eq!(out["files"].as_array().expect("files").len(), 3);
    }

    #[test]
    fn zip_round_trip() {
        round_trip("backup.zip", "zip");
    }

    #[test]
    fn tar_gz_round_trip() {
        round_trip("backup.tar.gz", "tar.gz");
        round_trip("backup.tgz", "tar.gz");
    }

    #[test]
    fn plain_tar_is_extracted() {
        let dir = tempdir().expect("temp dir");
        let archive = dir.path().join("a.tar");
        let mut builder = tar::Builder::new(File::create(&archive).expect("create"));
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "dir/hello.txt", &b"hello"[..])
            .expect("append");
        builder.into_inner().expect("finish");

        let dest = dir.path().join("out");
        let out = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dest) }),
        )
        .expect("extracts");
        assert_eq!(out["count"], 1);
        assert_eq!(read(&dest.join("dir").join("hello.txt")), "hello");
    }

    #[test]
    fn compress_honours_conflicts_and_validates_sources() {
        let dir = tempdir().expect("temp dir");
        let (_, single) = seed(dir.path());
        let archive = dir.path().join("a.zip");
        let config = |policy: &str| json!({ "sources": [text(&single)], "destination": text(&archive), "on_conflict": policy });
        fs::write(&archive, "not a zip").expect("write");

        assert_eq!(
            run(&Compress, config("skip")).expect("skips")["skipped"],
            true
        );
        assert_eq!(read(&archive), "not a zip");
        let out = run(&Compress, config("rename")).expect("renames");
        assert_eq!(out["name"], "a (1).zip");
        run(&Compress, config("overwrite")).expect("overwrites");
        assert!(zip::ZipArchive::new(File::open(&archive).expect("open")).is_ok());

        let err = run(
            &Compress,
            json!({ "sources": [text(&dir.path().join("missing"))], "destination": text(&archive) }),
        )
        .expect_err("fails");
        assert!(err.to_string().contains("missing"), "{err}");
        let err = run(
            &Compress,
            json!({ "sources": [text(&single)], "destination": text(&dir.path().join("a.rar")) }),
        )
        .expect_err("fails");
        assert!(err.to_string().contains("archive format"), "{err}");
    }

    #[test]
    fn extract_honours_conflicts() {
        let dir = tempdir().expect("temp dir");
        let (_, single) = seed(dir.path());
        let archive = dir.path().join("a.zip");
        run(
            &Compress,
            json!({ "sources": [text(&single)], "destination": text(&archive) }),
        )
        .expect("compresses");
        let dest = dir.path().join("out");
        let config = |policy: &str| json!({ "archive": text(&archive), "destination": text(&dest), "on_conflict": policy });
        fs::create_dir(&dest).expect("mkdir");
        fs::write(dest.join("single.txt"), "mine").expect("write");

        let out = run(&Extract, config("skip")).expect("skips");
        assert_eq!(
            (out["count"].as_u64(), out["skipped"].as_u64()),
            (Some(0), Some(1))
        );
        assert_eq!(read(&dest.join("single.txt")), "mine");

        run(&Extract, config("rename")).expect("renames");
        assert_eq!(read(&dest.join("single.txt")), "mine");
        assert_eq!(read(&dest.join("single (1).txt")), "single");

        run(&Extract, config("overwrite")).expect("overwrites");
        assert_eq!(read(&dest.join("single.txt")), "single");
    }

    #[test]
    fn zip_slip_is_refused() {
        let dir = tempdir().expect("temp dir");
        let archive = dir.path().join("evil.zip");
        let mut writer = zip::ZipWriter::new(File::create(&archive).expect("create"));
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("ok.txt", options).expect("start");
        writer.write_all(b"fine").expect("write");
        writer
            .start_file("../../escaped.txt", options)
            .expect("start");
        writer.write_all(b"evil").expect("write");
        writer.finish().expect("finish");

        let dest = dir.path().join("deep").join("out");
        let err = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dest) }),
        )
        .expect_err("refused");
        assert!(err.to_string().contains("extraction refused"), "{err}");
        assert!(err.to_string().contains("escaped.txt"), "{err}");
        assert!(!dir.path().join("escaped.txt").exists());
        assert!(!dir.path().join("deep").join("escaped.txt").exists());
    }

    #[test]
    fn absolute_zip_entries_are_refused() {
        let dir = tempdir().expect("temp dir");
        let archive = dir.path().join("abs.zip");
        let outside = dir.path().join("outside.txt");
        let mut writer = zip::ZipWriter::new(File::create(&archive).expect("create"));
        writer
            .start_file(text(&outside), zip::write::SimpleFileOptions::default())
            .expect("start");
        writer.write_all(b"evil").expect("write");
        writer.finish().expect("finish");

        let err = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dir.path().join("out")) }),
        )
        .expect_err("refused");
        assert!(err.to_string().contains("extraction refused"), "{err}");
        assert!(!outside.exists());
    }

    #[test]
    fn tar_slip_and_links_are_refused_or_ignored() {
        let dir = tempdir().expect("temp dir");

        // A symlink entry pointing out of the destination, then a file written "through" it.
        let archive = dir.path().join("link.tar");
        let mut builder = tar::Builder::new(File::create(&archive).expect("create"));
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Symlink);
        link.set_size(0);
        builder
            .append_link(&mut link, "escape", dir.path())
            .expect("append link");
        let mut header = tar::Header::new_gnu();
        header.set_size(4);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "escape/pwned.txt", &b"evil"[..])
            .expect("append");
        builder.into_inner().expect("finish");

        let dest = dir.path().join("out");
        let out = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dest) }),
        )
        .expect("extracts safely");
        assert_eq!(out["ignored"], 1, "the link is not created");
        assert!(!dir.path().join("pwned.txt").exists());
        assert_eq!(read(&dest.join("escape").join("pwned.txt")), "evil");

        // A `..` entry. `tar::Builder` refuses to write one, so the name is patched in by hand.
        let archive = dir.path().join("dotdot.tar");
        let mut header = tar::Header::new_gnu();
        let name = b"../escaped.txt";
        header.as_old_mut().name[..name.len()].copy_from_slice(name);
        header.set_size(4);
        header.set_mode(0o644);
        header.set_cksum();
        let mut bytes = header.as_bytes().to_vec();
        bytes.extend_from_slice(b"evil");
        bytes.resize(512 * 4, 0);
        fs::write(&archive, bytes).expect("write");

        let err = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dir.path().join("out2")) }),
        )
        .expect_err("refused");
        assert!(err.to_string().contains("extraction refused"), "{err}");
        assert!(!dir.path().join("escaped.txt").exists());
    }

    #[test]
    fn a_broken_archive_fails_clearly() {
        let dir = tempdir().expect("temp dir");
        let archive = dir.path().join("broken.zip");
        fs::write(&archive, "this is not a zip file").expect("write");
        let err = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dir.path().join("out")) }),
        )
        .expect_err("fails");
        assert!(err.to_string().contains("cannot read"), "{err}");
        assert!(err.to_string().contains("broken.zip"), "{err}");
    }
    /// One raw tar entry with exactly this name; `tar::Builder` would tidy `./` and `..` away.
    fn raw_entry(name: &str, kind: tar::EntryType, data: &[u8]) -> Vec<u8> {
        let mut header = tar::Header::new_gnu();
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_entry_type(kind);
        header.set_size(data.len() as u64);
        header.set_mode(if kind.is_dir() { 0o755 } else { 0o644 });
        header.set_cksum();
        let mut bytes = header.as_bytes().to_vec();
        bytes.extend_from_slice(data);
        bytes.resize(bytes.len().div_ceil(512) * 512, 0);
        bytes
    }

    #[test]
    fn a_tarball_rooted_at_dot_is_extracted() {
        // The layout `tar czf x.tar.gz -C dir .` produces.
        let dir = tempdir().expect("temp dir");
        let mut tar = Vec::new();
        tar.extend(raw_entry("./", tar::EntryType::Directory, b""));
        tar.extend(raw_entry("./a.txt", tar::EntryType::Regular, b"alpha"));
        tar.extend(raw_entry("./sub/", tar::EntryType::Directory, b""));
        tar.extend(raw_entry("./sub/b.txt", tar::EntryType::Regular, b"beta"));
        tar.extend(vec![0u8; 1024]);
        let archive = dir.path().join("rooted.tar.gz");
        let mut encoder =
            GzEncoder::new(File::create(&archive).expect("create"), Compression::fast());
        encoder.write_all(&tar).expect("write");
        encoder.finish().expect("finish");

        let dest = dir.path().join("out");
        let out = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dest) }),
        )
        .expect("extracts");
        assert_eq!(out["count"], 2, "{out}");
        assert_eq!(out["ignored"], 0, "{out}");
        assert_eq!(read(&dest.join("a.txt")), "alpha");
        assert_eq!(read(&dest.join("sub").join("b.txt")), "beta");

        // `..` is still refused when it hides behind a `./` prefix.
        let mut tar = raw_entry("./../escaped.txt", tar::EntryType::Regular, b"evil");
        tar.extend(vec![0u8; 1024]);
        let archive = dir.path().join("dotdot.tar");
        fs::write(&archive, tar).expect("write");
        let err = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dir.path().join("out2")) }),
        )
        .expect_err("refused");
        assert!(err.to_string().contains("extraction refused"), "{err}");
        assert!(!dir.path().join("escaped.txt").exists());
    }

    fn zip_of(path: &Path, entries: &[(&str, &[u8])]) {
        let mut writer = zip::ZipWriter::new(File::create(path).expect("create"));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            writer.start_file(*name, options).expect("start");
            writer.write_all(data).expect("write");
        }
        writer.finish().expect("finish");
    }

    #[test]
    fn an_archive_bomb_stops_at_the_size_limit() {
        let dir = tempdir().expect("temp dir");
        let archive = dir.path().join("bomb.zip");
        // 3 MB of zeros: a few kilobytes as an archive.
        let zeros = vec![0u8; 1024 * 1024];
        zip_of(
            &archive,
            &[
                ("one.bin", &zeros),
                ("two.bin", &zeros),
                ("three.bin", &zeros),
            ],
        );
        assert!(fs::metadata(&archive).expect("stat").len() < 64 * 1024);

        let dest = dir.path().join("out");
        let err = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dest), "max_size_mb": 2 }),
        )
        .expect_err("stops");
        let message = err.to_string();
        assert!(message.contains("more than 2 MB"), "{message}");
        assert!(
            message.contains("Maximum extracted size"),
            "says how to raise it: {message}"
        );
        assert!(
            !dest.join("three.bin").exists(),
            "the entry over the limit is removed"
        );
        let written: u64 = fs::read_dir(&dest)
            .expect("list")
            .map(|entry| entry.expect("entry").metadata().expect("stat").len())
            .sum();
        assert!(written <= 2 * 1024 * 1024, "{written} bytes written");

        // Exactly at the limit is fine, and so is the default.
        let dest = dir.path().join("fits");
        let out = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dest), "max_size_mb": 3 }),
        )
        .expect("fits");
        assert_eq!(out["count"], 3);
        let out = run(
            &Extract,
            json!({ "archive": text(&archive), "destination": text(&dir.path().join("default")) }),
        )
        .expect("the default limit is far above 3 MB");
        assert_eq!(out["size"], 3 * 1024 * 1024);
    }

    #[test]
    fn the_entry_ceiling_stops_an_archive_with_too_many_entries() {
        let dir = tempdir().expect("temp dir");
        let archive = dir.path().join("many.zip");
        zip_of(
            &archive,
            &[
                ("1.txt", b"1"),
                ("2.txt", b"2"),
                ("3.txt", b"3"),
                ("4.txt", b"4"),
            ],
        );
        let token = CancellationToken::new();
        let limits = Limits {
            bytes: u64::MAX,
            entries: 3,
        };
        let dest = dir.path().join("out");
        let err = extract(
            &archive,
            dest.clone(),
            Format::Zip,
            OnConflict::Rename,
            limits,
            &token,
        )
        .expect_err("stops");
        assert!(err.to_string().contains("more than 3 entries"), "{err}");
        assert!(!dest.join("4.txt").exists());

        let limits = Limits {
            bytes: u64::MAX,
            entries: 4,
        };
        let done = extract(
            &archive,
            dir.path().join("ok"),
            Format::Zip,
            OnConflict::Rename,
            limits,
            &token,
        )
        .expect("four entries are allowed");
        assert_eq!(done.count, 4);
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_link_is_never_written_through() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().expect("temp dir");
        let archive = dir.path().join("a.zip");
        zip_of(
            &archive,
            &[("note.txt", b"from the archive"), ("sub/deep/x.txt", b"x")],
        );
        let victim = dir.path().join("victim.txt");
        let outside = dir.path().join("outside");
        let extract_into = |dest: &Path, policy: &str| {
            run(
                &Extract,
                json!({ "archive": text(&archive), "destination": text(dest), "on_conflict": policy }),
            )
        };

        // Overwrite: the link is replaced by a real file; what it pointed at is untouched.
        fs::write(&victim, "safe").expect("write");
        let dest = dir.path().join("overwrite");
        fs::create_dir_all(&dest).expect("mkdir");
        symlink(&victim, dest.join("note.txt")).expect("symlink");
        extract_into(&dest, "overwrite").expect("extracts");
        assert_eq!(
            read(&victim),
            "safe",
            "nothing was written through the link"
        );
        assert_eq!(read(&dest.join("note.txt")), "from the archive");
        let meta = fs::symlink_metadata(dest.join("note.txt")).expect("stat");
        assert!(meta.file_type().is_file(), "the link became a regular file");

        // Keep both: the entry gets a new name next to the link.
        let dest = dir.path().join("rename");
        fs::create_dir_all(&dest).expect("mkdir");
        symlink(&victim, dest.join("note.txt")).expect("symlink");
        extract_into(&dest, "rename").expect("extracts");
        assert_eq!(read(&victim), "safe");
        assert_eq!(read(&dest.join("note (1).txt")), "from the archive");

        // A dangling link: creating a file at its path would create the link's target. The
        // name counts as taken, with every policy.
        let dest = dir.path().join("dangling");
        fs::create_dir_all(&dest).expect("mkdir");
        let ghost = dir.path().join("ghost.txt");
        symlink(&ghost, dest.join("note.txt")).expect("symlink");
        extract_into(&dest, "rename").expect("extracts next to the link");
        assert_eq!(read(&dest.join("note (1).txt")), "from the archive");
        assert!(!ghost.exists(), "the link's target was not created");
        extract_into(&dest, "skip").expect("skips");
        assert!(!ghost.exists());
        extract_into(&dest, "overwrite").expect("replaces the link");
        assert!(!ghost.exists());
        assert_eq!(read(&dest.join("note.txt")), "from the archive");

        // A linked folder on the way: refused before any folder is created outside.
        fs::create_dir_all(&outside).expect("mkdir");
        let dest = dir.path().join("parent");
        fs::create_dir_all(&dest).expect("mkdir");
        symlink(&outside, dest.join("sub")).expect("symlink");
        let err = extract_into(&dest, "overwrite").expect_err("refused");
        assert!(err.to_string().contains("extraction refused"), "{err}");
        assert!(
            !outside.join("deep").exists(),
            "no folder was created outside"
        );
    }
}
