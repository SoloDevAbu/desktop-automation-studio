//! Image nodes: resize, compress and convert (JPEG, PNG, WebP, GIF, BMP).
//!
//! Decoding, scaling and encoding are CPU work and run on the blocking pool.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use das_core::{
    CancellationToken, ConfigField, Node, NodeCategory, NodeContext, NodeError, NodeMeta,
    NodeOutput, PathMode, async_trait,
};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage};
use serde_json::{Value, json};

use crate::common::{
    OnConflict, Target, blocking, check, conflict_field, create_parent, fail, file_name, path_json,
    resolve_conflict, text,
};

const FORMATS: &[(&str, &str)] = &[
    ("jpeg", "JPEG"),
    ("png", "PNG"),
    ("webp", "WebP (lossless)"),
    ("gif", "GIF"),
    ("bmp", "BMP"),
];

fn format_from_name(name: &str) -> Option<ImageFormat> {
    Some(match name.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "png" => ImageFormat::Png,
        "webp" => ImageFormat::WebP,
        "gif" => ImageFormat::Gif,
        "bmp" => ImageFormat::Bmp,
        _ => return None,
    })
}

fn format_name(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Jpeg => "jpeg",
        ImageFormat::Png => "png",
        ImageFormat::WebP => "webp",
        ImageFormat::Gif => "gif",
        _ => "bmp",
    }
}

fn extension_of(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Jpeg => "jpg",
        other => format_name(other),
    }
}

struct Loaded {
    image: DynamicImage,
    format: Option<ImageFormat>,
    bytes: u64,
}

/// Decodes an image, applying the EXIF orientation so photos do not come out rotated once the
/// metadata is gone.
fn load(path: &Path) -> Result<Loaded, NodeError> {
    let bad = |err: image::ImageError| fail("read the image", path, err);
    let bytes = fs::metadata(path)
        .map_err(|err| fail("read", path, err))?
        .len();
    let reader = ImageReader::open(path)
        .and_then(ImageReader::with_guessed_format)
        .map_err(|err| fail("read", path, err))?;
    let format = reader.format();
    let mut decoder = reader.into_decoder().map_err(bad)?;
    let orientation = decoder.orientation().map_err(bad)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(bad)?;
    image.apply_orientation(orientation);
    Ok(Loaded {
        image,
        format,
        bytes,
    })
}

/// JPEG has no transparency: blend onto white instead of letting transparent areas turn black.
fn flatten(image: &DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let rgba = image.to_rgba8();
    let mut out = RgbImage::new(rgba.width(), rgba.height());
    for (source, target) in rgba.pixels().zip(out.pixels_mut()) {
        let alpha = u32::from(source[3]);
        for channel in 0..3 {
            let blended = (u32::from(source[channel]) * alpha + 255 * (255 - alpha)) / 255;
            target[channel] = blended as u8;
        }
    }
    out
}

fn encode(image: &DynamicImage, format: ImageFormat, quality: u8) -> Result<Vec<u8>, NodeError> {
    let mut bytes = Vec::new();
    let result = match format {
        ImageFormat::Jpeg => JpegEncoder::new_with_quality(&mut bytes, quality.clamp(1, 100))
            .encode_image(&flatten(image)),
        ImageFormat::Png => {
            // PNG is lossless: "quality" only chooses how hard to compress.
            let effort = if quality >= 90 {
                CompressionType::Fast
            } else {
                CompressionType::Best
            };
            image.write_with_encoder(PngEncoder::new_with_quality(
                &mut bytes,
                effort,
                PngFilter::Adaptive,
            ))
        }
        ImageFormat::WebP => {
            let rgba = DynamicImage::ImageRgba8(image.to_rgba8());
            rgba.write_with_encoder(WebPEncoder::new_lossless(&mut bytes))
        }
        ImageFormat::Gif => DynamicImage::ImageRgba8(image.to_rgba8())
            .write_to(&mut Cursor::new(&mut bytes), format),
        _ => DynamicImage::ImageRgb8(flatten(image)).write_to(&mut Cursor::new(&mut bytes), format),
    };
    result.map(|()| bytes).map_err(|err| {
        NodeError::new(format!(
            "cannot encode the image as {}: {err}",
            format_name(format)
        ))
    })
}

/// Where the result goes: the destination field, or a sibling of the source named
/// `<stem><suffix>.<ext>` when it is empty. A destination folder keeps the source's name.
fn destination(
    source: &Path,
    destination: &str,
    suffix: &str,
    forced: Option<ImageFormat>,
) -> Result<PathBuf, NodeError> {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let extension = match forced {
        Some(format) => extension_of(format).to_owned(),
        None => source
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
    };
    let named = |stem: &str| {
        if extension.is_empty() {
            stem.to_owned()
        } else {
            format!("{stem}.{extension}")
        }
    };
    if destination.is_empty() {
        // Converting already changes the name; add the suffix only if it would not.
        let same_name = named(&stem) == file_name(source)?.to_string_lossy();
        let stem = if same_name {
            format!("{stem}{suffix}")
        } else {
            stem.into_owned()
        };
        return Ok(source.with_file_name(named(&stem)));
    }
    let path = crate::common::clean(destination);
    if destination.ends_with(['/', '\\']) || path.is_dir() {
        return Ok(path.join(named(&stem)));
    }
    Ok(path)
}

struct Job {
    source: PathBuf,
    destination: String,
    suffix: &'static str,
    /// The output format, or `None` to take it from the destination's extension (falling back
    /// to the source's format).
    format: Option<ImageFormat>,
    quality: u8,
    policy: OnConflict,
}

/// Loads, transforms and saves one image. `transform` returns the image to write.
fn process(
    job: &Job,
    token: &CancellationToken,
    transform: impl FnOnce(DynamicImage) -> Result<DynamicImage, NodeError>,
) -> Result<Value, NodeError> {
    let dest = destination(&job.source, &job.destination, job.suffix, job.format)?;
    let dest = match resolve_conflict(&dest, job.policy)? {
        Target::Skip(existing) => {
            let mut output = path_json(&existing);
            output["source"] = json!(text(&job.source));
            output["skipped"] = json!(true);
            return Ok(output);
        }
        Target::Write { path, .. } => path,
    };
    let loaded = load(&job.source)?;
    let format = job
        .format
        .or_else(|| {
            dest.extension()
                .and_then(|ext| format_from_name(&ext.to_string_lossy()))
        })
        .or(loaded.format.filter(|format| {
            format_from_name(format_name(*format)).is_some_and(|known| known == *format)
        }))
        .ok_or_else(|| {
            NodeError::new(format!(
                "cannot tell the image format of {}: use a .jpg, .png, .webp, .gif or .bmp name",
                dest.display()
            ))
        })?;
    check(token)?;
    let (original_width, original_height) = (loaded.image.width(), loaded.image.height());
    let image = transform(loaded.image)?;
    check(token)?;
    let bytes = encode(&image, format, job.quality)?;
    check(token)?;
    create_parent(&dest)?;
    fs::write(&dest, &bytes).map_err(|err| fail("write", &dest, err))?;

    let mut output = path_json(&dest);
    output["source"] = json!(text(&job.source));
    output["skipped"] = json!(false);
    output["format"] = json!(format_name(format));
    output["width"] = json!(image.width());
    output["height"] = json!(image.height());
    output["original_width"] = json!(original_width);
    output["original_height"] = json!(original_height);
    output["size"] = json!(bytes.len());
    output["original_size"] = json!(loaded.bytes);
    Ok(output)
}

fn common_fields(meta: NodeMeta) -> NodeMeta {
    meta.field(
        ConfigField::path("source", "Image", PathMode::File)
            .required()
            .default("{{ input.path }}")
            .description(
                "JPEG, PNG, WebP, GIF or BMP. Defaults to the path from the previous step.",
            ),
    )
}

fn destination_field(suffix: &str) -> ConfigField {
    ConfigField::path("destination", "Save as", PathMode::Any)
        .for_writing()
        .description(&format!(
            "A file path, or a folder to keep the name. Empty saves next to the original as \
         \"name{suffix}\". To replace the original, enter its own path and choose Overwrite."
        ))
}

fn quality_field(default: u8) -> ConfigField {
    ConfigField::number("quality", "Quality")
        .default(default)
        .integer()
        .range(Some(1.0), Some(100.0))
        .description("JPEG quality, 1 (smallest) to 100 (best). PNG and WebP are lossless: lower values only compress harder.")
}

fn outputs(meta: NodeMeta) -> NodeMeta {
    meta.output_field("path", "string", "The image that was written.")
        .output_field("name", "string", "File name with extension.")
        .output_field("stem", "string", "File name without extension.")
        .output_field(
            "extension",
            "string",
            "Lowercase extension without the dot.",
        )
        .output_field("parent", "string", "Folder that contains the image.")
        .output_field("source", "string", "The original image.")
        .output_field("format", "string", "`jpeg`, `png`, `webp`, `gif` or `bmp`.")
        .output_field("width", "number", "Width of the result in pixels.")
        .output_field("height", "number", "Height of the result in pixels.")
        .output_field("original_width", "number", "Width of the original.")
        .output_field("original_height", "number", "Height of the original.")
        .output_field("size", "number", "Size of the result in bytes.")
        .output_field("original_size", "number", "Size of the original in bytes.")
        .output_field(
            "skipped",
            "boolean",
            "True when the destination existed and was left alone.",
        )
}

fn quality(ctx: &NodeContext<'_>) -> u8 {
    ctx.get("quality").as_u64().unwrap_or(85).clamp(1, 100) as u8
}

fn log_result(ctx: &NodeContext<'_>, verb: &str, output: &Value) {
    let path = output["path"].as_str().unwrap_or_default();
    if output["skipped"] == true {
        ctx.info(format!("skipped: {path} already exists"));
    } else {
        ctx.info(format!(
            "{verb} {} → {path} ({}×{}, {} → {} bytes)",
            output["source"].as_str().unwrap_or_default(),
            output["width"],
            output["height"],
            output["original_size"],
            output["size"],
        ));
    }
}

/// The target size for a resize. A missing side follows the aspect ratio.
fn target_size(
    (width, height): (u32, u32),
    want_width: Option<u32>,
    want_height: Option<u32>,
) -> (u32, u32) {
    let scale = |side: u32, from: u32, to: u32| -> u32 {
        ((u64::from(side) * u64::from(to) + u64::from(from) / 2) / u64::from(from.max(1))).max(1)
            as u32
    };
    match (want_width, want_height) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, scale(height, width, w)),
        (None, Some(h)) => (scale(width, height, h), h),
        (None, None) => (width, height),
    }
}

/// `image.resize`
pub struct Resize;

#[async_trait]
impl Node for Resize {
    fn meta(&self) -> NodeMeta {
        outputs(
            common_fields(
                NodeMeta::new("image.resize", "Resize image", NodeCategory::Media)
                    .description("Scales an image to a width and/or height.")
                    .icon("scaling"),
            )
            .field(
                ConfigField::number("width", "Width (px)")
                    .integer()
                    .range(Some(1.0), Some(30_000.0))
                    .description("Leave width or height empty to keep the aspect ratio."),
            )
            .field(
                ConfigField::number("height", "Height (px)")
                    .integer()
                    .range(Some(1.0), Some(30_000.0)),
            )
            .field(
                ConfigField::select(
                    "mode",
                    "When both are set",
                    &[
                        ("fit", "Fit inside (keep aspect ratio)"),
                        ("fill", "Fill and crop (keep aspect ratio)"),
                        ("exact", "Stretch to the exact size"),
                    ],
                )
                .default("fit"),
            )
            .field(
                ConfigField::boolean("upscale", "Enlarge smaller images")
                    .default(false)
                    .description("Off: an image that already fits is saved at its own size."),
            )
            .field(destination_field("_resized"))
            .field(quality_field(85))
            .field(conflict_field("rename")),
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let side = |key: &str| ctx.get(key).as_u64().map(|v| v.clamp(1, 30_000) as u32);
        let (want_width, want_height) = (side("width"), side("height"));
        if want_width.is_none() && want_height.is_none() {
            return Err(NodeError::new("set a width, a height or both"));
        }
        let mode = ctx.get("mode").as_str().unwrap_or("fit").to_owned();
        let upscale = ctx.flag("upscale");
        let job = Job {
            source: PathBuf::from(ctx.str("source")?),
            destination: ctx
                .get("destination")
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            suffix: "_resized",
            format: None,
            quality: quality(ctx),
            policy: OnConflict::from_ctx(ctx),
        };
        let output = blocking(ctx, move |token| {
            process(&job, token, |image| {
                let (own_width, own_height) = (image.width(), image.height());
                let (width, height) = target_size((own_width, own_height), want_width, want_height);
                let both = want_width.is_some() && want_height.is_some();
                let filter = FilterType::CatmullRom;
                Ok(match mode.as_str() {
                    "fill" if both => {
                        let grows = width > own_width || height > own_height;
                        let (width, height) = if grows && !upscale {
                            // Crop to the aspect ratio without enlarging.
                            fit_within((width, height), (own_width, own_height))
                        } else {
                            (width, height)
                        };
                        image.resize_to_fill(width, height, filter)
                    }
                    "exact" if both => {
                        let (width, height) = if upscale {
                            (width, height)
                        } else {
                            (width.min(own_width), height.min(own_height))
                        };
                        image.resize_exact(width, height, filter)
                    }
                    // Fit inside the box, or follow the aspect ratio from one side.
                    _ if own_width <= width && own_height <= height && !upscale => image,
                    _ if both => image.resize(width, height, filter),
                    _ => image.resize_exact(width, height, filter),
                })
            })
        })
        .await?;
        log_result(ctx, "resized", &output);
        Ok(NodeOutput::new(output))
    }
}

/// The largest size with the aspect ratio of `shape` that fits inside `limit`.
fn fit_within(shape: (u32, u32), limit: (u32, u32)) -> (u32, u32) {
    let by_width =
        u64::from(limit.0) * u64::from(shape.1) <= u64::from(limit.1) * u64::from(shape.0);
    if by_width {
        let height = u64::from(limit.0) * u64::from(shape.1) / u64::from(shape.0.max(1));
        (limit.0, height.max(1) as u32)
    } else {
        let width = u64::from(limit.1) * u64::from(shape.0) / u64::from(shape.1.max(1));
        (width.max(1) as u32, limit.1)
    }
}

/// `image.compress`
pub struct CompressImage;

#[async_trait]
impl Node for CompressImage {
    fn meta(&self) -> NodeMeta {
        outputs(
            common_fields(
                NodeMeta::new("image.compress", "Compress image", NodeCategory::Media)
                    .description("Re-encodes an image to make the file smaller.")
                    .icon("image-down"),
            )
            .field(quality_field(75))
            .field(destination_field("_compressed"))
            .field(conflict_field("rename")),
        )
        .output_field(
            "saved_bytes",
            "number",
            "How much smaller the result is (negative if it grew).",
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let job = Job {
            source: PathBuf::from(ctx.str("source")?),
            destination: ctx
                .get("destination")
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            suffix: "_compressed",
            format: None,
            quality: ctx.get("quality").as_u64().unwrap_or(75).clamp(1, 100) as u8,
            policy: OnConflict::from_ctx(ctx),
        };
        let mut output = blocking(ctx, move |token| process(&job, token, Ok)).await?;
        if output["skipped"] == false {
            let saved = output["original_size"].as_i64().unwrap_or(0)
                - output["size"].as_i64().unwrap_or(0);
            output["saved_bytes"] = json!(saved);
            if saved < 0 {
                ctx.warn("the result is larger than the original; try a lower quality");
            }
        }
        log_result(ctx, "compressed", &output);
        Ok(NodeOutput::new(output))
    }
}

/// `image.convert`
pub struct ConvertImage;

#[async_trait]
impl Node for ConvertImage {
    fn meta(&self) -> NodeMeta {
        outputs(
            common_fields(
                NodeMeta::new("image.convert", "Convert image", NodeCategory::Media)
                    .description("Saves an image in another format: JPEG, PNG, WebP, GIF or BMP.")
                    .icon("image-play"),
            )
            .field(
                ConfigField::select("format", "Convert to", FORMATS)
                    .required()
                    .default("jpeg")
                    .description("Animated GIFs are converted from their first frame."),
            )
            .field(destination_field(""))
            .field(quality_field(85))
            .field(conflict_field("rename")),
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let format = format_from_name(ctx.str("format")?)
            .ok_or_else(|| NodeError::new("Convert to: unknown image format"))?;
        let job = Job {
            source: PathBuf::from(ctx.str("source")?),
            destination: ctx
                .get("destination")
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            suffix: "_converted",
            format: Some(format),
            quality: quality(ctx),
            policy: OnConflict::from_ctx(ctx),
        };
        let output = blocking(ctx, move |token| process(&job, token, Ok)).await?;
        log_result(ctx, "converted", &output);
        Ok(NodeOutput::new(output))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use das_core::testing::NodeTester;
    use image::{Rgba, RgbaImage};
    use tempfile::tempdir;

    fn run(node: &dyn Node, config: Value) -> Result<Value, NodeError> {
        NodeTester::new()
            .config(config)
            .run(node)
            .map(|out| out.data)
    }

    /// Writes a gradient test image; the format follows the extension.
    pub(crate) fn sample(path: &Path, width: u32, height: u32) {
        let image = RgbaImage::from_fn(width, height, |x, y| {
            Rgba([(x * 255 / width) as u8, (y * 255 / height) as u8, 120, 255])
        });
        let image = DynamicImage::ImageRgba8(image);
        let format =
            format_from_name(&path.extension().expect("ext").to_string_lossy()).expect("format");
        fs::write(path, encode(&image, format, 90).expect("encodes")).expect("write");
    }

    fn dimensions(path: &Path) -> (u32, u32) {
        image::image_dimensions(path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
    }

    #[test]
    fn resize_fits_fills_and_stretches() {
        let dir = tempdir().expect("temp dir");
        let source = dir.path().join("photo.png");
        sample(&source, 400, 200);
        let config = |extra: Value| {
            let mut config = json!({ "source": text(&source) });
            for (key, value) in extra.as_object().expect("object") {
                config[key] = value.clone();
            }
            config
        };

        let out = run(&Resize, config(json!({ "width": 100 }))).expect("resizes");
        assert_eq!(out["name"], "photo_resized.png");
        assert_eq!(
            (out["width"].as_u64(), out["height"].as_u64()),
            (Some(100), Some(50))
        );
        assert_eq!(dimensions(&dir.path().join("photo_resized.png")), (100, 50));
        assert_eq!(out["original_width"], 400);
        assert!(source.exists(), "the original is kept");

        let out = run(&Resize, config(json!({ "height": 100 }))).expect("resizes");
        assert_eq!(
            out["name"], "photo_resized (1).png",
            "conflicts are renamed by default"
        );
        assert_eq!(
            (out["width"].as_u64(), out["height"].as_u64()),
            (Some(200), Some(100))
        );

        let fit = dir.path().join("fit.png");
        let out = run(
            &Resize,
            config(json!({ "width": 100, "height": 100, "destination": text(&fit) })),
        )
        .expect("resizes");
        assert_eq!(
            (out["width"].as_u64(), out["height"].as_u64()),
            (Some(100), Some(50))
        );

        let fill = dir.path().join("fill.png");
        run(
            &Resize,
            config(
                json!({ "width": 100, "height": 100, "mode": "fill", "destination": text(&fill) }),
            ),
        )
        .expect("resizes");
        assert_eq!(dimensions(&fill), (100, 100));

        let exact = dir.path().join("exact.jpg");
        let out = run(
            &Resize,
            config(
                json!({ "width": 30, "height": 90, "mode": "exact", "destination": text(&exact) }),
            ),
        )
        .expect("resizes");
        assert_eq!(dimensions(&exact), (30, 90));
        assert_eq!(
            out["format"], "jpeg",
            "the destination's extension picks the format"
        );

        let big = dir.path().join("big.png");
        let out = run(
            &Resize,
            config(json!({ "width": 800, "destination": text(&big) })),
        )
        .expect("resizes");
        assert_eq!(out["width"], 400, "images are not enlarged unless asked");
        let out = run(
            &Resize,
            config(json!({ "width": 800, "destination": text(&big), "upscale": true, "on_conflict": "overwrite" })),
        )
        .expect("resizes");
        assert_eq!(
            (out["width"].as_u64(), out["height"].as_u64()),
            (Some(800), Some(400))
        );
    }

    #[test]
    fn resize_validates_its_input() {
        let dir = tempdir().expect("temp dir");
        let source = dir.path().join("a.png");
        sample(&source, 10, 10);
        let err = run(&Resize, json!({ "source": text(&source) })).expect_err("fails");
        assert!(err.to_string().contains("width"), "{err}");

        let err = run(
            &Resize,
            json!({ "source": text(&dir.path().join("none.png")), "width": 5 }),
        )
        .expect_err("fails");
        assert!(err.to_string().contains("none.png"), "{err}");

        let text_file = dir.path().join("fake.png");
        fs::write(&text_file, "not an image").expect("write");
        let err =
            run(&Resize, json!({ "source": text(&text_file), "width": 5 })).expect_err("fails");
        assert!(err.to_string().contains("cannot read the image"), "{err}");
    }

    #[test]
    fn compress_shrinks_a_jpeg_and_honours_conflicts() {
        let dir = tempdir().expect("temp dir");
        let source = dir.path().join("photo.jpg");
        sample(&source, 300, 300);
        let original = fs::metadata(&source).expect("meta").len();

        let out = run(
            &CompressImage,
            json!({ "source": text(&source), "quality": 20 }),
        )
        .expect("compresses");
        assert_eq!(out["name"], "photo_compressed.jpg");
        assert!(out["size"].as_u64().expect("size") < original);
        assert_eq!(
            out["saved_bytes"].as_u64(),
            Some(original - out["size"].as_u64().expect("size"))
        );
        assert_eq!(out["width"], 300);

        let config = |policy: &str| json!({ "source": text(&source), "destination": text(&source), "quality": 20, "on_conflict": policy });
        assert_eq!(
            run(&CompressImage, config("skip")).expect("skips")["skipped"],
            true
        );
        assert_eq!(fs::metadata(&source).expect("meta").len(), original);
        assert_eq!(
            run(&CompressImage, config("rename")).expect("renames")["name"],
            "photo (1).jpg"
        );
        run(&CompressImage, config("overwrite")).expect("overwrites");
        assert!(
            fs::metadata(&source).expect("meta").len() < original,
            "replaced in place"
        );
    }

    #[test]
    fn convert_writes_every_supported_format() {
        let dir = tempdir().expect("temp dir");
        let source = dir.path().join("pic.png");
        sample(&source, 64, 48);
        for (format, extension) in [
            ("jpeg", "jpg"),
            ("webp", "webp"),
            ("gif", "gif"),
            ("bmp", "bmp"),
        ] {
            let out = run(
                &ConvertImage,
                json!({ "source": text(&source), "format": format }),
            )
            .unwrap_or_else(|err| panic!("{format}: {err}"));
            let path = dir.path().join(format!("pic.{extension}"));
            assert_eq!(out["path"], text(&path));
            assert_eq!(out["format"], format);
            assert_eq!(dimensions(&path), (64, 48));
            assert_eq!(
                ImageReader::open(&path)
                    .expect("open")
                    .with_guessed_format()
                    .expect("guess")
                    .format(),
                format_from_name(format)
            );
        }
        // Back to PNG from WebP, into a folder.
        let folder = dir.path().join("out");
        fs::create_dir(&folder).expect("mkdir");
        let out = run(
            &ConvertImage,
            json!({ "source": text(&dir.path().join("pic.webp")), "format": "png", "destination": text(&folder) }),
        )
        .expect("converts");
        assert_eq!(out["path"], text(&folder.join("pic.png")));

        // Same format, no destination: the name gets a suffix instead of colliding.
        let out = run(
            &ConvertImage,
            json!({ "source": text(&source), "format": "png" }),
        )
        .expect("converts");
        assert_eq!(out["name"], "pic_converted.png");
    }

    #[test]
    fn transparent_pixels_become_white_in_jpeg() {
        let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 0])));
        assert_eq!(flatten(&image).get_pixel(0, 0).0, [255, 255, 255]);
    }

    #[test]
    fn sizes_follow_the_aspect_ratio() {
        assert_eq!(target_size((400, 200), Some(100), None), (100, 50));
        assert_eq!(target_size((400, 200), None, Some(50)), (100, 50));
        assert_eq!(target_size((3, 1000), Some(1), None), (1, 333));
        assert_eq!(fit_within((100, 100), (400, 200)), (200, 200));
        assert_eq!(fit_within((200, 100), (50, 500)), (50, 25));
    }
}
