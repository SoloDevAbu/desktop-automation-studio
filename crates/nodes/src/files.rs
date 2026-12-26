//! File nodes: move, copy, rename, delete, create folder, list, info, read and write text.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use das_core::{
    CancellationToken, ConfigField, Node, NodeCategory, NodeContext, NodeError, NodeMeta,
    NodeOutput, PathMode, async_trait,
};
use serde_json::{Value, json};

use crate::common::{
    CopyStats, OnConflict, Target, blocking, check, check_plain_name, conflict_field, copy_tree,
    create_parent, exists, fail, file_json, file_name, file_token, fill_template, glob_any,
    path_json, remove_any, resolve_conflict, target_in, text,
};

fn source_field(label: &str, mode: PathMode) -> ConfigField {
    ConfigField::path("source", label, mode)
        .required()
        .default("{{ input.path }}")
        .description("Defaults to the path produced by the previous step.")
}

fn destination_field() -> ConfigField {
    ConfigField::path("destination", "Destination", PathMode::Any)
        .for_writing()
        .required()
        .description(
            "A folder (existing, or ending with a slash) keeps the original name; anything else \
             is the full new path. Missing folders are created.",
        )
}

fn file_outputs(meta: NodeMeta) -> NodeMeta {
    meta.output_field("path", "string", "Full path of the item after this step.")
        .output_field("name", "string", "File name with extension.")
        .output_field("stem", "string", "File name without extension.")
        .output_field(
            "extension",
            "string",
            "Lowercase extension without the dot.",
        )
        .output_field("parent", "string", "Folder that contains the item.")
}

/// Fails when a folder would be moved or copied into itself.
fn check_not_inside(source: &Path, dest: &Path) -> Result<(), NodeError> {
    let inside = match (
        fs::canonicalize(source),
        dest.parent().map(fs::canonicalize),
    ) {
        (Ok(source), Some(Ok(parent))) => parent.starts_with(source),
        _ => dest.starts_with(source),
    };
    if inside {
        return Err(NodeError::new(format!(
            "cannot put {} inside itself",
            source.display()
        )));
    }
    Ok(())
}

/// Fails when a file would replace a folder or the other way round.
fn check_same_kind(source_is_dir: bool, dest: &Path) -> Result<(), NodeError> {
    match fs::metadata(dest) {
        Ok(meta) if meta.is_dir() != source_is_dir => Err(NodeError::new(format!(
            "cannot overwrite {}: one is a file and the other a folder",
            dest.display()
        ))),
        _ => Ok(()),
    }
}

/// Moves `source` to `dest`, replacing a file or merging into a folder that is already there.
///
/// A rename is tried first. Only when the destination is on another drive or file system, or a
/// folder has to be merged into an existing one, is the item copied and the original removed.
/// Every other rename error (the file is open in another program, access denied, ...) fails the
/// move and leaves both sides as they were.
pub(crate) fn move_path(
    source: &Path,
    dest: &Path,
    token: &CancellationToken,
) -> Result<(), NodeError> {
    move_with(
        source,
        dest,
        token,
        |from, to| fs::rename(from, to),
        remove_any,
    )
}

/// [`move_path`] with the rename and the removal of the original as parameters, so tests can
/// simulate a cross-device move and an original that cannot be removed.
fn move_with(
    source: &Path,
    dest: &Path,
    token: &CancellationToken,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
    remove: impl Fn(&Path) -> io::Result<()>,
) -> Result<(), NodeError> {
    let is_dir = fs::metadata(source)
        .map_err(|err| fail("move", source, err))?
        .is_dir();
    create_parent(dest)?;
    let merge = is_dir && dest.is_dir();
    if !merge {
        match rename(source, dest) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {}
            Err(err) => return Err(fail("move", source, err)),
        }
    }
    let mut stats = CopyStats::default();
    if let Err(err) = copy_tree(source, dest, token, &mut stats) {
        if !merge {
            // Do not leave half a copy behind; the original is untouched.
            let _ = remove_any(dest);
        }
        return Err(err);
    }
    remove(source).map_err(|err| {
        if merge {
            // The destination held other files before, so it cannot be rolled back. A retry
            // merges again and overwrites the same files; nothing is duplicated.
            return NodeError::new(format!(
                "merged {} into {} but cannot remove the original: {err}",
                source.display(),
                dest.display()
            ));
        }
        // Take the copy away again: otherwise every retry would add another duplicate.
        let _ = remove_any(dest);
        NodeError::new(format!(
            "cannot move {}: the original cannot be removed: {err}",
            source.display()
        ))
    })
}

struct Transfer {
    output: Value,
    log: String,
}

fn transfer(
    source: &str,
    destination: &str,
    policy: OnConflict,
    keep_source: bool,
    token: &CancellationToken,
) -> Result<Transfer, NodeError> {
    let verb = if keep_source { "copy" } else { "move" };
    let source = PathBuf::from(source);
    let meta = fs::metadata(&source).map_err(|err| fail(verb, &source, err))?;
    let dest = target_in(destination, file_name(&source)?);
    if meta.is_dir() {
        check_not_inside(&source, &dest)?;
    }
    let same = match (fs::canonicalize(&source), fs::canonicalize(&dest)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if same && !keep_source {
        let mut output = path_json(&source);
        output["source"] = json!(text(&source));
        output["skipped"] = json!(true);
        return Ok(Transfer {
            output,
            log: format!("{} is already in place", source.display()),
        });
    }
    let dest = match resolve_conflict(&dest, policy)? {
        Target::Skip(existing) => {
            // After a skipped move the item is still at its source.
            let mut output = path_json(if keep_source { &existing } else { &source });
            output["source"] = json!(text(&source));
            output["skipped"] = json!(true);
            return Ok(Transfer {
                output,
                log: format!("skipped: {} already exists", existing.display()),
            });
        }
        Target::Write { path, replaces } => {
            if replaces {
                if same {
                    return Err(NodeError::new(format!(
                        "cannot copy {} onto itself",
                        source.display()
                    )));
                }
                check_same_kind(meta.is_dir(), &path)?;
            }
            path
        }
    };
    if keep_source {
        create_parent(&dest)?;
        let mut stats = CopyStats::default();
        copy_tree(&source, &dest, token, &mut stats)?;
    } else {
        move_path(&source, &dest, token)?;
    }
    let mut output = path_json(&dest);
    output["source"] = json!(text(&source));
    output["skipped"] = json!(false);
    Ok(Transfer {
        log: format!(
            "{} {} to {}",
            if keep_source { "copied" } else { "moved" },
            source.display(),
            dest.display()
        ),
        output,
    })
}

async fn run_transfer(
    ctx: &mut NodeContext<'_>,
    keep_source: bool,
) -> Result<NodeOutput, NodeError> {
    let source = ctx.str("source")?.to_owned();
    let destination = ctx.str("destination")?.to_owned();
    let policy = OnConflict::from_ctx(ctx);
    let done = blocking(ctx, move |token| {
        transfer(&source, &destination, policy, keep_source, token)
    })
    .await?;
    ctx.info(done.log);
    Ok(NodeOutput::new(done.output))
}

/// `files.move`
pub struct MoveFile;

#[async_trait]
impl Node for MoveFile {
    fn meta(&self) -> NodeMeta {
        file_outputs(
            NodeMeta::new("files.move", "Move", NodeCategory::Files)
                .description("Moves a file or folder, also across drives.")
                .icon("folder-input")
                .field(source_field("File or folder", PathMode::Any))
                .field(destination_field())
                .field(conflict_field("rename")),
        )
        .output_field("source", "string", "Where the item was before.")
        .output_field("skipped", "boolean", "True when nothing was moved.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        run_transfer(ctx, false).await
    }
}

/// `files.copy`
pub struct CopyFile;

#[async_trait]
impl Node for CopyFile {
    fn meta(&self) -> NodeMeta {
        file_outputs(
            NodeMeta::new("files.copy", "Copy", NodeCategory::Files)
                .description("Copies a file, or a folder with everything in it.")
                .icon("copy")
                .field(source_field("File or folder", PathMode::Any))
                .field(destination_field())
                .field(conflict_field("rename")),
        )
        .output_field("source", "string", "The original item.")
        .output_field("skipped", "boolean", "True when nothing was copied.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        run_transfer(ctx, true).await
    }
}

/// `files.rename`
pub struct RenameFile;

fn rename(
    source: &str,
    template: &str,
    keep_extension: bool,
    policy: OnConflict,
) -> Result<Transfer, NodeError> {
    let source = PathBuf::from(source);
    let meta = fs::metadata(&source).map_err(|err| fail("rename", &source, err))?;
    let modified = meta.modified().ok();
    let mut name = fill_template(template, |token| file_token(&source, modified, token))?;
    if keep_extension
        && !template.contains("{ext}")
        && let Some(extension) = source.extension()
    {
        name = format!("{name}.{}", extension.to_string_lossy());
    }
    let name = name.trim().trim_end_matches('.').to_owned();
    check_plain_name(&name)?;
    let dest = source.with_file_name(&name);
    let mut output;
    let log;
    if dest == source {
        output = path_json(&source);
        output["skipped"] = json!(true);
        log = format!("{} already has that name", source.display());
    } else {
        // On case-insensitive file systems a change of case "exists" but is the same item.
        let same = matches!(
            (fs::canonicalize(&source), fs::canonicalize(&dest)),
            (Ok(a), Ok(b)) if a == b
        );
        let target = if same {
            Target::Write {
                path: dest,
                replaces: false,
            }
        } else {
            resolve_conflict(&dest, policy)?
        };
        match target {
            Target::Skip(existing) => {
                output = path_json(&source);
                output["skipped"] = json!(true);
                log = format!("skipped: {} already exists", existing.display());
            }
            Target::Write { path, replaces } => {
                if replaces {
                    check_same_kind(meta.is_dir(), &path)?;
                    if meta.is_dir() {
                        return Err(NodeError::new(format!(
                            "cannot overwrite the folder {} by renaming",
                            path.display()
                        )));
                    }
                }
                fs::rename(&source, &path).map_err(|err| fail("rename", &source, err))?;
                output = path_json(&path);
                output["skipped"] = json!(false);
                log = format!("renamed {} to {}", source.display(), path.display());
            }
        }
    }
    output["source"] = json!(text(&source));
    Ok(Transfer { output, log })
}

#[async_trait]
impl Node for RenameFile {
    fn meta(&self) -> NodeMeta {
        file_outputs(
            NodeMeta::new("files.rename", "Rename", NodeCategory::Files)
                .description("Renames a file or folder in place, optionally from a pattern.")
                .icon("pencil-line")
                .field(source_field("File or folder", PathMode::Any))
                .field(
                    ConfigField::text("name", "New name")
                        .required()
                        .placeholder("{date}_{name}")
                        .description(
                            "Placeholders: {name} (without extension), {ext}, {parent}, {date}, \
                             {time}, {datetime}, {year}, {month}, {day} (from the modified time, \
                             UTC) and {type}. Expressions such as {{ index }} work too.",
                        ),
                )
                .field(
                    ConfigField::boolean("keep_extension", "Keep the extension")
                        .default(true)
                        .description("Adds the original extension unless the name uses {ext}."),
                )
                .field(conflict_field("rename")),
        )
        .output_field("source", "string", "The path before renaming.")
        .output_field("skipped", "boolean", "True when nothing was renamed.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let source = ctx.str("source")?.to_owned();
        let template = ctx.str("name")?.to_owned();
        let keep_extension = ctx.flag("keep_extension");
        let policy = OnConflict::from_ctx(ctx);
        let done = blocking(ctx, move |_| {
            rename(&source, &template, keep_extension, policy)
        })
        .await?;
        ctx.info(done.log);
        Ok(NodeOutput::new(done.output))
    }
}

/// `files.delete`
pub struct DeleteFile;

fn to_trash(path: &Path) -> Result<(), NodeError> {
    #[allow(unused_mut)]
    let mut context = trash::TrashContext::default();
    #[cfg(target_os = "macos")]
    {
        // The default asks Finder over AppleScript, which needs an automation permission.
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        context.set_delete_method(DeleteMethod::NsFileManager);
    }
    context
        .delete(path)
        .map_err(|err| fail("move to the trash", path, err))
}

#[async_trait]
impl Node for DeleteFile {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("files.delete", "Delete", NodeCategory::Files)
            .description("Deletes a file or folder: to the recycle bin by default.")
            .icon("trash-2")
            .field(
                ConfigField::path("path", "File or folder", PathMode::Any)
                    .required()
                    .default("{{ input.path }}"),
            )
            .field(
                ConfigField::select(
                    "mode",
                    "How to delete",
                    &[
                        ("trash", "Move to the recycle bin / trash"),
                        ("permanent", "Delete permanently"),
                    ],
                )
                .default("trash")
                .description(
                    "Permanent deletion cannot be undone and removes folders with their contents.",
                ),
            )
            .field(
                ConfigField::boolean("ignore_missing", "Succeed if it does not exist")
                    .default(false),
            )
            .output_field("path", "string", "The path that was deleted.")
            .output_field("deleted", "boolean", "False when the item did not exist.")
            .output_field("mode", "string", "`trash` or `permanent`.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let path = PathBuf::from(ctx.str("path")?);
        let permanent = ctx.get("mode").as_str() == Some("permanent");
        let ignore_missing = ctx.flag("ignore_missing");
        let target = path.clone();
        let deleted = blocking(ctx, move |_| {
            if !exists(&target) {
                return if ignore_missing {
                    Ok(false)
                } else {
                    Err(NodeError::new(format!(
                        "cannot delete {}: it does not exist",
                        target.display()
                    )))
                };
            }
            // A drive or file-system root has no parent; never delete one.
            if fs::canonicalize(&target).is_ok_and(|full| full.parent().is_none()) {
                return Err(NodeError::new(format!(
                    "refusing to delete {}: it is a drive or file-system root",
                    target.display()
                )));
            }
            if permanent {
                remove_any(&target).map_err(|err| fail("delete", &target, err))?;
            } else {
                to_trash(&target)?;
            }
            Ok(true)
        })
        .await?;
        let mode = if permanent { "permanent" } else { "trash" };
        ctx.info(match (deleted, permanent) {
            (false, _) => format!("{} does not exist, nothing to delete", path.display()),
            (true, true) => format!("permanently deleted {}", path.display()),
            (true, false) => format!("moved {} to the trash", path.display()),
        });
        Ok(NodeOutput::new(
            json!({ "path": text(&path), "deleted": deleted, "mode": mode }),
        ))
    }
}

/// `files.create_folder`
pub struct CreateFolder;

#[async_trait]
impl Node for CreateFolder {
    fn meta(&self) -> NodeMeta {
        file_outputs(
            NodeMeta::new("files.create_folder", "Create folder", NodeCategory::Files)
                .description("Creates a folder, including missing parent folders.")
                .icon("folder-plus")
                .field(ConfigField::path("path", "Folder", PathMode::Directory).required()),
        )
        .output_field(
            "created",
            "boolean",
            "False when the folder already existed.",
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let path = PathBuf::from(ctx.str("path")?);
        let target = path.clone();
        let created = blocking(ctx, move |_| {
            if target.is_dir() {
                return Ok(false);
            }
            fs::create_dir_all(&target).map_err(|err| fail("create folder", &target, err))?;
            Ok(true)
        })
        .await?;
        ctx.info(if created {
            format!("created {}", path.display())
        } else {
            format!("{} already exists", path.display())
        });
        let mut output = path_json(&path);
        output["created"] = json!(created);
        Ok(NodeOutput::new(output))
    }
}

/// `files.list`
pub struct ListFolder;

struct ListOptions {
    pattern: String,
    extensions: Vec<String>,
    recursive: bool,
    include: String,
    hidden: bool,
    sort: String,
    descending: bool,
    limit: usize,
}

fn is_hidden(entry: &fs::DirEntry) -> bool {
    let dotted = entry.file_name().to_string_lossy().starts_with('.');
    #[cfg(windows)]
    let flagged = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        entry
            .metadata()
            .is_ok_and(|meta| meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
    };
    #[cfg(not(windows))]
    let flagged = false;
    dotted || flagged
}

/// Lists `folder`. Returns the matching entries (at most `limit`) and whether more matched.
fn list(
    folder: &Path,
    options: &ListOptions,
    token: &CancellationToken,
) -> Result<(Vec<Value>, bool), NodeError> {
    let mut found: Vec<(PathBuf, fs::Metadata)> = Vec::new();
    let mut pending = vec![folder.to_owned()];
    let mut first = true;
    while let Some(dir) = pending.pop() {
        check(token)?;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            // Only the folder that was asked for has to be readable.
            Err(err) if first => return Err(fail("list", &dir, err)),
            Err(_) => continue,
        };
        first = false;
        for entry in entries.flatten() {
            if !options.hidden && is_hidden(&entry) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let path = entry.path();
            if meta.is_dir() && options.recursive {
                pending.push(path.clone());
            }
            let wanted_kind = match options.include.as_str() {
                "folders" => meta.is_dir(),
                "all" => true,
                _ => meta.is_file(),
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let extension = path
                .extension()
                .map(|ext| ext.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let wanted_extension = options.extensions.is_empty()
                || (meta.is_file() && options.extensions.contains(&extension));
            if wanted_kind && wanted_extension && glob_any(&options.pattern, &name) {
                found.push((path, meta));
            }
        }
    }
    match options.sort.as_str() {
        "modified" => found.sort_by_key(|(_, meta)| meta.modified().ok()),
        "size" => found.sort_by_key(|(_, meta)| meta.len()),
        _ => found.sort_by_cached_key(|(path, _)| text(path).to_lowercase()),
    }
    if options.descending {
        found.reverse();
    }
    let truncated = found.len() > options.limit;
    found.truncate(options.limit);
    Ok((
        found
            .iter()
            .map(|(path, meta)| file_json(path, meta))
            .collect(),
        truncated,
    ))
}

#[async_trait]
impl Node for ListFolder {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("files.list", "List folder", NodeCategory::Files)
            .description("Lists the files in a folder. Connect a Loop with items `{{ input.files }}` to process each one.")
            .icon("folder-search")
            .field(ConfigField::path("folder", "Folder", PathMode::Directory).required())
            .field(
                ConfigField::text("pattern", "Name pattern")
                    .placeholder("*.jpg;*.png")
                    .description("`*` matches any text, `?` one character; separate alternatives with `;`. Case is ignored. Empty matches everything."),
            )
            .field(
                ConfigField::list("extensions", "Extensions")
                    .placeholder("jpg")
                    .description("Only files with one of these extensions (without the dot)."),
            )
            .field(ConfigField::boolean("recursive", "Include subfolders").default(false))
            .field(
                ConfigField::select(
                    "include",
                    "List",
                    &[("files", "Files"), ("folders", "Folders"), ("all", "Files and folders")],
                )
                .default("files"),
            )
            .field(ConfigField::boolean("include_hidden", "Include hidden items").default(false))
            .field(
                ConfigField::select(
                    "sort",
                    "Sort by",
                    &[("name", "Name"), ("modified", "Modified time"), ("size", "Size")],
                )
                .default("name"),
            )
            .field(ConfigField::boolean("descending", "Reverse order").default(false))
            .field(
                ConfigField::number("limit", "Maximum items")
                    .default(1000)
                    .integer()
                    .range(Some(1.0), Some(100_000.0)),
            )
            .output_field("files", "array", "The matching items, each with the fields below.")
            .output_field("files[].path", "string", "Full path.")
            .output_field("files[].name", "string", "File name with extension.")
            .output_field("files[].stem", "string", "File name without extension.")
            .output_field("files[].extension", "string", "Lowercase extension without the dot.")
            .output_field("files[].parent", "string", "Containing folder.")
            .output_field("files[].size", "number", "Size in bytes.")
            .output_field("files[].is_dir", "boolean", "True for folders.")
            .output_field("files[].modified", "string", "Modified time, ISO 8601 (UTC).")
            .output_field("files[].modified_ms", "number", "Modified time in milliseconds since 1970.")
            .output_field("count", "number", "Number of items returned.")
            .output_field("truncated", "boolean", "True when more items matched than the maximum.")
            .output_field("folder", "string", "The folder that was listed.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let folder = PathBuf::from(ctx.str("folder")?);
        let strings = |key: &str| -> Vec<String> {
            ctx.get(key)
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|ext| ext.trim().trim_start_matches('.').to_lowercase())
                        .filter(|ext| !ext.is_empty())
                        .collect()
                })
                .unwrap_or_default()
        };
        let options = ListOptions {
            pattern: ctx.get("pattern").as_str().unwrap_or_default().to_owned(),
            extensions: strings("extensions"),
            recursive: ctx.flag("recursive"),
            include: ctx.get("include").as_str().unwrap_or("files").to_owned(),
            hidden: ctx.flag("include_hidden"),
            sort: ctx.get("sort").as_str().unwrap_or("name").to_owned(),
            descending: ctx.flag("descending"),
            limit: ctx.get("limit").as_u64().unwrap_or(1000).clamp(1, 100_000) as usize,
        };
        let target = folder.clone();
        let (files, truncated) = blocking(ctx, move |token| list(&target, &options, token)).await?;
        ctx.info(format!(
            "found {} item(s) in {}",
            files.len(),
            folder.display()
        ));
        if truncated {
            ctx.warn("more items matched than the maximum; the list was cut");
        }
        Ok(NodeOutput::new(json!({
            "count": files.len(),
            "files": files,
            "truncated": truncated,
            "folder": text(&folder),
        })))
    }
}

/// `files.info`
pub struct FileInfo;

#[async_trait]
impl Node for FileInfo {
    fn meta(&self) -> NodeMeta {
        file_outputs(
            NodeMeta::new("files.info", "Get file info", NodeCategory::Files)
                .description("Reads the size, kind and dates of a file or folder.")
                .icon("file-search")
                .field(
                    ConfigField::path("path", "File or folder", PathMode::Any)
                        .required()
                        .default("{{ input.path }}"),
                )
                .field(
                    ConfigField::boolean("fail_if_missing", "Fail if it does not exist")
                        .default(true)
                        .description(
                            "Turn off to get `exists: false` instead, e.g. for an If step.",
                        ),
                ),
        )
        .output_field("exists", "boolean", "Whether the item exists.")
        .output_field("size", "number", "Size in bytes.")
        .output_field("is_file", "boolean", "True for files.")
        .output_field("is_dir", "boolean", "True for folders.")
        .output_field("modified", "string", "Modified time, ISO 8601 (UTC).")
        .output_field(
            "modified_ms",
            "number",
            "Modified time in milliseconds since 1970.",
        )
        .output_field(
            "created_ms",
            "number",
            "Creation time in milliseconds since 1970, if known.",
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let path = PathBuf::from(ctx.str("path")?);
        let fail_if_missing = ctx.flag("fail_if_missing");
        let output = blocking(ctx, move |_| match fs::metadata(&path) {
            Ok(meta) => {
                let mut output = file_json(&path, &meta);
                output["exists"] = json!(true);
                Ok(output)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound && !fail_if_missing => {
                let mut output = path_json(&path);
                output["exists"] = json!(false);
                Ok(output)
            }
            Err(err) => Err(fail("read", &path, err)),
        })
        .await?;
        Ok(NodeOutput::new(output))
    }
}

/// `files.read_text`
pub struct ReadText;

#[async_trait]
impl Node for ReadText {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("files.read_text", "Read text file", NodeCategory::Files)
            .description("Reads a text file (UTF-8) into `content`.")
            .icon("file-text")
            .field(
                ConfigField::path("path", "File", PathMode::File)
                    .required()
                    .default("{{ input.path }}"),
            )
            .field(
                ConfigField::number("max_kb", "Read at most (KB)")
                    .default(1024)
                    .integer()
                    .range(Some(1.0), Some(65_536.0))
                    .description("Longer files are cut and `truncated` is set."),
            )
            .output_field("content", "string", "The text. Invalid UTF-8 is replaced.")
            .output_field("path", "string", "The file that was read.")
            .output_field("size", "number", "Size of the whole file in bytes.")
            .output_field(
                "truncated",
                "boolean",
                "True when the file was longer than the limit.",
            )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let path = PathBuf::from(ctx.str("path")?);
        let limit = ctx.get("max_kb").as_u64().unwrap_or(1024).clamp(1, 65_536) * 1024;
        let target = path.clone();
        let (content, size) = blocking(ctx, move |_| {
            let file = fs::File::open(&target).map_err(|err| fail("read", &target, err))?;
            let size = file
                .metadata()
                .map_err(|err| fail("read", &target, err))?
                .len();
            let mut bytes = Vec::new();
            file.take(limit)
                .read_to_end(&mut bytes)
                .map_err(|err| fail("read", &target, err))?;
            let content = String::from_utf8_lossy(&bytes);
            let content = content
                .strip_prefix('\u{feff}')
                .unwrap_or(&content)
                .to_owned();
            Ok((content, size))
        })
        .await?;
        let truncated = size > limit;
        ctx.info(format!(
            "read {} byte(s) from {}",
            content.len(),
            path.display()
        ));
        if truncated {
            ctx.warn(format!(
                "the file has {size} bytes; only the first {limit} were read"
            ));
        }
        Ok(NodeOutput::new(json!({
            "content": content,
            "path": text(&path),
            "size": size,
            "truncated": truncated,
        })))
    }
}

/// `files.write_text`
pub struct WriteText;

#[async_trait]
impl Node for WriteText {
    fn meta(&self) -> NodeMeta {
        file_outputs(
            NodeMeta::new("files.write_text", "Write text file", NodeCategory::Files)
                .description("Writes text to a file (UTF-8), creating missing folders.")
                .icon("file-pen")
                .field(
                    ConfigField::path("path", "File", PathMode::File)
                        .for_writing()
                        .required(),
                )
                .field(
                    ConfigField::multiline("content", "Content").placeholder("{{ input.stdout }}"),
                )
                .field(
                    ConfigField::select(
                        "on_conflict",
                        "If the file exists",
                        &[
                            ("overwrite", "Overwrite"),
                            ("append", "Append to the end"),
                            ("rename", "Keep both (add a number)"),
                            ("skip", "Skip"),
                        ],
                    )
                    .default("overwrite"),
                ),
        )
        .output_field("size", "number", "Bytes written.")
        .output_field(
            "skipped",
            "boolean",
            "True when the file existed and was left alone.",
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let path = PathBuf::from(ctx.str("path")?);
        let content = ctx.get("content").as_str().unwrap_or_default().to_owned();
        let append = ctx.get("on_conflict").as_str() == Some("append");
        let policy = OnConflict::from_ctx(ctx);
        let size = content.len();
        let (path, skipped) = blocking(ctx, move |_| {
            if path.is_dir() {
                return Err(NodeError::new(format!(
                    "cannot write {}: it is a folder",
                    path.display()
                )));
            }
            create_parent(&path)?;
            if append {
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .and_then(|mut file| file.write_all(content.as_bytes()))
                    .map_err(|err| fail("write", &path, err))?;
                return Ok((path, false));
            }
            match resolve_conflict(&path, policy)? {
                Target::Skip(existing) => Ok((existing, true)),
                Target::Write { path, .. } => {
                    fs::write(&path, content).map_err(|err| fail("write", &path, err))?;
                    Ok((path, false))
                }
            }
        })
        .await?;
        ctx.info(if skipped {
            format!("skipped: {} already exists", path.display())
        } else {
            format!("wrote {size} byte(s) to {}", path.display())
        });
        let mut output = path_json(&path);
        output["size"] = json!(if skipped { 0 } else { size });
        output["skipped"] = json!(skipped);
        Ok(NodeOutput::new(output))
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

    #[test]
    fn move_into_a_folder_keeps_the_name_and_creates_folders() {
        let dir = tempdir().expect("temp dir");
        let source = dir.path().join("a.txt");
        fs::write(&source, "hello").expect("write");
        let dest_dir = format!("{}/", text(&dir.path().join("x").join("y")));

        let mut tester = NodeTester::new()
            .config(json!({ "destination": dest_dir }))
            .input(json!({ "path": text(&source) }));
        let out = tester.run(&MoveFile).expect("moves").data;

        let moved = dir.path().join("x").join("y").join("a.txt");
        assert_eq!(out["path"], text(&moved));
        assert_eq!(out["name"], "a.txt");
        assert_eq!(out["skipped"], false);
        assert_eq!(read(&moved), "hello");
        assert!(!source.exists());
        assert!(tester.logs()[0].message.starts_with("moved "));
    }

    #[test]
    fn move_honours_every_conflict_policy() {
        let dir = tempdir().expect("temp dir");
        let source = dir.path().join("a.txt");
        let dest = dir.path().join("b.txt");
        let config = |policy: &str| json!({ "source": text(&source), "destination": text(&dest), "on_conflict": policy });

        fs::write(&source, "new").expect("write");
        fs::write(&dest, "old").expect("write");
        let out = run(&MoveFile, config("skip")).expect("skips");
        assert_eq!(out["skipped"], true);
        assert_eq!(
            out["path"],
            text(&source),
            "a skipped item stays where it was"
        );
        assert_eq!(read(&dest), "old");
        assert!(source.exists());

        let out = run(&MoveFile, config("rename")).expect("renames");
        let renamed = dir.path().join("b (1).txt");
        assert_eq!(out["path"], text(&renamed));
        assert_eq!(read(&renamed), "new");
        assert_eq!(read(&dest), "old");

        fs::write(&source, "newer").expect("write");
        let out = run(&MoveFile, config("overwrite")).expect("overwrites");
        assert_eq!(out["path"], text(&dest));
        assert_eq!(read(&dest), "newer");
        assert!(!source.exists());
    }

    #[test]
    fn move_fails_cleanly_when_the_file_is_in_use() {
        let dir = tempdir().expect("temp dir");
        let token = CancellationToken::new();
        let file = dir.path().join("a.txt");
        fs::write(&file, "data").expect("write");
        let dest = dir.path().join("out").join("a.txt");
        // What a rename reports for a file another program holds open.
        for kind in [io::ErrorKind::ResourceBusy, io::ErrorKind::PermissionDenied] {
            let busy = move |_: &Path, _: &Path| Err(io::Error::from(kind));
            let err = move_with(&file, &dest, &token, busy, remove_any).expect_err("fails");
            assert!(err.to_string().contains("cannot move"), "{err}");
            assert!(
                !dest.exists(),
                "nothing is copied when the rename is refused"
            );
            assert_eq!(read(&file), "data");
        }
    }

    #[test]
    fn a_fallback_copy_is_removed_when_the_original_cannot_be() {
        let dir = tempdir().expect("temp dir");
        let token = CancellationToken::new();
        let cross_device = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::CrossesDevices));
        let locked = |_: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied));

        let file = dir.path().join("a.txt");
        fs::write(&file, "data").expect("write");
        let dest = dir.path().join("out").join("a.txt");
        for _ in 0..2 {
            let err = move_with(&file, &dest, &token, cross_device, locked).expect_err("fails");
            assert!(err.to_string().contains("cannot be removed"), "{err}");
            assert!(!dest.exists(), "the copy is taken away again");
            assert_eq!(read(&file), "data");
        }

        let folder = dir.path().join("tree");
        fs::create_dir_all(folder.join("sub")).expect("mkdir");
        fs::write(folder.join("sub").join("deep.txt"), "deep").expect("write");
        let dest = dir.path().join("elsewhere");
        move_with(&folder, &dest, &token, cross_device, locked).expect_err("fails");
        assert!(!dest.exists());
        assert_eq!(read(&folder.join("sub").join("deep.txt")), "deep");
    }

    #[test]
    fn move_falls_back_to_copy_and_delete_across_devices() {
        let dir = tempdir().expect("temp dir");
        let token = CancellationToken::new();
        let cross_device = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::CrossesDevices));

        let file = dir.path().join("a.bin");
        fs::write(&file, vec![7u8; 100_000]).expect("write");
        let dest = dir.path().join("other").join("a.bin");
        move_with(&file, &dest, &token, cross_device, remove_any).expect("moves the file");
        assert_eq!(fs::read(&dest).expect("read").len(), 100_000);
        assert!(!file.exists());

        let folder = dir.path().join("tree");
        fs::create_dir_all(folder.join("sub")).expect("mkdir");
        fs::write(folder.join("sub").join("deep.txt"), "deep").expect("write");
        fs::write(folder.join("top.txt"), "top").expect("write");
        let dest = dir.path().join("elsewhere");
        move_with(&folder, &dest, &token, cross_device, remove_any).expect("moves the folder");
        assert_eq!(read(&dest.join("sub").join("deep.txt")), "deep");
        assert_eq!(read(&dest.join("top.txt")), "top");
        assert!(!folder.exists());
    }

    #[test]
    fn move_fails_clearly_for_a_missing_source_or_a_folder_into_itself() {
        let dir = tempdir().expect("temp dir");
        let missing = dir.path().join("nope.txt");
        let err = run(
            &MoveFile,
            json!({ "source": text(&missing), "destination": text(dir.path()) }),
        )
        .expect_err("fails");
        assert!(err.to_string().contains("cannot move"), "{err}");
        assert!(err.to_string().contains("nope.txt"), "{err}");

        let folder = dir.path().join("f");
        fs::create_dir(&folder).expect("mkdir");
        let err = run(
            &MoveFile,
            json!({ "source": text(&folder), "destination": format!("{}/", text(&folder.join("in"))) }),
        )
        .expect_err("fails");
        assert!(err.to_string().contains("inside itself"), "{err}");
    }

    #[test]
    fn copy_copies_files_and_folders_and_honours_conflicts() {
        let dir = tempdir().expect("temp dir");
        let folder = dir.path().join("src");
        fs::create_dir_all(folder.join("sub")).expect("mkdir");
        fs::write(folder.join("sub").join("a.txt"), "a").expect("write");
        let dest = dir.path().join("copy");

        let out = run(
            &CopyFile,
            json!({ "source": text(&folder), "destination": text(&dest) }),
        )
        .expect("copies");
        assert_eq!(out["path"], text(&dest));
        assert_eq!(read(&dest.join("sub").join("a.txt")), "a");
        assert!(folder.exists());

        let file = folder.join("sub").join("a.txt");
        let target = dest.join("sub").join("a.txt");
        fs::write(&file, "changed").expect("write");
        let config = |policy: &str| json!({ "source": text(&file), "destination": text(&target), "on_conflict": policy });
        assert_eq!(
            run(&CopyFile, config("skip")).expect("skips")["skipped"],
            true
        );
        assert_eq!(read(&target), "a");
        let out = run(&CopyFile, config("rename")).expect("renames");
        assert_eq!(out["name"], "a (1).txt");
        run(&CopyFile, config("overwrite")).expect("overwrites");
        assert_eq!(read(&target), "changed");

        let err = run(
            &CopyFile,
            json!({ "source": text(&file), "destination": text(&dest), "on_conflict": "overwrite" }),
        );
        // `dest` is an existing folder, so the file is copied into it rather than replacing it.
        assert_eq!(
            err.expect("copies into the folder")["path"],
            text(&dest.join("a.txt"))
        );
    }

    #[test]
    fn rename_uses_the_pattern_and_keeps_the_extension() {
        let dir = tempdir().expect("temp dir");
        let source = dir.path().join("Report.PDF");
        fs::write(&source, "x").expect("write");

        let out = run(
            &RenameFile,
            json!({ "source": text(&source), "name": "{year}_{name}_final" }),
        )
        .expect("renames");
        let name = out["name"].as_str().expect("name");
        assert!(name.ends_with("_Report_final.PDF"), "{name}");
        assert_eq!(name.len(), "2026_Report_final.PDF".len());
        assert!(dir.path().join(name).exists());
        assert!(!source.exists());

        let renamed = dir.path().join(name);
        let out = run(
            &RenameFile,
            json!({ "source": text(&renamed), "name": "plain.{ext}" }),
        )
        .expect("renames");
        assert_eq!(out["name"], "plain.pdf");

        let err = run(
            &RenameFile,
            json!({ "source": text(&dir.path().join("plain.pdf")), "name": "../escape" }),
        )
        .expect_err("fails");
        assert!(err.to_string().contains("not a valid file name"), "{err}");
    }

    #[test]
    fn rename_honours_conflicts() {
        let dir = tempdir().expect("temp dir");
        let source = dir.path().join("a.txt");
        fs::write(&source, "a").expect("write");
        fs::write(dir.path().join("b.txt"), "b").expect("write");
        let config =
            |policy: &str| json!({ "source": text(&source), "name": "b", "on_conflict": policy });

        assert_eq!(
            run(&RenameFile, config("skip")).expect("skips")["skipped"],
            true
        );
        assert!(source.exists());
        let out = run(&RenameFile, config("rename")).expect("renames");
        assert_eq!(out["name"], "b (1).txt");
        fs::write(&source, "again").expect("write");
        run(&RenameFile, config("overwrite")).expect("overwrites");
        assert_eq!(read(&dir.path().join("b.txt")), "again");
    }

    #[test]
    fn delete_permanently_removes_files_and_folders() {
        let dir = tempdir().expect("temp dir");
        let folder = dir.path().join("f");
        fs::create_dir_all(folder.join("sub")).expect("mkdir");
        fs::write(folder.join("sub").join("a.txt"), "a").expect("write");

        let out = run(
            &DeleteFile,
            json!({ "path": text(&folder), "mode": "permanent" }),
        )
        .expect("deletes");
        assert_eq!(out["deleted"], true);
        assert_eq!(out["mode"], "permanent");
        assert!(!folder.exists());

        let err = run(
            &DeleteFile,
            json!({ "path": text(&folder), "mode": "permanent" }),
        )
        .expect_err("missing");
        assert!(err.to_string().contains("does not exist"), "{err}");
        let out = run(
            &DeleteFile,
            json!({ "path": text(&folder), "mode": "permanent", "ignore_missing": true }),
        )
        .expect("ignored");
        assert_eq!(out["deleted"], false);
    }

    #[test]
    fn delete_goes_to_the_trash_by_default() {
        let dir = tempdir().expect("temp dir");
        let file = dir
            .path()
            .join(format!("das-trash-test-{}.txt", das_core::new_id()));
        fs::write(&file, "bye").expect("write");
        match run(&DeleteFile, json!({ "path": text(&file) })) {
            Ok(out) => {
                assert_eq!(out["mode"], "trash");
                assert_eq!(out["deleted"], true);
                assert!(!file.exists());
            }
            // Headless Linux machines may have no usable trash folder.
            Err(err) if cfg!(target_os = "linux") => eprintln!("skipped: no trash here ({err})"),
            Err(err) => panic!("trash failed: {err}"),
        }
    }

    #[test]
    fn create_folder_reports_whether_it_was_new() {
        let dir = tempdir().expect("temp dir");
        let folder = dir.path().join("a").join("b");
        let out = run(&CreateFolder, json!({ "path": text(&folder) })).expect("creates");
        assert_eq!(out["created"], true);
        assert!(folder.is_dir());
        let out = run(&CreateFolder, json!({ "path": text(&folder) })).expect("exists");
        assert_eq!(out["created"], false);
    }

    #[test]
    fn list_filters_sorts_and_recurses() {
        let dir = tempdir().expect("temp dir");
        fs::create_dir(dir.path().join("sub")).expect("mkdir");
        for (name, body) in [
            ("b.JPG", "22"),
            ("a.jpg", "1"),
            ("c.png", "333"),
            ("notes.txt", "4444"),
            (".hidden.jpg", "5"),
        ] {
            fs::write(dir.path().join(name), body).expect("write");
        }
        fs::write(dir.path().join("sub").join("d.jpg"), "d").expect("write");
        let names = |out: &Value| -> Vec<String> {
            out["files"]
                .as_array()
                .expect("files")
                .iter()
                .map(|file| file["name"].as_str().expect("name").to_owned())
                .collect()
        };
        let folder = text(dir.path());

        let out = run(&ListFolder, json!({ "folder": folder })).expect("lists");
        assert_eq!(names(&out), ["a.jpg", "b.JPG", "c.png", "notes.txt"]);
        assert_eq!(out["count"], 4);
        assert_eq!(out["files"][0]["size"], 1);
        assert_eq!(out["files"][0]["extension"], "jpg");
        assert_eq!(out["files"][0]["is_file"], true);

        let out = run(&ListFolder, json!({ "folder": folder, "pattern": "*.jpg" })).expect("lists");
        assert_eq!(names(&out), ["a.jpg", "b.JPG"]);

        let out = run(
            &ListFolder,
            json!({ "folder": folder, "extensions": [".PNG", "txt"], "sort": "size", "descending": true }),
        )
        .expect("lists");
        assert_eq!(names(&out), ["notes.txt", "c.png"]);

        let out = run(
            &ListFolder,
            json!({ "folder": folder, "pattern": "*.jpg", "recursive": true, "include_hidden": true }),
        )
        .expect("lists");
        assert_eq!(names(&out).len(), 4);

        let out = run(
            &ListFolder,
            json!({ "folder": folder, "include": "folders" }),
        )
        .expect("lists");
        assert_eq!(names(&out), ["sub"]);

        let out = run(&ListFolder, json!({ "folder": folder, "limit": 2 })).expect("lists");
        assert_eq!(out["count"], 2);
        assert_eq!(out["truncated"], true);

        let err = run(
            &ListFolder,
            json!({ "folder": text(&dir.path().join("missing")) }),
        )
        .expect_err("fails");
        assert!(err.to_string().contains("cannot list"), "{err}");
    }

    #[test]
    fn info_describes_a_file_or_reports_it_missing() {
        let dir = tempdir().expect("temp dir");
        let file = dir.path().join("a.TXT");
        fs::write(&file, "12345").expect("write");

        let out = run(&FileInfo, json!({ "path": text(&file) })).expect("reads");
        assert_eq!(out["exists"], true);
        assert_eq!(out["size"], 5);
        assert_eq!(out["extension"], "txt");
        assert_eq!(out["stem"], "a");
        assert!(out["modified"].as_str().expect("iso").ends_with('Z'));
        assert!(out["modified_ms"].as_u64().expect("ms") > 1_600_000_000_000);

        let missing = dir.path().join("nope");
        assert!(run(&FileInfo, json!({ "path": text(&missing) })).is_err());
        let out = run(
            &FileInfo,
            json!({ "path": text(&missing), "fail_if_missing": false }),
        )
        .expect("reports");
        assert_eq!(out["exists"], false);
    }

    #[test]
    fn text_files_are_written_appended_and_read_back() {
        let dir = tempdir().expect("temp dir");
        let file = dir.path().join("deep").join("log.txt");
        let config = |content: &str, policy: &str| json!({ "path": text(&file), "content": content, "on_conflict": policy });

        let out = run(&WriteText, config("one\n", "overwrite")).expect("writes");
        assert_eq!(out["size"], 4);
        run(&WriteText, config("two\n", "append")).expect("appends");
        assert_eq!(read(&file), "one\ntwo\n");

        assert_eq!(
            run(&WriteText, config("x", "skip")).expect("skips")["skipped"],
            true
        );
        assert_eq!(read(&file), "one\ntwo\n");
        let out = run(&WriteText, config("x", "rename")).expect("renames");
        assert_eq!(out["name"], "log (1).txt");
        run(&WriteText, config("fresh", "overwrite")).expect("overwrites");

        let out = run(&ReadText, json!({ "path": text(&file) })).expect("reads");
        assert_eq!(out["content"], "fresh");
        assert_eq!(out["truncated"], false);

        fs::write(&file, vec![b'a'; 3000]).expect("write");
        let out = run(&ReadText, json!({ "path": text(&file), "max_kb": 1 })).expect("reads");
        assert_eq!(out["content"].as_str().expect("content").len(), 1024);
        assert_eq!(out["truncated"], true);
        assert_eq!(out["size"], 3000);

        fs::write(&file, b"\xEF\xBB\xBFbom").expect("write");
        let out = run(&ReadText, json!({ "path": text(&file) })).expect("reads");
        assert_eq!(out["content"], "bom");

        let err = run(
            &ReadText,
            json!({ "path": text(&dir.path().join("none.txt")) }),
        )
        .expect_err("fails");
        assert!(err.to_string().contains("cannot read"), "{err}");
    }

    #[test]
    fn a_cancelled_execution_stops_a_copy() {
        let dir = tempdir().expect("temp dir");
        let source = dir.path().join("a.txt");
        fs::write(&source, "a").expect("write");
        let mut tester = NodeTester::new().config(
            json!({ "source": text(&source), "destination": text(&dir.path().join("b.txt")) }),
        );
        tester.cancel_token().cancel();
        assert_eq!(tester.run(&CopyFile), Err(NodeError::Cancelled));
    }
}
