//! Running external programs: argv only, bounded output capture, timeouts and process-tree kill.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use das_core::{ConfigField, NodeContext, NodeError, PathMode};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::common::TempFile;

/// Windows: do not flash a console window when a console program is started from the GUI app.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// What to run. Arguments are passed as an argv array; nothing goes through a shell.
pub(crate) struct Spec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub stdin: Option<Vec<u8>>,
    pub timeout: Option<Duration>,
    /// Bytes kept of stdout and of stderr; the rest is read and discarded.
    pub max_output: usize,
    /// Files to delete when the run ends, however it ends (script files).
    pub cleanup: Vec<TempFile>,
    /// Runs after the program exits with code 0, before `cleanup` (e.g. to move a partial output
    /// into place).
    pub on_success: Option<Box<dyn FnOnce() -> io::Result<()> + Send>>,
}

impl Spec {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            stdin: None,
            timeout: None,
            max_output: DEFAULT_MAX_OUTPUT,
            cleanup: Vec::new(),
            on_success: None,
        }
    }

    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }
}

pub(crate) const DEFAULT_MAX_OUTPUT: usize = 64 * 1024;

/// What a finished (or timed-out) process left behind.
#[derive(Debug, Clone, Default)]
pub(crate) struct Output {
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    /// `None` when the process was killed by a signal or by the timeout.
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
}

impl Output {
    pub fn success(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out
    }

    /// The node output shared by the command and script nodes.
    pub fn to_json(&self) -> Value {
        let trimmed = self.stdout.trim();
        let result = serde_json::from_str::<Value>(trimmed).unwrap_or_else(|_| json!(trimmed));
        json!({
            "stdout": self.stdout,
            "stderr": self.stderr,
            "exit_code": self.exit_code,
            "success": self.success(),
            "result": result,
            "stdout_truncated": self.stdout_truncated,
            "stderr_truncated": self.stderr_truncated,
            "duration_ms": self.duration_ms,
        })
    }

    /// The end of stderr (or stdout when stderr is empty), for error messages.
    pub fn tail(&self) -> String {
        let source = if self.stderr.trim().is_empty() {
            &self.stdout
        } else {
            &self.stderr
        };
        let source = source.trim();
        let mut start = source.len().saturating_sub(800);
        while !source.is_char_boundary(start) {
            start += 1;
        }
        source[start..].to_owned()
    }
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
}

/// Kills the process and everything it started, unless disarmed. Dropped when the node is
/// cancelled, so no child outlives its execution.
///
/// - Unix: the child leads its own process group (see [`run`]) and the group is signalled.
/// - Windows: the child is put in a job object that kills its processes when closed. Unlike
///   `taskkill /T`, which ends a tree leaf first, this gives a script no chance to run its next
///   line after the program it was waiting for has been killed. `taskkill` is the fallback.
struct TreeGuard {
    pid: Option<u32>,
    #[cfg(windows)]
    job: Option<win32job::Job>,
}

impl TreeGuard {
    fn new(child: &tokio::process::Child) -> Self {
        Self {
            pid: child.id(),
            #[cfg(windows)]
            job: child.raw_handle().and_then(|handle| {
                let mut limits = win32job::ExtendedLimitInfo::new();
                limits.limit_kill_on_job_close();
                let job = win32job::Job::create_with_limit_info(&limits).ok()?;
                job.assign_process(handle as isize).ok()?;
                Some(job)
            }),
        }
    }

    fn kill(&mut self) {
        let Some(pid) = self.pid.take() else { return };
        #[cfg(windows)]
        if self.job.take().is_some() {
            // Closing the job (the `take` above drops it) ended every process in it.
            return;
        }
        kill_tree(pid);
    }

    /// The program exited by itself: leave whatever it started in the background alone.
    fn disarm(&mut self) {
        self.pid = None;
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            let _ = job.set_extended_limit_info(&win32job::ExtendedLimitInfo::new());
        }
    }
}

impl Drop for TreeGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Kills `pid` and its descendants with the system's own tools.
pub(crate) fn kill_tree(pid: u32) {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let system = env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_default();
        let taskkill = system.join("System32").join("taskkill.exe");
        let mut command = std::process::Command::new(if taskkill.is_file() {
            taskkill
        } else {
            PathBuf::from("taskkill")
        });
        command.args(["/PID", &pid.to_string(), "/T", "/F"]);
        command.creation_flags(CREATE_NO_WINDOW);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let kill = Path::new("/bin/kill");
        let mut command = std::process::Command::new(if kill.is_file() {
            kill
        } else {
            Path::new("kill")
        });
        command.args(["-s", "KILL", "--", &format!("-{pid}")]);
        command
    };
    let _ = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

async fn drain(mut pipe: impl AsyncRead + Unpin, capture: Arc<Mutex<Capture>>, max: usize) {
    let mut buffer = vec![0u8; 8 * 1024];
    loop {
        let read = match pipe.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        let mut capture = capture
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let room = max.saturating_sub(capture.bytes.len());
        capture.bytes.extend_from_slice(&buffer[..read.min(room)]);
        capture.truncated |= read > room;
    }
}

fn take(capture: &Mutex<Capture>) -> (String, bool) {
    let capture = capture
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (
        String::from_utf8_lossy(&capture.bytes).into_owned(),
        capture.truncated,
    )
}

/// Runs a program to completion. Must be called on the IO runtime ([`crate::io::run`]).
///
/// On timeout the whole process tree is killed and the output so far is returned with
/// `timed_out` set. If the returned future is dropped (cancellation), the tree is killed too.
pub(crate) async fn run(spec: Spec) -> io::Result<Output> {
    let started = Instant::now();
    let _cleanup = spec.cleanup;
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &spec.cwd {
        command.current_dir(cwd);
    }
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    let mut child = command.spawn()?;
    let mut guard = TreeGuard::new(&child);

    if let (Some(mut stdin), Some(data)) = (child.stdin.take(), spec.stdin) {
        tokio::spawn(async move {
            // A program that does not read its input closes the pipe early; that is fine.
            let _ = stdin.write_all(&data).await;
            let _ = stdin.shutdown().await;
        });
    }
    let stdout = Arc::new(Mutex::new(Capture::default()));
    let stderr = Arc::new(Mutex::new(Capture::default()));
    let mut readers = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        readers.push(tokio::spawn(drain(pipe, stdout.clone(), spec.max_output)));
    }
    if let Some(pipe) = child.stderr.take() {
        readers.push(tokio::spawn(drain(pipe, stderr.clone(), spec.max_output)));
    }

    let (status, timed_out) = match spec.timeout {
        Some(limit) => match tokio::time::timeout(limit, child.wait()).await {
            Ok(status) => (Some(status?), false),
            Err(_) => (None, true),
        },
        None => (Some(child.wait().await?), false),
    };
    if timed_out {
        guard.kill();
        let _ = child.wait().await;
    } else {
        guard.disarm();
    }
    // The pipes close when the last process holding them exits. A background process the program
    // left behind may keep them open, so do not wait for that indefinitely.
    for reader in readers {
        let abort = reader.abort_handle();
        if tokio::time::timeout(Duration::from_secs(2), reader)
            .await
            .is_err()
        {
            abort.abort();
        }
    }

    if let (Some(finish), true) = (
        spec.on_success,
        status.is_some_and(|status| status.success()),
    ) {
        finish()
            .map_err(|err| io::Error::other(format!("the result could not be saved: {err}")))?;
    }

    let (stdout, stdout_truncated) = take(&stdout);
    let (stderr, stderr_truncated) = take(&stderr);
    Ok(Output {
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
        exit_code: status.and_then(|status| status.code()),
        timed_out,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

/// Runs `spec` for a node: on the IO runtime, cancellable, with spawn errors turned into
/// messages that name the program.
pub(crate) async fn run_for(ctx: &NodeContext<'_>, spec: Spec) -> Result<Output, NodeError> {
    let program = spec.program.clone();
    crate::io::run(ctx, run(spec)).await?.map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            NodeError::new(format!("{} was not found", program.display()))
        } else {
            NodeError::new(format!("cannot run {}: {err}", program.display()))
        }
    })
}

/// Turns a finished run into a node result: timeouts always fail, other failures only when the
/// user asked for that.
pub(crate) fn finish(
    ctx: &NodeContext<'_>,
    what: &str,
    output: &Output,
    timeout: Option<Duration>,
    fail_on_error: bool,
) -> Result<Value, NodeError> {
    if output.timed_out {
        let seconds = timeout.map_or(0.0, |limit| limit.as_secs_f64());
        return Err(NodeError::new(format!(
            "{what} timed out after {seconds} s and was stopped"
        )));
    }
    if output.stdout_truncated || output.stderr_truncated {
        ctx.warn("output was longer than the limit and has been cut");
    }
    let code = output.exit_code.map_or_else(
        || "no exit code".to_owned(),
        |code| format!("exit code {code}"),
    );
    if !output.success() {
        let tail = output.tail();
        if fail_on_error {
            return Err(NodeError::new(if tail.is_empty() {
                format!("{what} failed with {code}")
            } else {
                format!("{what} failed with {code}: {tail}")
            }));
        }
        ctx.warn(format!("{what} finished with {code}"));
    } else {
        ctx.info(format!("{what} finished in {} ms", output.duration_ms));
    }
    Ok(output.to_json())
}

// --- finding programs ---------------------------------------------------------------------------

/// Finds an executable the way a shell would: a path is used as is, a bare name is looked up on
/// `PATH` (with `PATHEXT` on Windows).
pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    let direct = Path::new(name);
    let extensions: Vec<String> = if cfg!(windows) {
        env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned())
            .split(';')
            .filter(|ext| !ext.is_empty())
            .map(str::to_owned)
            .collect()
    } else {
        Vec::new()
    };
    let candidates = |base: &Path| -> Option<PathBuf> {
        if base.is_file() {
            return Some(base.to_owned());
        }
        extensions.iter().find_map(|ext| {
            let mut with_ext = base.as_os_str().to_owned();
            with_ext.push(ext);
            let candidate = PathBuf::from(with_ext);
            candidate.is_file().then_some(candidate)
        })
    };
    if direct.components().count() > 1 || direct.is_absolute() {
        return candidates(direct);
    }
    env::split_paths(&env::var_os("PATH")?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .find_map(|dir| candidates(&dir.join(name)))
}

// --- config shared by the command and script nodes ----------------------------------------------

pub(crate) fn cwd_field() -> ConfigField {
    ConfigField::path("cwd", "Working folder", PathMode::Directory)
        .description("Folder the program starts in. Empty uses the app's current folder.")
}

pub(crate) fn env_field() -> ConfigField {
    ConfigField::key_value("env", "Environment variables")
        .description("Added to the environment the program inherits.")
}

pub(crate) fn timeout_field(default_seconds: u32) -> ConfigField {
    ConfigField::number("timeout", "Timeout (seconds)")
        .default(default_seconds)
        .range(Some(0.0), Some(86_400.0))
        .description(
            "The program and everything it started is stopped after this long. 0 means no limit.",
        )
}

pub(crate) fn fail_field() -> ConfigField {
    ConfigField::boolean("fail_on_error", "Fail on a non-zero exit code")
        .default(true)
        .description("Turn off to continue and inspect `exit_code` yourself.")
}

pub(crate) fn max_output_field() -> ConfigField {
    ConfigField::number("max_output_kb", "Output limit (KB)")
        .default(64)
        .integer()
        .range(Some(1.0), Some(4096.0))
        .description("Standard output and error are each cut at this size.")
}

/// Documents the output of [`Output::to_json`].
pub(crate) fn output_fields(meta: das_core::NodeMeta) -> das_core::NodeMeta {
    meta.output_field(
        "stdout",
        "string",
        "Standard output (cut at the output limit).",
    )
    .output_field(
        "stderr",
        "string",
        "Standard error (cut at the output limit).",
    )
    .output_field(
        "exit_code",
        "number",
        "Exit code; null if the program was killed.",
    )
    .output_field("success", "boolean", "True when the exit code is 0.")
    .output_field(
        "result",
        "any",
        "Standard output parsed as JSON when it is JSON, otherwise the trimmed text.",
    )
    .output_field(
        "stdout_truncated",
        "boolean",
        "True when standard output was cut.",
    )
    .output_field(
        "stderr_truncated",
        "boolean",
        "True when standard error was cut.",
    )
    .output_field("duration_ms", "number", "How long the program ran.")
}

/// Reads `cwd`, `env`, `timeout` and `max_output_kb` from the config into `spec`.
pub(crate) fn apply_common(ctx: &NodeContext<'_>, mut spec: Spec) -> Result<Spec, NodeError> {
    if let Some(cwd) = ctx.get("cwd").as_str().filter(|cwd| !cwd.is_empty()) {
        let cwd = PathBuf::from(cwd);
        if !cwd.is_dir() {
            return Err(NodeError::new(format!(
                "working folder {} does not exist",
                cwd.display()
            )));
        }
        spec.cwd = Some(cwd);
    }
    if let Some(env) = ctx.get("env").as_object() {
        let env: BTreeMap<&String, &Value> = env.iter().collect();
        for (key, value) in env {
            if key.is_empty() || key.contains(['=', '\0']) {
                return Err(NodeError::new(format!(
                    "`{key}` is not a valid environment variable name"
                )));
            }
            spec.env
                .push((key.clone(), value.as_str().unwrap_or_default().to_owned()));
        }
    }
    let seconds = ctx.get("timeout").as_f64().unwrap_or(0.0);
    spec.timeout = (seconds > 0.0).then(|| Duration::from_secs_f64(seconds));
    let kilobytes = ctx
        .get("max_output_kb")
        .as_u64()
        .unwrap_or(64)
        .clamp(1, 4096);
    spec.max_output = usize::try_from(kilobytes).unwrap_or(64) * 1024;
    Ok(spec)
}
