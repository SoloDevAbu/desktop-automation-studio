//! Archive nodes: compress to zip / tar.gz, extract zip / tar / tar.gz.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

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
    create_parent, fail, file_name, partial_path, path_json, resolve_conflict, safe_relative, text,
};

/// Extracted paths listed in the output; the counts always cover everything.
const MAX_LISTED: usize = 500;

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
#[derive(Default)]
struct Extracted {
    files: Vec<String>,
    count: u64,
    skipped: u64,
    ignored: u64,
    bytes: u64,
}

/// Writes archive entries below one folder and nowhere else.
struct Extractor<'a> {
    root: PathBuf,
    /// `root` with links resolved, for the containment check.
    canonical: PathBuf,
    policy: OnConflict,
    token: &'a CancellationToken,
    done: Extracted,
}

impl Extractor<'_> {
    /// Maps an entry name to a path below the destination. Names that are absolute or climb out
    /// with `..` fail the whole extraction (zip-slip), as does a path that leaves the destination
    /// through a link that is already on disk.
    fn target(&self, name: &Path) -> Result<PathBuf, NodeError> {
        let refused = || {
            NodeError::new(format!(
                "extraction refused: the entry `{}` would be written outside {}",
                name.display(),
                self.root.display()
            ))
        };
        let relative = safe_relative(name).ok_or_else(refused)?;
        let target = self.root.join(relative);
        create_parent(&target)?;
        let parent = target.parent().unwrap_or(&self.root);
        let inside =
            fs::canonicalize(parent).is_ok_and(|parent| parent.starts_with(&self.canonical));
        if inside { Ok(target) } else { Err(refused()) }
    }

    fn directory(&mut self, name: &Path) -> Result<(), NodeError> {
        let target = self.target(name)?;
        fs::create_dir_all(&target).map_err(|err| fail("create folder", &target, err))
    }

    /// Writes one file entry; returns the file so the caller can restore metadata, or `None`
    /// when the entry was skipped.
    fn file(
        &mut self,
        name: &Path,
        data: &mut dyn Read,
    ) -> Result<Option<(PathBuf, File)>, NodeError> {
        check(self.token)?;
        let target = self.target(name)?;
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
        let mut out = File::create(&path).map_err(|err| fail("write", &path, err))?;
        match copy_stream(data, &mut out, self.token) {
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
            extractor.done.ignored += 1;
        }
    }
    Ok(())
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
        let done = blocking(ctx, move |token| {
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
                token,
                done: Extracted::default(),
            };
            match format {
                Format::Zip => extract_zip(&source, &mut extractor)?,
                Format::Tar | Format::TarGz => {
                    let file = File::open(&source).map_err(|err| fail("open", &source, err))?;
                    let reader = BufReader::new(file);
                    if format == Format::TarGz {
                        extract_tar(MultiGzDecoder::new(reader), &source, &mut extractor)?;
                    } else {
                        extract_tar(reader, &source, &mut extractor)?;
                    }
                }
            }
            Ok(extractor.done)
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
}
