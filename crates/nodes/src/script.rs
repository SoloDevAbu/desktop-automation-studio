//! Script nodes: shell, PowerShell and Python, run with the interpreters installed on the system.
//!
//! The script text is written to a private temporary file and the interpreter is started with
//! that file as an argument. Input data reaches the script on standard input and in the
//! `DAS_INPUT` environment variable — never by being pasted into the script.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use das_core::{
    ConfigField, Node, NodeCategory, NodeContext, NodeError, NodeMeta, NodeOutput, PathMode,
    async_trait,
};
use serde_json::Value;

use crate::common::{TempFile, blocking, fail};
use crate::process::{
    self, Spec, apply_common, cwd_field, env_field, fail_field, find_program, max_output_field,
    output_fields, timeout_field,
};

/// Larger inputs are only passed on standard input: environment blocks are limited (32 KiB per
/// variable on Windows).
const MAX_ENV_INPUT: usize = 16 * 1024;

fn shared_fields(meta: NodeMeta, language: &str, placeholder: &str) -> NodeMeta {
    output_fields(
        meta.field(
            ConfigField::code("script", "Script", language)
                .required()
                .placeholder(placeholder),
        )
        .field(
            ConfigField::json("input", "Input data")
                .default("{{ input }}")
                .description(
                    "Sent to the script on standard input and in the DAS_INPUT environment \
                     variable (as JSON, or as plain text for a text value).",
                ),
        )
        .field(
            ConfigField::list("args", "Arguments")
                .description("Passed to the script as command-line arguments, one per item."),
        )
        .field(cwd_field())
        .field(env_field())
        .field(timeout_field(60))
        .field(fail_field())
        .field(max_output_field()),
    )
}

/// An interpreter and the arguments that go before the script file.
struct Interpreter {
    /// `None` runs the script file itself (Windows batch files).
    program: Option<PathBuf>,
    args: Vec<&'static str>,
    /// Extension the script file needs.
    extension: &'static str,
    /// Text put in front of the script (encoding setup).
    prelude: &'static str,
    /// Whether the file starts with a UTF-8 byte order mark.
    bom: bool,
}

fn missing(what: &str, hint: &str) -> NodeError {
    NodeError::new(format!("{what} was not found — {hint}"))
}

/// A configured interpreter path, checked.
fn configured(ctx: &NodeContext<'_>, what: &str) -> Result<Option<PathBuf>, NodeError> {
    match ctx
        .get("interpreter")
        .as_str()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        None => Ok(None),
        Some(path) => find_program(path).map(Some).ok_or_else(|| {
            NodeError::new(format!(
                "{what} was not found at {path} — check the interpreter path in this step"
            ))
        }),
    }
}

fn interpreter_field(label: &str) -> ConfigField {
    ConfigField::path("interpreter", label, PathMode::File)
        .description("Leave empty to find it on your PATH.")
}

/// Writes the script to a private temp file that is deleted when the returned guard drops.
fn write_script(interpreter: &Interpreter, script: &str, id: &str) -> Result<TempFile, NodeError> {
    let path = std::env::temp_dir().join(format!(
        "das-script-{id}-{}.{}",
        das_core::new_id(),
        interpreter.extension
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        // Scripts can contain secrets: readable by the owner only.
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = TempFile::new(path);
    let newline = if interpreter.extension == "cmd" {
        "\r\n"
    } else {
        "\n"
    };
    let mut text = String::with_capacity(script.len() + interpreter.prelude.len() + 8);
    if interpreter.bom {
        text.push('\u{feff}');
    }
    text.push_str(interpreter.prelude);
    if interpreter.extension == "cmd" {
        // cmd needs CRLF line ends, or labels and multi-line blocks misbehave.
        text.push_str(&script.replace("\r\n", "\n").replace('\n', newline));
    } else {
        text.push_str(script);
    }
    text.push_str(newline);
    options
        .open(file.path())
        .and_then(|mut out| out.write_all(text.as_bytes()))
        .map_err(|err| fail("write the script file", file.path(), err))?;
    Ok(file)
}

async fn run_script(
    ctx: &mut NodeContext<'_>,
    what: &str,
    interpreter: Interpreter,
) -> Result<NodeOutput, NodeError> {
    let script = ctx.str("script")?.to_owned();
    let id = format!("{}-{}", ctx.execution_id(), ctx.node_id())
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(48)
        .collect::<String>();
    let input = match ctx.get("input") {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };

    let (program, leading) = (interpreter.program.clone(), interpreter.args.clone());
    let file = blocking(ctx, move |_| write_script(&interpreter, &script, &id)).await?;
    let mut spec = match program {
        Some(program) => Spec::new(program).args(leading).arg(file.path()),
        None => Spec::new(file.path()),
    };
    spec.cleanup.push(file);
    for arg in ctx.get("args").as_array().into_iter().flatten() {
        spec = spec.arg(arg.as_str().unwrap_or_default());
    }
    spec.env.extend([
        ("DAS_WORKFLOW_ID".to_owned(), ctx.workflow_id().to_owned()),
        ("DAS_EXECUTION_ID".to_owned(), ctx.execution_id().to_owned()),
        ("DAS_NODE_ID".to_owned(), ctx.node_id().to_owned()),
        // Scripts print UTF-8 so non-ASCII output survives the pipe.
        ("PYTHONIOENCODING".to_owned(), "utf-8".to_owned()),
    ]);
    if input.len() <= MAX_ENV_INPUT {
        spec.env.push(("DAS_INPUT".to_owned(), input.clone()));
    } else {
        ctx.debug("the input is too large for DAS_INPUT; read it from standard input");
    }
    spec.stdin = Some(input.into_bytes());
    // User variables are applied last so they can override the ones above.
    let spec = apply_common(ctx, spec)?;
    let timeout: Option<Duration> = spec.timeout;

    ctx.debug(format!(
        "running the script with {}",
        spec.program.display()
    ));
    let output = process::run_for(ctx, spec).await?;
    process::finish(ctx, what, &output, timeout, ctx.flag("fail_on_error")).map(NodeOutput::new)
}

/// `script.shell`
pub struct ShellScript;

#[async_trait]
impl Node for ShellScript {
    fn meta(&self) -> NodeMeta {
        shared_fields(
            NodeMeta::new("script.shell", "Shell script", NodeCategory::Script)
                .description("Runs a shell script: sh or bash on macOS and Linux, cmd on Windows.")
                .icon("square-terminal")
                .field(
                    ConfigField::select(
                        "shell",
                        "Shell",
                        &[
                            ("auto", "Default (cmd on Windows, sh elsewhere)"),
                            ("sh", "sh"),
                            ("bash", "bash"),
                            ("cmd", "cmd (Windows)"),
                        ],
                    )
                    .default("auto"),
                ),
            "shell",
            "echo \"Hello from the shell\"",
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let shell = match ctx.get("shell").as_str() {
            Some(shell @ ("sh" | "bash" | "cmd")) => shell,
            _ if cfg!(windows) => "cmd",
            _ => "sh",
        };
        let interpreter = if shell == "cmd" {
            if !cfg!(windows) {
                return Err(NodeError::new(
                    "cmd is only available on Windows; choose sh or bash",
                ));
            }
            // The batch file is started directly: the standard library then builds the
            // `cmd /d /c` command line itself and refuses arguments it cannot escape safely,
            // so an argument can never be interpreted as a command.
            Interpreter {
                program: None,
                args: Vec::new(),
                extension: "cmd",
                prelude: "@echo off\r\nchcp 65001 >nul\r\n",
                bom: false,
            }
        } else {
            let program = find_program(shell)
                .ok_or_else(|| missing(shell, "install it or choose another shell in this step"))?;
            Interpreter {
                program: Some(program),
                args: Vec::new(),
                extension: "sh",
                prelude: "",
                bom: false,
            }
        };
        run_script(ctx, "the shell script", interpreter).await
    }
}

/// `script.powershell`
pub struct PowerShellScript;

#[async_trait]
impl Node for PowerShellScript {
    fn meta(&self) -> NodeMeta {
        shared_fields(
            NodeMeta::new(
                "script.powershell",
                "PowerShell script",
                NodeCategory::Script,
            )
            .description("Runs a PowerShell script with PowerShell 7 (pwsh) or Windows PowerShell.")
            .icon("terminal")
            .field(
                ConfigField::select(
                    "edition",
                    "PowerShell",
                    &[
                        ("auto", "Newest installed"),
                        ("pwsh", "PowerShell 7+ (pwsh)"),
                        ("powershell", "Windows PowerShell 5.1"),
                    ],
                )
                .default("auto"),
            )
            .field(interpreter_field("PowerShell path")),
            "powershell",
            "Write-Output \"Hello from PowerShell\"",
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let hint = "install PowerShell (https://aka.ms/powershell) or set the PowerShell path in this step";
        let program = match configured(ctx, "PowerShell")? {
            Some(program) => program,
            None => match ctx.get("edition").as_str() {
                Some("pwsh") => {
                    find_program("pwsh").ok_or_else(|| missing("PowerShell 7 (pwsh)", hint))?
                }
                Some("powershell") => find_program("powershell").ok_or_else(|| {
                    missing("Windows PowerShell", "it is only available on Windows")
                })?,
                _ => find_program("pwsh")
                    .or_else(|| find_program("powershell"))
                    .ok_or_else(|| missing("PowerShell", hint))?,
            },
        };
        let interpreter = Interpreter {
            program: Some(program),
            // The execution policy is relaxed for this one process only, and a policy set by an
            // administrator through Group Policy still wins.
            args: vec![
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ],
            extension: "ps1",
            // Nothing may come before a script's `param(...)` block, so no encoding setup is
            // injected: output is read as UTF-8, which is what PowerShell 7 writes.
            prelude: "",
            // Windows PowerShell reads a file without a byte order mark as ANSI.
            bom: true,
        };
        run_script(ctx, "the PowerShell script", interpreter).await
    }
}

/// `script.python`
pub struct PythonScript;

const PYTHON_HINT: &str = "install Python 3 (https://www.python.org/downloads/) and make sure it is on your PATH, or set the Python path in this step";

/// Checks that `program` really is Python by asking for its version. On Windows `python.exe`
/// may be the Microsoft Store placeholder, which exists but only prints an install hint.
fn is_python(program: &Path) -> bool {
    let mut command = std::process::Command::new(program);
    command.arg("--version").stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.output().is_ok_and(|output| {
        output.status.success()
            && (output.stdout.starts_with(b"Python ") || output.stderr.starts_with(b"Python "))
    })
}

/// Finds a working Python 3: `python3`, `python`, then the `py` launcher.
pub(crate) fn find_python() -> Option<PathBuf> {
    // Remember the interpreter so the version check runs once, not on every step.
    static FOUND: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut found = FOUND
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(program) = found.as_ref().filter(|program| program.is_file()) {
        return Some(program.clone());
    }
    let candidates: &[&str] = if cfg!(windows) {
        &["python", "python3", "py"]
    } else {
        &["python3", "python"]
    };
    *found = candidates
        .iter()
        .filter_map(|name| find_program(name))
        .find(|program| is_python(program));
    found.clone()
}

#[async_trait]
impl Node for PythonScript {
    fn meta(&self) -> NodeMeta {
        shared_fields(
            NodeMeta::new("script.python", "Python script", NodeCategory::Script)
                .description("Runs a Python script with the Python 3 installed on this computer.")
                .icon("file-code")
                .field(interpreter_field("Python path")),
            "python",
            "import json, sys\ndata = json.load(sys.stdin)\nprint(json.dumps({\"count\": len(data)}))",
        )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let program = match configured(ctx, "Python")? {
            Some(program) => program,
            None => blocking(ctx, |_| Ok(find_python()))
                .await?
                .ok_or_else(|| missing("Python", PYTHON_HINT))?,
        };
        let interpreter = Interpreter {
            program: Some(program),
            // -u: unbuffered, so output written before a timeout is not lost.
            args: vec!["-u"],
            extension: "py",
            prelude: "",
            bom: false,
        };
        run_script(ctx, "the Python script", interpreter).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use das_core::testing::NodeTester;
    use serde_json::json;
    use std::time::Instant;
    use tempfile::tempdir;

    fn run(node: &dyn Node, config: Value) -> Result<Value, NodeError> {
        NodeTester::new()
            .config(config)
            .run(node)
            .map(|out| out.data)
    }

    /// A script line that prints the path of the script file itself.
    fn print_own_path() -> &'static str {
        if cfg!(windows) {
            "echo %~f0"
        } else {
            "echo \"$0\""
        }
    }

    #[test]
    fn shell_script_runs_with_input_arguments_and_environment() {
        let script = if cfg!(windows) {
            "echo arg=%1\r\necho env=%GREETING%\r\necho input=%DAS_INPUT%\r\necho node=%DAS_NODE_ID%"
        } else {
            "echo \"arg=$1\"\necho \"env=$GREETING\"\necho \"input=$DAS_INPUT\"\necho \"node=$DAS_NODE_ID\""
        };
        let out = NodeTester::new()
            .config(
                json!({ "script": script, "args": ["first"], "env": { "GREETING": "hi there" } }),
            )
            .input(json!("plain text"))
            .run(&ShellScript)
            .expect("runs")
            .data;
        let lines: Vec<&str> = out["stdout"]
            .as_str()
            .expect("stdout")
            .lines()
            .map(str::trim_end)
            .collect();
        assert_eq!(
            lines,
            ["arg=first", "env=hi there", "input=plain text", "node=node"]
        );
        assert_eq!(out["exit_code"], 0);
        assert_eq!(out["success"], true);
    }

    #[test]
    fn shell_script_reads_stdin_and_reports_failures() {
        let read_stdin = if cfg!(windows) { "findstr name" } else { "cat" };
        let out = NodeTester::new()
            .config(json!({ "script": read_stdin }))
            .input(json!({ "name": "das" }))
            .run(&ShellScript)
            .expect("runs")
            .data;
        assert_eq!(
            out["result"],
            json!({ "name": "das" }),
            "JSON output is parsed"
        );

        let failing = if cfg!(windows) {
            "echo broken 1>&2\r\nexit /b 7"
        } else {
            "echo broken >&2\nexit 7"
        };
        let err = run(&ShellScript, json!({ "script": failing })).expect_err("fails");
        assert!(
            err.to_string()
                .contains("the shell script failed with exit code 7"),
            "{err}"
        );
        assert!(err.to_string().contains("broken"), "{err}");

        let out = run(
            &ShellScript,
            json!({ "script": failing, "fail_on_error": false }),
        )
        .expect("continues");
        assert_eq!(out["exit_code"], 7);
        assert_eq!(out["stderr"].as_str().expect("stderr").trim(), "broken");

        let out = run(&ShellScript, json!({ "script": print_own_path() })).expect("runs");
        let file = PathBuf::from(out["result"].as_str().expect("path"));
        assert!(file.is_absolute(), "{}", file.display());
        assert!(!file.exists(), "the script file is removed after the run");
    }

    #[test]
    fn a_script_that_runs_too_long_is_stopped_with_its_children() {
        let dir = tempdir().expect("temp dir");
        let marker = dir.path().join("late.txt");
        let own_path = dir.path().join("self.txt");
        let script = if cfg!(windows) {
            "echo %~f0> %SELF%\r\nping -n 4 127.0.0.1 >nul\r\necho late> %MARKER%"
        } else {
            "echo \"$0\" > \"$SELF\"\nsleep 3\necho late > \"$MARKER\""
        };
        let started = Instant::now();
        let err = run(
            &ShellScript,
            json!({
                "script": script,
                "timeout": 0.7,
                "env": { "MARKER": marker.to_string_lossy(), "SELF": own_path.to_string_lossy() },
            }),
        )
        .expect_err("times out");
        assert!(
            err.to_string()
                .contains("the shell script timed out after 0.7 s"),
            "{err}"
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        std::thread::sleep(Duration::from_secs(4));
        assert!(!marker.exists(), "the script's child process was killed");
        let file = fs::read_to_string(&own_path).expect("the script started");
        assert!(
            !Path::new(file.trim()).exists(),
            "the script file is removed after a timeout"
        );
    }

    #[test]
    fn cancelling_stops_a_running_script() {
        let dir = tempdir().expect("temp dir");
        let marker = dir.path().join("late.txt");
        let script = if cfg!(windows) {
            "ping -n 4 127.0.0.1 >nul\r\necho late> %MARKER%"
        } else {
            "sleep 3\necho late > \"$MARKER\""
        };
        let mut tester = NodeTester::new()
            .config(json!({ "script": script, "env": { "MARKER": marker.to_string_lossy() } }));
        let token = tester.cancel_token();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            token.cancel();
        });
        let started = Instant::now();
        assert_eq!(tester.run(&ShellScript), Err(NodeError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(3));
        canceller.join().expect("canceller");
        std::thread::sleep(Duration::from_secs(4));
        assert!(!marker.exists(), "the script was killed");
    }

    #[test]
    fn a_missing_shell_or_interpreter_is_reported_clearly() {
        if cfg!(windows) {
            if find_program("bash").is_none() {
                let err = run(&ShellScript, json!({ "script": "echo x", "shell": "bash" }))
                    .expect_err("fails");
                assert!(err.to_string().starts_with("bash was not found"), "{err}");
            }
        } else {
            let err = run(&ShellScript, json!({ "script": "echo x", "shell": "cmd" }))
                .expect_err("fails");
            assert!(
                err.to_string().contains("only available on Windows"),
                "{err}"
            );
        }
        let err = run(
            &PythonScript,
            json!({ "script": "print(1)", "interpreter": "/no/such/python" }),
        )
        .expect_err("fails");
        assert!(
            err.to_string()
                .starts_with("Python was not found at /no/such/python"),
            "{err}"
        );
        let err = run(
            &PowerShellScript,
            json!({ "script": "1", "interpreter": "/no/such/pwsh" }),
        )
        .expect_err("fails");
        assert!(
            err.to_string().starts_with("PowerShell was not found at"),
            "{err}"
        );
        assert!(
            missing("Python", PYTHON_HINT)
                .to_string()
                .starts_with("Python was not found — install Python 3")
        );
    }

    #[test]
    fn powershell_script_runs_when_powershell_is_installed() {
        if find_program("pwsh")
            .or_else(|| find_program("powershell"))
            .is_none()
        {
            eprintln!("skipped: PowerShell is not installed");
            return;
        }
        let script = "param($Name)\n$data = [Console]::In.ReadToEnd() | ConvertFrom-Json\n\
                      Write-Output \"name=$Name total=$($data.a + $data.b) env=$env:DAS_NODE_ID\"";
        let out = NodeTester::new()
            .config(json!({ "script": script, "args": ["das"] }))
            .input(json!({ "a": 2, "b": 40 }))
            .run(&PowerShellScript)
            .expect("runs")
            .data;
        assert_eq!(out["result"], "name=das total=42 env=node");
        assert_eq!(out["exit_code"], 0);

        let err = run(
            &PowerShellScript,
            json!({ "script": "Write-Error 'bad thing'; exit 5" }),
        )
        .expect_err("fails");
        assert!(err.to_string().contains("exit code 5"), "{err}");
        assert!(err.to_string().contains("bad thing"), "{err}");
    }

    #[test]
    fn python_script_runs_when_python_is_installed() {
        if find_python().is_none() {
            eprintln!("skipped: Python is not installed");
            let err = run(&PythonScript, json!({ "script": "print(1)" })).expect_err("fails");
            assert!(
                err.to_string()
                    .starts_with("Python was not found — install Python 3"),
                "{err}"
            );
            return;
        }
        let script = "import json, os, sys\ndata = json.load(sys.stdin)\n\
                      print(json.dumps({'sum': data['a'] + data['b'], 'arg': sys.argv[1], 'env': json.loads(os.environ['DAS_INPUT'])['a'], 'text': 'ü'}))";
        let out = NodeTester::new()
            .config(json!({ "script": script, "args": ["x y"] }))
            .input(json!({ "a": 2, "b": 40 }))
            .run(&PythonScript)
            .expect("runs")
            .data;
        assert_eq!(
            out["result"],
            json!({ "sum": 42, "arg": "x y", "env": 2, "text": "ü" })
        );

        let err = run(
            &PythonScript,
            json!({ "script": "raise SystemExit('nope')" }),
        )
        .expect_err("fails");
        assert!(
            err.to_string()
                .contains("the Python script failed with exit code 1"),
            "{err}"
        );
        assert!(err.to_string().contains("nope"), "{err}");
    }

    #[test]
    fn large_inputs_go_to_stdin_only() {
        let big = "x".repeat(MAX_ENV_INPUT + 1);
        let script = if cfg!(windows) {
            "if defined DAS_INPUT (echo has-env) else (echo no-env)"
        } else {
            "if [ -n \"${DAS_INPUT+set}\" ]; then echo has-env; else echo no-env; fi; wc -c"
        };
        let out = NodeTester::new()
            .config(json!({ "script": script }))
            .input(json!(big))
            .run(&ShellScript)
            .expect("runs")
            .data;
        let stdout = out["stdout"].as_str().expect("stdout");
        assert!(stdout.starts_with("no-env"), "{stdout}");
        if !cfg!(windows) {
            assert!(
                stdout.contains(&(MAX_ENV_INPUT + 1).to_string()),
                "{stdout}"
            );
        }
    }
}
