//! App control nodes: launch an application, open a URL or file, run a command.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use das_core::{
    ConfigField, Node, NodeCategory, NodeContext, NodeError, NodeMeta, NodeOutput, PathMode,
    async_trait,
};
use serde_json::{Value, json};

use crate::common::{blocking, text};
use crate::process::{
    self, Spec, apply_common, cwd_field, env_field, fail_field, find_program, max_output_field,
    output_fields, timeout_field,
};

fn string_list(value: &Value) -> Vec<OsString> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(OsString::from)
        .collect()
}

/// `app.launch`
pub struct LaunchApp;

/// Starts `program` detached from this process and returns its process id when known.
///
/// Nothing is waited for and no output is captured: the application outlives the workflow.
fn launch(program: &Path, args: &[OsString], cwd: Option<&Path>) -> std::io::Result<Option<u32>> {
    #[cfg(windows)]
    let (mut command, direct) = {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        let mut command = std::process::Command::new(program);
        command.args(args);
        // A console program gets its own window; for GUI programs the flag has no effect.
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NEW_CONSOLE);
        (command, true)
    };
    #[cfg(target_os = "macos")]
    let (mut command, direct) = if program.extension().is_some_and(|ext| ext == "app") {
        // Application bundles are started by Launch Services.
        let mut command = std::process::Command::new("/usr/bin/open");
        command.arg("-n").arg("-a").arg(program);
        if !args.is_empty() {
            command.arg("--args").args(args);
        }
        (command, false)
    } else {
        (detached_through_sh(program, args), false)
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let (mut command, direct) = (detached_through_sh(program, args), false);

    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command.stdin(Stdio::null()).stderr(Stdio::null());
    if direct {
        command.stdout(Stdio::null());
        return command.spawn().map(|child| Some(child.id()));
    }
    // The helper exits at once (and is reaped here); it prints the application's pid, if any.
    let output = command.stdout(Stdio::piped()).output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(format!(
            "the launcher exited with {}",
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().parse().ok())
}

/// On Unix a child must be waited for or it stays a zombie. A fixed `sh` one-liner starts the
/// program in the background and exits, which hands the program to init. The program and its
/// arguments travel as positional parameters (`$0`, `$@`) and are never part of the script text.
#[cfg(unix)]
fn detached_through_sh(program: &Path, args: &[OsString]) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(r#""$0" "$@" >/dev/null 2>&1 & echo $!"#)
        .arg(program)
        .args(args)
        .process_group(0);
    command
}

#[async_trait]
impl Node for LaunchApp {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("app.launch", "Launch application", NodeCategory::App)
            .description("Starts a program and continues without waiting for it to finish.")
            .icon("rocket")
            .field(
                ConfigField::path("path", "Application", PathMode::File)
                    .required()
                    .placeholder("notepad.exe")
                    .description("A full path, or the name of a program on your PATH."),
            )
            .field(ConfigField::list("args", "Arguments").description(
                "One argument per item. They are passed as they are, with no shell involved.",
            ))
            .field(cwd_field())
            .output_field("path", "string", "The program that was started.")
            .output_field(
                "pid",
                "number",
                "Process id of the application, when the system reports one.",
            )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let wanted = ctx.str("path")?.to_owned();
        let args = string_list(ctx.get("args"));
        let cwd = ctx
            .get("cwd")
            .as_str()
            .filter(|cwd| !cwd.is_empty())
            .map(PathBuf::from);
        let (program, pid) = blocking(ctx, move |_| {
            // A macOS application bundle is a folder, so `find_program` does not apply to it.
            let bundle = cfg!(target_os = "macos") && Path::new(&wanted).is_dir();
            let program = if bundle {
                PathBuf::from(&wanted)
            } else {
                find_program(&wanted).ok_or_else(|| {
                    NodeError::new(format!("cannot launch {wanted}: the program was not found"))
                })?
            };
            if let Some(cwd) = &cwd
                && !cwd.is_dir()
            {
                return Err(NodeError::new(format!(
                    "working folder {} does not exist",
                    cwd.display()
                )));
            }
            let pid = launch(&program, &args, cwd.as_deref()).map_err(|err| {
                NodeError::new(format!("cannot launch {}: {err}", program.display()))
            })?;
            Ok((program, pid))
        })
        .await?;
        ctx.info(match pid {
            Some(pid) => format!("launched {} (pid {pid})", program.display()),
            None => format!("launched {}", program.display()),
        });
        Ok(NodeOutput::new(
            json!({ "path": text(&program), "pid": pid }),
        ))
    }
}

/// The program and arguments that hand `target` (a URL or a file) to the desktop's default
/// handler. The target is always a single argv entry.
pub(crate) fn opener(target: &str) -> (PathBuf, Vec<OsString>) {
    if cfg!(windows) {
        let system = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        (
            system.join("System32").join("rundll32.exe"),
            vec!["url.dll,FileProtocolHandler".into(), target.into()],
        )
    } else if cfg!(target_os = "macos") {
        (PathBuf::from("/usr/bin/open"), vec![target.into()])
    } else {
        (PathBuf::from("xdg-open"), vec![target.into()])
    }
}

async fn open_target(ctx: &NodeContext<'_>, target: &str) -> Result<(), NodeError> {
    let (program, args) = opener(target);
    let program = find_program(&text(&program)).ok_or_else(|| {
        NodeError::new(format!(
            "cannot open {target}: {} is not available on this system",
            program.display()
        ))
    })?;
    let mut spec = Spec::new(program).args(args);
    spec.timeout = Some(Duration::from_secs(30));
    let output = process::run_for(ctx, spec).await?;
    if output.timed_out || !output.success() {
        let tail = output.tail();
        return Err(NodeError::new(format!(
            "cannot open {target}{}",
            if tail.is_empty() {
                String::new()
            } else {
                format!(": {tail}")
            }
        )));
    }
    Ok(())
}

/// Checks a URL and adds `https://` when it has no scheme. Only web and mail links are opened:
/// other schemes can start arbitrary programs.
pub(crate) fn normalize_url(url: &str) -> Result<String, NodeError> {
    let url = url.trim();
    if url.is_empty() || url.contains(char::is_whitespace) || url.contains(char::is_control) {
        return Err(NodeError::new(format!("`{url}` is not a valid URL")));
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
    {
        return Ok(url.to_owned());
    }
    let scheme_end = url.find(':').filter(|&end| {
        end > 0
            && url[..end]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    });
    // `example.com:8080/x` has a colon but no scheme.
    let has_scheme =
        scheme_end.is_some_and(|end| !url[end + 1..].starts_with(|c: char| c.is_ascii_digit()));
    if has_scheme || url.starts_with('-') {
        return Err(NodeError::new(format!(
            "cannot open `{url}`: only http, https and mailto links are opened"
        )));
    }
    Ok(format!("https://{url}"))
}

/// `app.open_url`
pub struct OpenUrl;

#[async_trait]
impl Node for OpenUrl {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("app.open_url", "Open URL", NodeCategory::App)
            .description("Opens a web address in the default browser.")
            .icon("globe")
            .field(
                ConfigField::text("url", "URL")
                    .required()
                    .placeholder("https://example.com")
                    .description("http, https or mailto. `https://` is added when missing."),
            )
            .output_field("url", "string", "The address that was opened.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let url = normalize_url(ctx.str("url")?)?;
        open_target(ctx, &url).await?;
        ctx.info(format!("opened {url}"));
        Ok(NodeOutput::new(json!({ "url": url })))
    }
}

/// `app.open_file`
pub struct OpenFile;

#[async_trait]
impl Node for OpenFile {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("app.open_file", "Open file", NodeCategory::App)
            .description("Opens a file or folder with its default application.")
            .icon("external-link")
            .field(
                ConfigField::path("path", "File or folder", PathMode::Any)
                    .required()
                    .default("{{ input.path }}"),
            )
            .output_field("path", "string", "The item that was opened.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let path = PathBuf::from(ctx.str("path")?);
        // An absolute path cannot be mistaken for an option or a URL by the opener.
        let full = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
        if !full.exists() {
            return Err(NodeError::new(format!(
                "cannot open {}: it does not exist",
                path.display()
            )));
        }
        open_target(ctx, &text(&full)).await?;
        ctx.info(format!("opened {}", full.display()));
        Ok(NodeOutput::new(json!({ "path": text(&full) })))
    }
}

/// `app.run_command`
pub struct RunCommand;

#[async_trait]
impl Node for RunCommand {
    fn meta(&self) -> NodeMeta {
        output_fields(
            NodeMeta::new("app.run_command", "Run command", NodeCategory::App)
                .description("Runs a program, waits for it and captures its output and exit code.")
                .icon("terminal")
                .field(
                    ConfigField::text("program", "Program")
                        .required()
                        .placeholder("git")
                        .description("A full path, or the name of a program on your PATH. This is not a shell: use a Script step for pipes and redirects."),
                )
                .field(
                    ConfigField::list("args", "Arguments")
                        .placeholder("--version")
                        .description("One argument per item, passed exactly as written (no quoting needed)."),
                )
                .field(cwd_field())
                .field(env_field())
                .field(
                    ConfigField::multiline("stdin", "Standard input")
                        .description("Text sent to the program's standard input."),
                )
                .field(timeout_field(60))
                .field(fail_field())
                .field(max_output_field()),
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let wanted = ctx.str("program")?.to_owned();
        let program = find_program(&wanted).ok_or_else(|| {
            NodeError::new(format!(
                "cannot run {wanted}: the program was not found (is it installed and on your PATH?)"
            ))
        })?;
        let mut spec = apply_common(ctx, Spec::new(&program).args(string_list(ctx.get("args"))))?;
        spec.stdin = ctx
            .get("stdin")
            .as_str()
            .filter(|stdin| !stdin.is_empty())
            .map(|stdin| stdin.as_bytes().to_vec());
        let timeout = spec.timeout;
        ctx.debug(format!("running {}", program.display()));
        let output = process::run_for(ctx, spec).await?;
        process::finish(ctx, &wanted, &output, timeout, ctx.flag("fail_on_error"))
            .map(NodeOutput::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use das_core::testing::NodeTester;
    use std::time::Instant;
    use tempfile::tempdir;

    fn run(node: &dyn Node, config: Value) -> Result<Value, NodeError> {
        NodeTester::new()
            .config(config)
            .run(node)
            .map(|out| out.data)
    }

    /// A command line that runs `script` in the platform's shell, for tests only.
    fn shell(script: &str) -> Value {
        if cfg!(windows) {
            json!({ "program": "cmd", "args": ["/D", "/C", script] })
        } else {
            json!({ "program": "sh", "args": ["-c", script] })
        }
    }

    fn with(mut config: Value, extra: Value) -> Value {
        for (key, value) in extra.as_object().expect("object") {
            config[key] = value.clone();
        }
        config
    }

    #[test]
    fn run_command_captures_output_and_exit_code() {
        let out = run(&RunCommand, shell("echo hello")).expect("runs");
        assert_eq!(out["stdout"].as_str().expect("stdout").trim(), "hello");
        assert_eq!(out["result"], "hello");
        assert_eq!(out["exit_code"], 0);
        assert_eq!(out["success"], true);
        assert_eq!(out["stdout_truncated"], false);

        let err = run(&RunCommand, shell("echo oops 1>&2 & exit 3")).expect_err("fails");
        assert!(err.to_string().contains("exit code 3"), "{err}");
        assert!(err.to_string().contains("oops"), "{err}");

        let out = run(
            &RunCommand,
            with(
                shell("echo oops 1>&2 & exit 3"),
                json!({ "fail_on_error": false }),
            ),
        )
        .expect("continues");
        assert_eq!(out["exit_code"], 3);
        assert_eq!(out["success"], false);
        assert_eq!(out["stderr"].as_str().expect("stderr").trim(), "oops");
    }

    #[test]
    fn run_command_passes_arguments_verbatim_env_cwd_and_stdin() {
        let dir = tempdir().expect("temp dir");
        // Shell metacharacters in an argument must arrive as plain text, not be interpreted.
        let tricky = "a b & echo injected | $(whoami) \"q\" %PATH%";
        let out = if cfg!(windows) {
            let script = dir.path().join("args.ps1");
            std::fs::write(&script, "[Console]::Out.Write($args[0])").expect("write");
            let args = [
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &text(&script),
                tricky,
            ];
            run(
                &RunCommand,
                json!({ "program": "powershell", "args": args }),
            )
            .expect("runs")
        } else {
            let script = dir.path().join("args.sh");
            std::fs::write(&script, "printf '%s' \"$1\"\n").expect("write");
            run(
                &RunCommand,
                json!({ "program": "sh", "args": [text(&script), tricky] }),
            )
            .expect("runs")
        };
        assert_eq!(out["stdout"], tricky);

        let print_env = if cfg!(windows) {
            "echo %DAS_TEST_VALUE%"
        } else {
            "echo $DAS_TEST_VALUE"
        };
        let out = run(
            &RunCommand,
            with(
                shell(print_env),
                json!({ "env": { "DAS_TEST_VALUE": "from env" } }),
            ),
        )
        .expect("runs");
        assert_eq!(out["result"], "from env");

        let print_cwd = if cfg!(windows) { "cd" } else { "pwd" };
        let out = run(
            &RunCommand,
            with(shell(print_cwd), json!({ "cwd": text(dir.path()) })),
        )
        .expect("runs");
        let cwd = std::fs::canonicalize(out["result"].as_str().expect("cwd")).expect("canonical");
        assert_eq!(cwd, std::fs::canonicalize(dir.path()).expect("canonical"));

        let read_stdin = if cfg!(windows) {
            json!({ "program": "findstr", "args": ["x"] })
        } else {
            json!({ "program": "cat" })
        };
        let out = run(
            &RunCommand,
            with(read_stdin, json!({ "stdin": "x marks the spot\n" })),
        )
        .expect("runs");
        assert_eq!(out["result"], "x marks the spot");
    }

    #[test]
    fn run_command_bounds_its_output() {
        let noisy = if cfg!(windows) {
            shell("for /L %i in (1,1,400) do @echo 0123456789012345678901234567890123456789")
        } else {
            shell(
                "i=0; while [ $i -lt 400 ]; do echo 0123456789012345678901234567890123456789; i=$((i+1)); done",
            )
        };
        let out = run(&RunCommand, with(noisy, json!({ "max_output_kb": 1 }))).expect("runs");
        assert_eq!(out["stdout"].as_str().expect("stdout").len(), 1024);
        assert_eq!(out["stdout_truncated"], true);
        assert_eq!(out["exit_code"], 0, "the program still ran to the end");
    }

    #[test]
    fn run_command_reports_a_missing_program_and_bad_folder() {
        let err =
            run(&RunCommand, json!({ "program": "das-no-such-program-xyz" })).expect_err("fails");
        assert!(err.to_string().contains("was not found"), "{err}");
        let err = run(
            &RunCommand,
            with(shell("echo x"), json!({ "cwd": "/no/such/folder/xyz" })),
        )
        .expect_err("fails");
        assert!(err.to_string().contains("working folder"), "{err}");
    }

    /// A shell command that starts a grandchild, which would write `marker` after a few seconds,
    /// and then waits. The path travels in an environment variable to keep quoting out of it.
    fn tree(marker: &Path) -> Value {
        let mut config = if cfg!(windows) {
            let inner = "ping -n 4 127.0.0.1 >nul & echo late> %DAS_MARKER%";
            json!({ "program": "cmd", "args": ["/D", "/C", "cmd", "/D", "/C", inner] })
        } else {
            json!({ "program": "sh", "args": ["-c", "(sleep 3; echo late > \"$DAS_MARKER\") & wait"] })
        };
        config["env"] = json!({ "DAS_MARKER": text(marker) });
        config
    }

    #[test]
    fn a_timeout_kills_the_whole_process_tree() {
        let dir = tempdir().expect("temp dir");
        let marker = dir.path().join("late.txt");
        let started = Instant::now();
        let err = run(&RunCommand, with(tree(&marker), json!({ "timeout": 0.5 })))
            .expect_err("times out");
        assert!(err.to_string().contains("timed out after 0.5 s"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "returned promptly"
        );
        std::thread::sleep(Duration::from_secs(4));
        assert!(
            !marker.exists(),
            "the grandchild was killed before it could write"
        );
    }

    #[test]
    fn cancellation_kills_the_whole_process_tree() {
        let dir = tempdir().expect("temp dir");
        let marker = dir.path().join("late.txt");
        let mut tester = NodeTester::new().config(with(tree(&marker), json!({ "timeout": 30 })));
        let token = tester.cancel_token();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            token.cancel();
        });
        let started = Instant::now();
        assert_eq!(tester.run(&RunCommand), Err(NodeError::Cancelled));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "cancelled promptly"
        );
        canceller.join().expect("canceller");
        std::thread::sleep(Duration::from_secs(4));
        assert!(
            !marker.exists(),
            "the grandchild was killed before it could write"
        );
    }

    #[test]
    fn urls_are_checked_before_opening() {
        assert_eq!(
            normalize_url("example.com/a?b=1").expect("ok"),
            "https://example.com/a?b=1"
        );
        assert_eq!(
            normalize_url("localhost:8080/x").expect("ok"),
            "https://localhost:8080/x"
        );
        assert_eq!(
            normalize_url(" HTTP://Example.com ").expect("ok"),
            "HTTP://Example.com"
        );
        assert_eq!(normalize_url("mailto:a@b.c").expect("ok"), "mailto:a@b.c");
        for bad in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ms-settings:x",
            "two words",
            "-flag",
        ] {
            assert!(normalize_url(bad).is_err(), "{bad}");
        }
        let err = run(&OpenUrl, json!({ "url": "file:///etc/passwd" })).expect_err("fails");
        assert!(
            err.to_string().contains("only http, https and mailto"),
            "{err}"
        );
    }

    #[test]
    fn the_opener_gets_the_target_as_one_argument() {
        let target = "https://example.com/?q=a b&c=\"d\"";
        let (program, args) = opener(target);
        assert!(!program.as_os_str().is_empty());
        assert_eq!(args.last().expect("target"), target);
        assert!(args.len() <= 2);
    }

    #[test]
    fn open_file_fails_for_a_missing_file() {
        let err = run(&OpenFile, json!({ "path": "/no/such/file.xyz" })).expect_err("fails");
        assert!(err.to_string().contains("does not exist"), "{err}");
    }

    #[test]
    fn launch_starts_a_program_without_waiting() {
        let dir = tempdir().expect("temp dir");
        let marker = dir.path().join("launched.txt");
        let config = if cfg!(windows) {
            json!({ "path": "cmd", "args": ["/D", "/C", format!("ping -n 2 127.0.0.1 >nul & echo ok> {}", marker.display())] })
        } else {
            json!({ "path": "sh", "args": ["-c", format!("sleep 1; echo ok > '{}'", marker.display())] })
        };
        let started = Instant::now();
        let out = run(&LaunchApp, config).expect("launches");
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "does not wait for the program"
        );
        assert!(out["pid"].as_u64().is_some_and(|pid| pid > 0), "{out}");
        assert!(!marker.exists());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !marker.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            marker.exists(),
            "the program kept running after the node returned"
        );

        let err = run(&LaunchApp, json!({ "path": "das-no-such-program-xyz" })).expect_err("fails");
        assert!(err.to_string().contains("was not found"), "{err}");
    }
}
