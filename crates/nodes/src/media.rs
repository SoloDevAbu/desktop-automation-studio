//! Video and audio nodes, run through the system's FFmpeg.
//!
//! FFmpeg is not bundled. It is looked up on `PATH` (or taken from the node's "FFmpeg path"
//! field) each time a node runs, and started with an argv array — never through a shell.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use das_core::{
    ConfigField, Node, NodeCategory, NodeContext, NodeError, NodeMeta, NodeOutput, PathMode,
    async_trait,
};
use serde_json::{Value, json};

use crate::common::{
    OnConflict, Target, TempFile, blocking, conflict_field, create_parent, fail, partial_path,
    path_json, resolve_conflict, text,
};
use crate::process::{self, Spec, find_program};

pub(crate) const FFMPEG_MISSING: &str = "FFmpeg not found — install it (https://ffmpeg.org/download.html) \
     and make sure `ffmpeg` is on your PATH, or set the FFmpeg path in this step";

/// Locates FFmpeg: the configured path if there is one, otherwise `ffmpeg` on `PATH`.
pub(crate) fn find_ffmpeg(configured: &str) -> Result<PathBuf, NodeError> {
    let configured = configured.trim();
    if configured.is_empty() {
        return find_program("ffmpeg").ok_or_else(|| NodeError::new(FFMPEG_MISSING));
    }
    find_program(configured).ok_or_else(|| {
        NodeError::new(format!(
            "FFmpeg not found at {configured} — check the FFmpeg path in this step"
        ))
    })
}

fn shared_fields(meta: NodeMeta, source_label: &str) -> NodeMeta {
    meta.field(
        ConfigField::path("source", source_label, PathMode::File)
            .required()
            .default("{{ input.path }}")
            .description("Defaults to the path produced by the previous step."),
    )
}

fn tail_fields(meta: NodeMeta, suffix: &str) -> NodeMeta {
    meta.field(
        ConfigField::path("destination", "Save as", PathMode::Any).for_writing().description(&format!(
            "A file path, or a folder to keep the name. Empty saves next to the original{suffix}."
        )),
    )
    .field(conflict_field("rename"))
    .field(
        ConfigField::list("extra_args", "Extra FFmpeg arguments")
            .placeholder("-ss")
            .description("Advanced: added before the output file, one argument per item."),
    )
    .field(
        ConfigField::number("timeout", "Timeout (seconds)")
            .default(3600)
            .range(Some(0.0), Some(86_400.0))
            .description("FFmpeg is stopped after this long. 0 means no limit."),
    )
    .field(
        ConfigField::path("ffmpeg_path", "FFmpeg path", PathMode::File)
            .description("Only needed when `ffmpeg` is not on your PATH."),
    )
    .output_field("path", "string", "The file that was written.")
    .output_field("name", "string", "File name with extension.")
    .output_field("stem", "string", "File name without extension.")
    .output_field(
        "extension",
        "string",
        "Lowercase extension without the dot.",
    )
    .output_field("parent", "string", "Folder that contains the file.")
    .output_field("source", "string", "The original file.")
    .output_field("size", "number", "Size of the result in bytes.")
    .output_field("original_size", "number", "Size of the original in bytes.")
    .output_field("duration_ms", "number", "How long FFmpeg ran.")
    .output_field(
        "skipped",
        "boolean",
        "True when the destination existed and was left alone.",
    )
}

/// Where the result goes: see the "Save as" field.
fn destination(source: &Path, destination: &str, suffix: &str, extension: &str) -> PathBuf {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    if destination.is_empty() {
        let same = source
            .extension()
            .is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case(extension));
        let suffix = match suffix {
            "" if same => "_converted",
            other => other,
        };
        return source.with_file_name(format!("{stem}{suffix}.{extension}"));
    }
    let path = crate::common::clean(destination);
    if destination.ends_with(['/', '\\']) || path.is_dir() {
        path.join(format!("{stem}.{extension}"))
    } else {
        path
    }
}

struct Job {
    what: &'static str,
    source: PathBuf,
    destination: PathBuf,
    /// Arguments between the input and the output file.
    args: Vec<OsString>,
}

/// Runs FFmpeg for one input and one output, applying the conflict policy and writing through a
/// partial file so a failed or cancelled run leaves nothing behind.
async fn run_ffmpeg(ctx: &mut NodeContext<'_>, job: Job) -> Result<NodeOutput, NodeError> {
    let ffmpeg = find_ffmpeg(ctx.get("ffmpeg_path").as_str().unwrap_or_default())?;
    let policy = OnConflict::from_ctx(ctx);
    let seconds = ctx.get("timeout").as_f64().unwrap_or(0.0);
    let timeout = (seconds > 0.0).then(|| Duration::from_secs_f64(seconds));
    let extra: Vec<OsString> = ctx
        .get("extra_args")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(OsString::from)
        .collect();

    let (source, wanted) = (job.source.clone(), job.destination.clone());
    let prepared = blocking(ctx, move |_| {
        let original_size = fs::metadata(&source)
            .map_err(|err| fail("read", &source, err))?
            .len();
        let target = resolve_conflict(&wanted, policy)?;
        if let Target::Write { path, .. } = &target {
            create_parent(path)?;
        }
        Ok((target, original_size))
    })
    .await?;
    let (dest, original_size) = match prepared {
        (Target::Skip(existing), _) => {
            ctx.info(format!("skipped: {} already exists", existing.display()));
            let mut output = path_json(&existing);
            output["source"] = json!(text(&job.source));
            output["skipped"] = json!(true);
            return Ok(NodeOutput::new(output));
        }
        (Target::Write { path, .. }, size) => (path, size),
    };

    let partial = partial_path(&dest);
    let mut spec = Spec::new(&ffmpeg)
        .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(&job.source)
        .args(job.args)
        .args(extra)
        .arg(&partial);
    spec.timeout = timeout;
    // Deleted when the run ends unless it is renamed into place first.
    spec.cleanup.push(TempFile::new(partial.clone()));
    ctx.debug(format!("running {}", ffmpeg.display()));

    let final_dest = dest.clone();
    spec.on_success = Some(Box::new(move || fs::rename(&partial, &final_dest)));
    let ran = process::run_for(ctx, spec).await?;

    if ran.timed_out {
        return Err(NodeError::new(format!(
            "{} timed out after {seconds} s and FFmpeg was stopped",
            job.what
        )));
    }
    if !ran.success() {
        return Err(NodeError::new(format!(
            "FFmpeg could not {} {}: {}",
            job.what,
            job.source.display(),
            ran.tail()
        )));
    }
    let size = fs::metadata(&dest).map(|meta| meta.len()).unwrap_or(0);
    ctx.info(format!(
        "{} → {} ({original_size} → {size} bytes, {} ms)",
        job.source.display(),
        dest.display(),
        ran.duration_ms
    ));
    let mut output = path_json(&dest);
    output["source"] = json!(text(&job.source));
    output["size"] = json!(size);
    output["original_size"] = json!(original_size);
    output["duration_ms"] = json!(ran.duration_ms);
    output["skipped"] = json!(false);
    Ok(NodeOutput::new(output))
}

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// `media.convert`
pub struct ConvertMedia;

const CONVERT_FORMATS: &[(&str, &str)] = &[
    ("mp4", "MP4 video"),
    ("mkv", "MKV video"),
    ("webm", "WebM video"),
    ("mov", "MOV video"),
    ("avi", "AVI video"),
    ("gif", "Animated GIF"),
    ("mp3", "MP3 audio"),
    ("m4a", "M4A (AAC) audio"),
    ("wav", "WAV audio"),
    ("flac", "FLAC audio"),
    ("ogg", "Ogg Vorbis audio"),
    ("opus", "Opus audio"),
];

#[async_trait]
impl Node for ConvertMedia {
    fn meta(&self) -> NodeMeta {
        tail_fields(
            shared_fields(
                NodeMeta::new("media.convert", "Convert video / audio", NodeCategory::Media)
                    .description("Converts a video or audio file to another format using FFmpeg (must be installed).")
                    .icon("file-video"),
                "Video or audio file",
            )
            .field(
                ConfigField::select("format", "Convert to", CONVERT_FORMATS)
                    .required()
                    .default("mp4"),
            ),
            " with the new extension",
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let format = ctx.str("format")?.to_owned();
        let source = PathBuf::from(ctx.str("source")?);
        let dest = destination(
            &source,
            ctx.get("destination").as_str().unwrap_or_default(),
            "",
            &format,
        );
        // FFmpeg picks the container from the extension and sensible default codecs for it.
        let args = match format.as_str() {
            "mp4" | "mov" => os(&["-movflags", "+faststart"]),
            "mp3" | "m4a" | "wav" | "flac" | "ogg" | "opus" => os(&["-vn"]),
            _ => Vec::new(),
        };
        run_ffmpeg(
            ctx,
            Job {
                what: "convert",
                source,
                destination: dest,
                args,
            },
        )
        .await
    }
}

/// `media.compress_video`
pub struct CompressVideo;

#[async_trait]
impl Node for CompressVideo {
    fn meta(&self) -> NodeMeta {
        tail_fields(
            shared_fields(
                NodeMeta::new("media.compress_video", "Compress video", NodeCategory::Media)
                    .description("Re-encodes a video as a smaller H.264 MP4 using FFmpeg (must be installed).")
                    .icon("video"),
                "Video file",
            )
            .field(
                ConfigField::number("crf", "Quality (CRF)")
                    .default(28)
                    .integer()
                    .range(Some(18.0), Some(40.0))
                    .description("Lower is better quality and a larger file. 23 is near-original, 28 is a good default, 32+ is small."),
            )
            .field(
                ConfigField::select(
                    "preset",
                    "Speed",
                    &[
                        ("veryfast", "Very fast (larger file)"),
                        ("fast", "Fast"),
                        ("medium", "Balanced"),
                        ("slow", "Slow (smaller file)"),
                    ],
                )
                .default("medium"),
            )
            .field(
                ConfigField::number("max_height", "Maximum height (px)")
                    .integer()
                    .range(Some(144.0), Some(4320.0))
                    .placeholder("720")
                    .description("Taller videos are scaled down, keeping the aspect ratio. Empty keeps the size."),
            )
            .field(
                ConfigField::select(
                    "audio",
                    "Audio",
                    &[
                        ("96k", "AAC 96 kbit/s"),
                        ("128k", "AAC 128 kbit/s"),
                        ("192k", "AAC 192 kbit/s"),
                        ("copy", "Keep the original audio"),
                        ("none", "Remove audio"),
                    ],
                )
                .default("128k"),
            ),
            " as \"name_compressed.mp4\"",
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let source = PathBuf::from(ctx.str("source")?);
        let dest = destination(
            &source,
            ctx.get("destination").as_str().unwrap_or_default(),
            "_compressed",
            "mp4",
        );
        let crf = ctx.get("crf").as_u64().unwrap_or(28).clamp(18, 40);
        // Select fields only ever hold one of their options.
        let preset = ctx.get("preset").as_str().unwrap_or("medium");
        let mut args = os(&["-c:v", "libx264", "-preset", preset, "-crf"]);
        args.push(crf.to_string().into());
        // yuv420p plays everywhere; it needs even dimensions.
        let scale = match ctx.get("max_height").as_u64() {
            Some(height) => format!("scale=-2:'min(ih,{})',", height.clamp(144, 4320) / 2 * 2),
            None => String::new(),
        };
        args.extend(os(&["-vf"]));
        args.push(format!("{scale}scale=trunc(iw/2)*2:trunc(ih/2)*2,format=yuv420p").into());
        match ctx.get("audio").as_str() {
            Some("none") => args.extend(os(&["-an"])),
            Some("copy") => args.extend(os(&["-c:a", "copy"])),
            Some(rate @ ("96k" | "192k")) => args.extend(os(&["-c:a", "aac", "-b:a", rate])),
            _ => args.extend(os(&["-c:a", "aac", "-b:a", "128k"])),
        }
        args.extend(os(&["-movflags", "+faststart"]));
        run_ffmpeg(
            ctx,
            Job {
                what: "compress",
                source,
                destination: dest,
                args,
            },
        )
        .await
    }
}

/// `media.extract_audio`
pub struct ExtractAudio;

#[async_trait]
impl Node for ExtractAudio {
    fn meta(&self) -> NodeMeta {
        tail_fields(
            shared_fields(
                NodeMeta::new("media.extract_audio", "Extract audio", NodeCategory::Media)
                    .description("Saves the sound track of a video as an audio file using FFmpeg (must be installed).")
                    .icon("audio-lines"),
                "Video file",
            )
            .field(
                ConfigField::select(
                    "format",
                    "Audio format",
                    &[
                        ("mp3", "MP3"),
                        ("m4a", "M4A (AAC)"),
                        ("ogg", "Ogg Vorbis"),
                        ("wav", "WAV (uncompressed)"),
                        ("flac", "FLAC (lossless)"),
                    ],
                )
                .required()
                .default("mp3"),
            )
            .field(
                ConfigField::select(
                    "bitrate",
                    "Bitrate",
                    &[
                        ("96k", "96 kbit/s"),
                        ("128k", "128 kbit/s"),
                        ("192k", "192 kbit/s"),
                        ("256k", "256 kbit/s"),
                        ("320k", "320 kbit/s"),
                    ],
                )
                .default("192k")
                .show_when("format", &[json!("mp3"), json!("m4a"), json!("ogg")]),
            ),
            " with the audio extension",
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let format = ctx.str("format")?.to_owned();
        let source = PathBuf::from(ctx.str("source")?);
        let dest = destination(
            &source,
            ctx.get("destination").as_str().unwrap_or_default(),
            "",
            &format,
        );
        let bitrate = ctx.get("bitrate").as_str().unwrap_or("192k");
        let args = match format.as_str() {
            "m4a" => os(&["-vn", "-c:a", "aac", "-b:a", bitrate]),
            "ogg" => os(&["-vn", "-c:a", "libvorbis", "-b:a", bitrate]),
            "wav" => os(&["-vn", "-c:a", "pcm_s16le"]),
            "flac" => os(&["-vn", "-c:a", "flac"]),
            _ => os(&["-vn", "-c:a", "libmp3lame", "-b:a", bitrate]),
        };
        run_ffmpeg(
            ctx,
            Job {
                what: "extract audio from",
                source,
                destination: dest,
                args,
            },
        )
        .await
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

    /// Makes a one-second test clip with picture and sound, or returns `None` (and says so) when
    /// FFmpeg is not installed.
    fn sample(dir: &Path) -> Option<PathBuf> {
        let Some(ffmpeg) = find_program("ffmpeg") else {
            eprintln!("skipped: FFmpeg is not installed");
            return None;
        };
        let clip = dir.join("clip.mkv");
        let status = std::process::Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg("testsrc=duration=1:size=160x120:rate=10")
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
            .args(["-c:v", "mpeg4", "-c:a", "pcm_s16le", "-shortest"])
            .arg(&clip)
            .status()
            .expect("ffmpeg starts");
        if !status.success() {
            eprintln!("skipped: this FFmpeg cannot generate the test clip");
            return None;
        }
        Some(clip)
    }

    #[test]
    fn a_missing_ffmpeg_is_reported_clearly() {
        let dir = tempdir().expect("temp dir");
        let source = dir.path().join("a.mp4");
        fs::write(&source, "x").expect("write");
        let err = run(
            &ConvertMedia,
            json!({ "source": text(&source), "ffmpeg_path": text(&dir.path().join("no-ffmpeg")) }),
        )
        .expect_err("fails");
        assert!(err.to_string().starts_with("FFmpeg not found"), "{err}");
        assert!(FFMPEG_MISSING.starts_with("FFmpeg not found — install it"));
        assert!(find_ffmpeg(" ").is_ok() == find_program("ffmpeg").is_some());
    }

    #[test]
    fn destinations_are_derived_from_the_source() {
        let source = Path::new("/videos/clip.mov");
        assert_eq!(
            destination(source, "", "", "mp4"),
            Path::new("/videos/clip.mp4")
        );
        assert_eq!(
            destination(source, "", "", "mov"),
            Path::new("/videos/clip_converted.mov")
        );
        assert_eq!(
            destination(source, "", "_compressed", "mp4"),
            Path::new("/videos/clip_compressed.mp4")
        );
        assert_eq!(
            destination(source, "out/", "", "mp3"),
            Path::new("out").join("clip.mp3")
        );
        assert_eq!(
            destination(source, "x/y.webm", "", "mp4"),
            Path::new("x").join("y.webm")
        );
    }

    #[test]
    fn converts_compresses_and_extracts_audio() {
        let dir = tempdir().expect("temp dir");
        let Some(clip) = sample(dir.path()) else {
            return;
        };

        let out = run(
            &ConvertMedia,
            json!({ "source": text(&clip), "format": "avi" }),
        )
        .expect("converts");
        assert_eq!(out["path"], text(&dir.path().join("clip.avi")));
        assert!(out["size"].as_u64().expect("size") > 0);
        assert_eq!(out["skipped"], false);

        let out = run(
            &ExtractAudio,
            json!({ "source": text(&clip), "format": "wav" }),
        )
        .expect("extracts");
        let wav = dir.path().join("clip.wav");
        assert_eq!(out["path"], text(&wav));
        assert_eq!(&fs::read(&wav).expect("read")[..4], b"RIFF");

        // Conflict policy.
        let config =
            |policy: &str| json!({ "source": text(&clip), "format": "wav", "on_conflict": policy });
        assert_eq!(
            run(&ExtractAudio, config("skip")).expect("skips")["skipped"],
            true
        );
        assert_eq!(
            run(&ExtractAudio, config("rename")).expect("renames")["name"],
            "clip (1).wav"
        );
        run(&ExtractAudio, config("overwrite")).expect("overwrites");

        // H.264 needs libx264, which minimal FFmpeg builds lack.
        match run(
            &CompressVideo,
            json!({ "source": text(&clip), "max_height": 144, "audio": "none" }),
        ) {
            Ok(out) => {
                assert_eq!(out["name"], "clip_compressed.mp4");
                assert!(out["size"].as_u64().expect("size") > 0);
            }
            Err(err)
                if err.to_string().contains("libx264")
                    || err.to_string().contains("Unknown encoder") =>
            {
                eprintln!("skipped: this FFmpeg has no libx264");
            }
            Err(err) => panic!("compress failed: {err}"),
        }

        let leftovers = fs::read_dir(dir.path())
            .expect("list")
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
            .count();
        assert_eq!(leftovers, 0, "no partial file is left behind");
    }

    #[test]
    fn a_failed_conversion_reports_ffmpegs_message_and_leaves_no_file() {
        let dir = tempdir().expect("temp dir");
        if find_program("ffmpeg").is_none() {
            eprintln!("skipped: FFmpeg is not installed");
            return;
        }
        let source = dir.path().join("broken.mp4");
        fs::write(&source, "this is not a video").expect("write");
        let err = run(
            &ConvertMedia,
            json!({ "source": text(&source), "format": "mkv" }),
        )
        .expect_err("fails");
        assert!(
            err.to_string().starts_with("FFmpeg could not convert"),
            "{err}"
        );
        assert_eq!(
            fs::read_dir(dir.path()).expect("list").count(),
            1,
            "only the source remains"
        );
    }
}
