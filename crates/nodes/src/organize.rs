//! `files.organize`: sorts the files of a folder into subfolders.

use std::fs;
use std::path::{Path, PathBuf};

use das_core::{
    CancellationToken, ConfigField, Node, NodeCategory, NodeContext, NodeError, NodeMeta,
    NodeOutput, PathMode, async_trait,
};
use serde_json::{Value, json};

use crate::common::{
    OnConflict, Target, blocking, check, conflict_field, fail, file_token, fill_template,
    resolve_conflict, safe_relative, text,
};
use crate::files::move_path;

/// Entries listed in the output; the counts always cover everything.
const MAX_LISTED: usize = 500;

pub struct Organize;

struct Options {
    folder: PathBuf,
    destination: PathBuf,
    template: String,
    pattern: String,
    policy: OnConflict,
    dry_run: bool,
}

#[derive(Default)]
struct Summary {
    moved: Vec<Value>,
    moved_count: u64,
    skipped: u64,
    folders: Vec<String>,
}

/// The subfolder template for each "organize by" choice.
fn template_for(by: &str, date_folders: &str, custom: &str) -> Result<String, NodeError> {
    Ok(match by {
        "extension" => "{ext}".to_owned(),
        "type" => "{type}".to_owned(),
        "date" => match date_folders {
            "year" => "{year}",
            "day" => "{year}/{month}/{day}",
            _ => "{year}/{month}",
        }
        .to_owned(),
        _ if custom.trim().is_empty() => {
            return Err(NodeError::new(
                "Subfolder pattern is required for a custom rule",
            ));
        }
        _ => custom.to_owned(),
    })
}

fn organize(options: &Options, token: &CancellationToken) -> Result<Summary, NodeError> {
    let mut summary = Summary::default();
    let mut files: Vec<PathBuf> = fs::read_dir(&options.folder)
        .map_err(|err| fail("list", &options.folder, err))?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            !name.starts_with('.') && crate::common::glob_any(&options.pattern, &name)
        })
        .collect();
    files.sort();

    for file in files {
        check(token)?;
        let modified = fs::metadata(&file).and_then(|meta| meta.modified()).ok();
        let subfolder = fill_template(&options.template, |token| {
            let value = file_token(&file, modified, token)?;
            // Files without an extension still need a folder name.
            Some(if value.is_empty() {
                "no_extension".to_owned()
            } else {
                value
            })
        })?;
        let subfolder = safe_relative(Path::new(subfolder.trim())).ok_or_else(|| {
            NodeError::new(format!(
                "`{subfolder}` is not a usable subfolder (it must be a relative path without `..`)"
            ))
        })?;
        let dest = options
            .destination
            .join(&subfolder)
            .join(file.file_name().unwrap_or_default());
        if dest == file {
            continue;
        }
        let dest = match resolve_conflict(&dest, options.policy)? {
            Target::Skip(_) => {
                summary.skipped += 1;
                continue;
            }
            Target::Write { path, .. } => path,
        };
        if !options.dry_run {
            move_path(&file, &dest, token, |from, to| fs::rename(from, to))?;
        }
        summary.moved_count += 1;
        let folder = text(&subfolder);
        if !summary.folders.contains(&folder) {
            summary.folders.push(folder);
        }
        if summary.moved.len() < MAX_LISTED {
            summary
                .moved
                .push(json!({ "from": text(&file), "path": text(&dest) }));
        }
    }
    Ok(summary)
}

#[async_trait]
impl Node for Organize {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("files.organize", "Organize folder", NodeCategory::Files)
            .description("Sorts the files of a folder into subfolders by extension, type, date or your own rule.")
            .icon("folder-tree")
            .field(ConfigField::path("folder", "Folder", PathMode::Directory).required())
            .field(
                ConfigField::select(
                    "by",
                    "Organize by",
                    &[
                        ("extension", "Extension (jpg, pdf, ...)"),
                        ("type", "Type (Images, Documents, ...)"),
                        ("date", "Modified date"),
                        ("custom", "Custom rule"),
                    ],
                )
                .default("extension"),
            )
            .field(
                ConfigField::select(
                    "date_folders",
                    "Date folders",
                    &[
                        ("year", "Year (2026)"),
                        ("month", "Year / month (2026/03)"),
                        ("day", "Year / month / day (2026/03/14)"),
                    ],
                )
                .default("month")
                .show_when("by", &[json!("date")]),
            )
            .field(
                ConfigField::text("template", "Subfolder pattern")
                    .required()
                    .placeholder("{type}/{year}-{month}")
                    .description(
                        "Placeholders: {ext}, {type}, {year}, {month}, {day}, {date}, {name}, \
                         {parent}. Use `/` for nested folders. Dates are the modified time in UTC.",
                    )
                    .show_when("by", &[json!("custom")]),
            )
            .field(
                ConfigField::path("destination", "Put the subfolders in", PathMode::Directory)
                    .description("Empty creates them inside the folder itself."),
            )
            .field(
                ConfigField::text("pattern", "Only files matching")
                    .placeholder("*.jpg;*.png")
                    .description("`*` and `?` wildcards, alternatives separated by `;`. Empty takes every file."),
            )
            .field(conflict_field("rename"))
            .field(
                ConfigField::boolean("dry_run", "Preview only")
                    .default(false)
                    .description("Reports what would be moved without moving anything."),
            )
            .output_field("count", "number", "Files moved (or that would be moved in a preview).")
            .output_field("skipped", "number", "Files left alone because the destination existed.")
            .output_field("moved", "array", "The first 500 moves as `{ from, path }`.")
            .output_field("moved[].from", "string", "Where the file was.")
            .output_field("moved[].path", "string", "Where the file is now.")
            .output_field("folders", "array", "The subfolders that received files.")
            .output_field("folder", "string", "The folder that was organized.")
            .output_field("dry_run", "boolean", "True when nothing was actually moved.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let folder = PathBuf::from(ctx.str("folder")?);
        let text_of = |key: &str| ctx.get(key).as_str().unwrap_or_default().to_owned();
        let template = template_for(
            &text_of("by"),
            &text_of("date_folders"),
            &text_of("template"),
        )?;
        let destination = match text_of("destination") {
            empty if empty.is_empty() => folder.clone(),
            other => PathBuf::from(other),
        };
        let options = Options {
            folder: folder.clone(),
            destination,
            template,
            pattern: text_of("pattern"),
            policy: OnConflict::from_ctx(ctx),
            dry_run: ctx.flag("dry_run"),
        };
        let dry_run = options.dry_run;
        let summary = blocking(ctx, move |token| organize(&options, token)).await?;
        ctx.info(format!(
            "{} {} file(s) into {} folder(s), skipped {}",
            if dry_run { "would move" } else { "moved" },
            summary.moved_count,
            summary.folders.len(),
            summary.skipped
        ));
        Ok(NodeOutput::new(json!({
            "count": summary.moved_count,
            "skipped": summary.skipped,
            "moved": summary.moved,
            "folders": summary.folders,
            "folder": text(&folder),
            "dry_run": dry_run,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use das_core::testing::NodeTester;
    use tempfile::tempdir;

    fn run(config: Value) -> Result<Value, NodeError> {
        NodeTester::new()
            .config(config)
            .run(&Organize)
            .map(|out| out.data)
    }

    fn seed(dir: &Path) {
        for name in ["a.JPG", "b.jpg", "c.pdf", "README", ".hidden"] {
            fs::write(dir.join(name), name).expect("write");
        }
        fs::create_dir(dir.join("existing")).expect("mkdir");
    }

    #[test]
    fn organizes_by_extension() {
        let dir = tempdir().expect("temp dir");
        seed(dir.path());
        let out = run(json!({ "folder": text(dir.path()) })).expect("organizes");
        assert_eq!(out["count"], 4);
        assert!(dir.path().join("jpg").join("a.JPG").is_file());
        assert!(dir.path().join("jpg").join("b.jpg").is_file());
        assert!(dir.path().join("pdf").join("c.pdf").is_file());
        assert!(dir.path().join("no_extension").join("README").is_file());
        assert!(dir.path().join(".hidden").is_file(), "hidden files stay");
        assert_eq!(out["folders"].as_array().expect("folders").len(), 3);
        assert_eq!(out["moved"][0]["from"], text(&dir.path().join("README")));
    }

    #[test]
    fn organizes_by_type_date_and_custom_rule() {
        let dir = tempdir().expect("temp dir");
        seed(dir.path());
        let out =
            run(json!({ "folder": text(dir.path()), "by": "type", "pattern": "*.jpg;*.pdf" }))
                .expect("organizes");
        assert_eq!(out["count"], 3);
        assert!(dir.path().join("Images").join("b.jpg").is_file());
        assert!(dir.path().join("Documents").join("c.pdf").is_file());
        assert!(
            dir.path().join("README").is_file(),
            "not matched by the pattern"
        );

        let year = crate::common::DateParts::of(std::time::SystemTime::now()).year;
        let out = run(json!({ "folder": text(dir.path()), "by": "date", "date_folders": "year" }))
            .expect("organizes");
        assert_eq!(out["count"], 1);
        assert!(dir.path().join(year.to_string()).join("README").is_file());

        let other = tempdir().expect("temp dir");
        fs::write(dir.path().join("x.png"), "x").expect("write");
        let out = run(json!({
            "folder": text(dir.path()),
            "by": "custom",
            "template": "{type}/{ext}",
            "destination": text(other.path()),
        }))
        .expect("organizes");
        assert_eq!(out["count"], 1);
        assert!(
            other
                .path()
                .join("Images")
                .join("png")
                .join("x.png")
                .is_file()
        );
    }

    #[test]
    fn honours_conflicts_and_previews() {
        let dir = tempdir().expect("temp dir");
        let config = |policy: &str, dry_run: bool| json!({ "folder": text(dir.path()), "on_conflict": policy, "dry_run": dry_run });
        let existing = dir.path().join("txt").join("a.txt");
        fs::create_dir(dir.path().join("txt")).expect("mkdir");
        fs::write(&existing, "old").expect("write");
        fs::write(dir.path().join("a.txt"), "new").expect("write");

        let out = run(config("rename", true)).expect("previews");
        assert_eq!(out["count"], 1);
        assert_eq!(out["dry_run"], true);
        assert!(
            dir.path().join("a.txt").is_file(),
            "a preview moves nothing"
        );

        let out = run(config("skip", false)).expect("skips");
        assert_eq!(
            (out["count"].as_u64(), out["skipped"].as_u64()),
            (Some(0), Some(1))
        );

        run(config("rename", false)).expect("renames");
        assert_eq!(fs::read_to_string(&existing).expect("read"), "old");
        assert!(dir.path().join("txt").join("a (1).txt").is_file());

        fs::write(dir.path().join("a.txt"), "newest").expect("write");
        run(config("overwrite", false)).expect("overwrites");
        assert_eq!(fs::read_to_string(&existing).expect("read"), "newest");
    }

    #[test]
    fn rejects_rules_that_leave_the_destination() {
        let dir = tempdir().expect("temp dir");
        fs::write(dir.path().join("a.txt"), "a").expect("write");
        let err =
            run(json!({ "folder": text(dir.path()), "by": "custom", "template": "../{ext}" }))
                .expect_err("fails");
        assert!(err.to_string().contains("not a usable subfolder"), "{err}");
        assert!(dir.path().join("a.txt").is_file());

        let err = run(json!({ "folder": text(dir.path()), "by": "custom" })).expect_err("fails");
        assert!(
            err.to_string().contains("Subfolder pattern is required"),
            "{err}"
        );
    }
}
