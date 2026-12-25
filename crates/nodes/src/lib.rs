//! Action nodes: files, archives, images, media, app control, HTTP and scripts.
//!
//! Every node implements `das_core::Node` and describes itself with a `NodeMeta`; the editor
//! builds its palette and config forms from that. [`register`] adds them all to a registry.
//!
//! Shared rules, enforced by the helpers in this crate:
//!
//! - External programs get an argv array ([`process`]); user values never pass through a shell.
//!   The script nodes run user-written script text, by design, from a private temp file.
//! - File and CPU work runs on the blocking pool; processes and sockets on a short-lived IO
//!   runtime ([`io`]). Both stop promptly on cancellation, and child processes are killed with
//!   everything they started.
//! - Captured output (process output, HTTP bodies, file content, lists) is size-capped and says
//!   so with a `truncated` flag.
//! - Nodes that write take an `on_conflict` policy: keep both, overwrite or skip.

mod app;
mod archive;
mod common;
mod files;
mod http;
mod images;
mod io;
mod media;
mod organize;
mod process;
mod script;

pub use app::{LaunchApp, OpenFile, OpenUrl, RunCommand};
pub use archive::{Compress, Extract};
pub use files::{
    CopyFile, CreateFolder, DeleteFile, FileInfo, ListFolder, MoveFile, ReadText, RenameFile,
    WriteText,
};
pub use http::HttpRequest;
pub use images::{CompressImage, ConvertImage, Resize};
pub use media::{CompressVideo, ConvertMedia, ExtractAudio};
pub use organize::Organize;
pub use script::{PowerShellScript, PythonScript, ShellScript};

use das_core::NodeRegistry;

/// Registers every action node. Called once at startup by the shell.
pub fn register(registry: &mut NodeRegistry) {
    // Files
    registry.register(MoveFile);
    registry.register(CopyFile);
    registry.register(RenameFile);
    registry.register(DeleteFile);
    registry.register(CreateFolder);
    registry.register(ListFolder);
    registry.register(FileInfo);
    registry.register(ReadText);
    registry.register(WriteText);
    registry.register(Organize);
    // Archives
    registry.register(Compress);
    registry.register(Extract);
    // Images
    registry.register(Resize);
    registry.register(CompressImage);
    registry.register(ConvertImage);
    // Video and audio (system FFmpeg)
    registry.register(ConvertMedia);
    registry.register(CompressVideo);
    registry.register(ExtractAudio);
    // App control
    registry.register(LaunchApp);
    registry.register(OpenUrl);
    registry.register(OpenFile);
    registry.register(RunCommand);
    // Network
    registry.register(HttpRequest);
    // Scripts
    registry.register(ShellScript);
    registry.register(PowerShellScript);
    registry.register(PythonScript);
}

#[cfg(test)]
mod tests {
    use super::*;
    use das_core::{FieldType, NodeBehavior};

    /// Every node type id, in registration order. Ids are stored in workflows: never rename one.
    const IDS: [&str; 26] = [
        "files.move",
        "files.copy",
        "files.rename",
        "files.delete",
        "files.create_folder",
        "files.list",
        "files.info",
        "files.read_text",
        "files.write_text",
        "files.organize",
        "archive.compress",
        "archive.extract",
        "image.resize",
        "image.compress",
        "image.convert",
        "media.convert",
        "media.compress_video",
        "media.extract_audio",
        "app.launch",
        "app.open_url",
        "app.open_file",
        "app.run_command",
        "http.request",
        "script.shell",
        "script.powershell",
        "script.python",
    ];

    #[test]
    fn registers_every_node_next_to_the_builtins() {
        let mut registry = NodeRegistry::with_builtins();
        let builtins = registry.len();
        register(&mut registry);
        assert_eq!(registry.len(), builtins + IDS.len());
        for id in IDS {
            assert!(registry.contains(id), "{id} is registered");
        }
    }

    #[test]
    fn metadata_is_complete_enough_to_render_a_form() {
        let mut registry = NodeRegistry::new();
        register(&mut registry);
        for meta in registry.metadata() {
            let id = &meta.id;
            assert!(!meta.name.is_empty(), "{id}: name");
            assert!(
                meta.description.ends_with('.'),
                "{id}: one-sentence description"
            );
            assert!(!meta.icon.is_empty(), "{id}: icon");
            assert_eq!(meta.behavior, NodeBehavior::Action, "{id}");
            assert!(!meta.output_fields.is_empty(), "{id}: documented output");
            assert!(!meta.config.is_empty(), "{id}: config");
            for field in &meta.config {
                assert!(!field.label.is_empty(), "{id}.{}: label", field.key);
                if let FieldType::Select { options } = &field.field_type {
                    assert!(
                        !field.default.is_null(),
                        "{id}.{}: selects need a default",
                        field.key
                    );
                    assert!(options.len() >= 2, "{id}.{}: options", field.key);
                }
                if matches!(field.field_type, FieldType::Boolean) {
                    assert!(
                        field.default.is_boolean(),
                        "{id}.{}: booleans need a default",
                        field.key
                    );
                }
            }
            for output in &meta.output_fields {
                assert!(
                    !output.description.is_empty(),
                    "{id}: output `{}`",
                    output.name
                );
            }
        }
    }
}
