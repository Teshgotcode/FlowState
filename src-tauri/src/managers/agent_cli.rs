//! Bring your own agent: the meeting note written by the Claude Code or Codex
//! CLI the user already has installed and logged in, instead of an API key.
//!
//! Four things make a GUI app's call to a terminal tool work:
//!
//! * A GUI app does not inherit the shell's PATH, so the binary is looked up
//!   in the usual install locations first and through a login shell's
//!   `command -v` second ([`discover`]), and the child runs with a PATH that
//!   holds the login shell's entries (a `#!/usr/bin/env node` script such as
//!   Homebrew's `codex` needs the user's `node`, not whatever `/usr/bin` has).
//! * The run is headless and tool-free: `claude -p` with no tools, safe mode
//!   (no CLAUDE.md, hooks, plugins or MCP servers) and JSON output; `codex
//!   exec` in a read-only sandbox without the user's config. Both run in an
//!   empty temporary directory, so no project instructions are loaded.
//! * The transcript goes over stdin, never on the command line, so it never
//!   shows in a process list.
//! * stderr can echo the prompt (Codex prints the whole user turn), so what
//!   reaches the log is [`redact_stderr`]'s output: no line of the input
//!   survives it.

use log::{info, warn};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// How long one note call may run. A whole 90-minute meeting in one call
/// takes a large model a few minutes; past this something is stuck.
pub const NOTE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// How long the status check (`claude auth status`, `codex login status`)
/// may take before the CLI counts as not answering.
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);

/// How long the login shell may take to answer `command -v` or print PATH.
const SHELL_TIMEOUT: Duration = Duration::from_secs(4);

/// The two agent CLIs a note can be written with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum AgentCli {
    ClaudeCode,
    Codex,
}

impl AgentCli {
    /// The executable's name on PATH.
    pub fn binary_name(self) -> &'static str {
        match self {
            AgentCli::ClaudeCode => "claude",
            AgentCli::Codex => "codex",
        }
    }
}

/* ---------- discovery ---------------------------------------------------- */

/// What discovery may ask of the machine, so tests can fake it.
pub trait DiscoveryEnv {
    fn home(&self) -> Option<PathBuf>;
    fn is_executable(&self, path: &Path) -> bool;
    /// `npm config get prefix`, when npm answers.
    fn npm_prefix(&self) -> Option<PathBuf>;
    /// The login shell's `command -v <name>`, when it answers in time.
    fn login_shell_lookup(&self, name: &str) -> Option<PathBuf>;
}

/// The directories a CLI is looked for in, in order: the installers' own
/// homes first, then Homebrew and the classic prefix, then npm's global bin.
pub fn candidate_dirs(
    cli: AgentCli,
    home: Option<&Path>,
    npm_prefix: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home {
        dirs.push(home.join(".local/bin"));
        if cli == AgentCli::ClaudeCode {
            dirs.push(home.join(".claude/local"));
        }
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    if let Some(prefix) = npm_prefix {
        dirs.push(prefix.join("bin"));
    }
    if let Some(home) = home {
        dirs.push(home.join(".npm-global/bin"));
        dirs.push(home.join(".bun/bin"));
        dirs.push(home.join(".volta/bin"));
    }
    dirs
}

/// Find the CLI: the first executable in [`candidate_dirs`], else whatever
/// the login shell resolves. `None` means it is not installed (or not where
/// any installer puts it).
pub fn discover(cli: AgentCli, env: &dyn DiscoveryEnv) -> Option<PathBuf> {
    let home = env.home();
    let name = cli.binary_name();
    // npm is only asked when the fixed locations had nothing: it is slow.
    for dir in candidate_dirs(cli, home.as_deref(), None) {
        let path = dir.join(name);
        if env.is_executable(&path) {
            return Some(path);
        }
    }
    if let Some(prefix) = env.npm_prefix() {
        let path = prefix.join("bin").join(name);
        if env.is_executable(&path) {
            return Some(path);
        }
    }
    env.login_shell_lookup(name)
        .filter(|path| path.is_absolute() && env.is_executable(path))
}

/// The real machine.
pub struct SystemDiscovery;

impl DiscoveryEnv for SystemDiscovery {
    fn home(&self) -> Option<PathBuf> {
        std::env::var_os("HOME").map(PathBuf::from)
    }

    fn is_executable(&self, path: &Path) -> bool {
        is_executable_file(path)
    }

    fn npm_prefix(&self) -> Option<PathBuf> {
        let output = run_quick(
            Command::new("npm")
                .args(["config", "get", "prefix"])
                .env("PATH", child_path(None)),
            SHELL_TIMEOUT,
        )?;
        let prefix = output.trim();
        (!prefix.is_empty() && Path::new(prefix).is_absolute()).then(|| PathBuf::from(prefix))
    }

    fn login_shell_lookup(&self, name: &str) -> Option<PathBuf> {
        let shell = login_shell();
        // `name` is one of two constants, never user input.
        let output = run_quick(
            Command::new(shell).args(["-lc", &format!("command -v {name}")]),
            SHELL_TIMEOUT,
        )?;
        let line = output.lines().last()?.trim().to_string();
        (!line.is_empty()).then(|| PathBuf::from(line))
    }
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn login_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| shell.starts_with('/'))
        .unwrap_or_else(|| "/bin/zsh".to_string())
}

/// Run a short command and return its stdout, or `None` when it failed or
/// did not finish within `timeout` (it is killed then).
fn run_quick(command: &mut Command, timeout: Duration) -> Option<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return status.success().then_some(out);
            }
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// The login shell's PATH, read once per process.
fn login_shell_path() -> Option<&'static str> {
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    PATH.get_or_init(|| {
        run_quick(
            Command::new(login_shell()).args(["-lc", "printf '%s' \"$PATH\""]),
            SHELL_TIMEOUT,
        )
        .map(|path| path.lines().last().unwrap_or("").trim().to_string())
        .filter(|path| !path.is_empty())
    })
    .as_deref()
}

/// The PATH a CLI child runs with: the CLI's own directory, the login
/// shell's PATH, every candidate directory, then the app's own PATH, with
/// duplicates dropped. A Node-based CLI then finds the same `node` it finds
/// in the user's terminal.
pub fn child_path(cli_path: Option<&Path>) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    build_child_path(
        cli_path,
        login_shell_path(),
        &candidate_dirs(AgentCli::ClaudeCode, home.as_deref(), None),
        std::env::var("PATH").ok().as_deref(),
    )
}

pub fn build_child_path(
    cli_path: Option<&Path>,
    login_path: Option<&str>,
    candidates: &[PathBuf],
    own_path: Option<&str>,
) -> String {
    let mut entries: Vec<String> = Vec::new();
    let mut push = |entry: String| {
        if !entry.is_empty() && !entries.contains(&entry) {
            entries.push(entry);
        }
    };
    if let Some(dir) = cli_path.and_then(Path::parent) {
        push(dir.to_string_lossy().to_string());
    }
    for entry in login_path.unwrap_or("").split(':') {
        push(entry.to_string());
    }
    for dir in candidates {
        push(dir.to_string_lossy().to_string());
    }
    for entry in own_path
        .unwrap_or("/usr/bin:/bin:/usr/sbin:/sbin")
        .split(':')
    {
        push(entry.to_string());
    }
    entries.join(":")
}

/* ---------- the invocation ----------------------------------------------- */

/// One headless call: the program, its arguments, where it runs, and what
/// it reads on stdin. `answer_file` is where Codex writes its last message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub path_env: String,
    pub answer_file: Option<PathBuf>,
}

/// The arguments for one note call. `work_dir` is the empty directory the
/// call runs in; Codex reads the schema from and writes the answer to it.
/// `model` empty means the CLI's own default.
pub fn build_args(
    cli: AgentCli,
    system_prompt: &str,
    schema: Option<&serde_json::Value>,
    model: &str,
    work_dir: &Path,
) -> (Vec<String>, Option<PathBuf>, Option<PathBuf>) {
    let model = model.trim();
    match cli {
        AgentCli::ClaudeCode => {
            let mut args: Vec<String> = [
                "-p",
                "--output-format",
                "json",
                // No tools at all: the model reads the prompt and answers.
                "--tools",
                "",
                // No CLAUDE.md, skills, plugins, hooks or MCP servers.
                "--safe-mode",
                "--strict-mcp-config",
                "--disable-slash-commands",
                "--no-session-persistence",
                "--permission-prompts",
                "none",
                "--system-prompt",
            ]
            .iter()
            .map(|arg| arg.to_string())
            .collect();
            args.push(system_prompt.to_string());
            if let Some(schema) = schema {
                args.push("--json-schema".to_string());
                args.push(schema.to_string());
            }
            if !model.is_empty() {
                args.push("--model".to_string());
                args.push(model.to_string());
            }
            (args, None, None)
        }
        AgentCli::Codex => {
            let answer = work_dir.join("answer.txt");
            let schema_file = schema.map(|_| work_dir.join("schema.json"));
            let mut args: Vec<String> = [
                "exec",
                "--sandbox",
                "read-only",
                "--skip-git-repo-check",
                "--ephemeral",
                "--ignore-user-config",
                "--ignore-rules",
                "--color",
                "never",
                "-C",
            ]
            .iter()
            .map(|arg| arg.to_string())
            .collect();
            args.push(work_dir.to_string_lossy().to_string());
            if let Some(file) = &schema_file {
                args.push("--output-schema".to_string());
                args.push(file.to_string_lossy().to_string());
            }
            args.push("-o".to_string());
            args.push(answer.to_string_lossy().to_string());
            if !model.is_empty() {
                args.push("-m".to_string());
                args.push(model.to_string());
            }
            // The prompt comes from stdin.
            args.push("-".to_string());
            (args, Some(answer), schema_file)
        }
    }
}

/// What stdin carries. Claude gets the system prompt as a flag, so stdin is
/// the user content; Codex has no system flag, so the instructions lead.
pub fn stdin_for(cli: AgentCli, system_prompt: &str, user_content: &str) -> String {
    match cli {
        AgentCli::ClaudeCode => user_content.to_string(),
        AgentCli::Codex => format!(
            "{system_prompt}\n\nDo not run commands, read files or browse: answer from the text below only.\n\n{user_content}"
        ),
    }
}

/* ---------- running it --------------------------------------------------- */

/// What a finished process left behind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// The answer file's content (Codex), when the spec named one.
    pub answer: Option<String>,
}

/// Why a process gave no output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunError {
    /// The program is not there (or not executable).
    NotFound,
    /// It started but could not be fed or read.
    Io(String),
    TimedOut,
    Cancelled,
}

/// Runs a [`CommandSpec`]; the real one spawns, tests answer canned output.
pub trait ProcessRunner: Send + Sync {
    fn run(
        &self,
        spec: &CommandSpec,
        stdin: &str,
        cancelled: &AtomicBool,
        timeout: Duration,
    ) -> Result<ProcessOutput, RunError>;
}

/// Spawns the CLI for real, in its own process group so a cancel or a
/// timeout stops whatever it started as well.
pub struct SystemRunner;

impl ProcessRunner for SystemRunner {
    fn run(
        &self,
        spec: &CommandSpec,
        stdin: &str,
        cancelled: &AtomicBool,
        timeout: Duration,
    ) -> Result<ProcessOutput, RunError> {
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .env("PATH", &spec.path_env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
                RunError::NotFound
            }
            _ => RunError::Io(e.to_string()),
        })?;

        let mut child_stdin = child.stdin.take().ok_or(RunError::Io("no stdin".into()))?;
        let input = stdin.to_string();
        let writer = std::thread::spawn(move || {
            let _ = child_stdin.write_all(input.as_bytes());
            // Dropping closes stdin, which tells the CLI the prompt is done.
        });
        let mut out = child
            .stdout
            .take()
            .ok_or(RunError::Io("no stdout".into()))?;
        let mut err = child
            .stderr
            .take()
            .ok_or(RunError::Io("no stderr".into()))?;
        let out_reader = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = out.read_to_end(&mut buffer);
            buffer
        });
        let err_reader = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = err.read_to_end(&mut buffer);
            buffer
        });

        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(e) => return Err(RunError::Io(e.to_string())),
            }
            let stop = if cancelled.load(Ordering::Relaxed) {
                Some(RunError::Cancelled)
            } else if started.elapsed() >= timeout {
                Some(RunError::TimedOut)
            } else {
                None
            };
            if let Some(reason) = stop {
                kill_tree(&mut child);
                let _ = child.wait();
                return Err(reason);
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let _ = writer.join();
        let stdout = String::from_utf8_lossy(&out_reader.join().unwrap_or_default()).to_string();
        let stderr = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).to_string();
        let answer = spec
            .answer_file
            .as_ref()
            .and_then(|file| std::fs::read_to_string(file).ok());
        Ok(ProcessOutput {
            exit_code: status.code(),
            stdout,
            stderr,
            answer,
        })
    }
}

fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        // The child leads its own group: signal the group, then the child.
        let pid = child.id() as libc::pid_t;
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
        }
        std::thread::sleep(Duration::from_millis(300));
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

/* ---------- reading the answer ------------------------------------------- */

/// Why a CLI call produced no note. The frontend has localized copy for
/// each; `Failed`'s detail is for the log only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliError {
    NotInstalled,
    NotLoggedIn,
    /// Quota, usage limit, credits or a 429 from the service.
    RateLimited(String),
    TimedOut,
    Cancelled,
    Failed(String),
}

fn mentions_login_problem(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("not logged in")
        || lower.contains("/login")
        || lower.contains("please log in")
        || lower.contains("codex login")
        || lower.contains("401 unauthorized")
        || lower.contains("invalid api key")
        || lower.contains("authentication_error")
        || lower.contains("missing bearer")
}

fn mentions_quota_problem(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("429")
        || lower.contains("usage limit")
        || lower.contains("usage credits")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("quota")
        || lower.contains("credit balance")
        || lower.contains("limit reached")
        || lower.contains("too many requests")
}

/// The answer text of a finished Claude Code run (`--output-format json`):
/// the structured output when a schema was given, else the result text.
pub fn parse_claude_output(output: &ProcessOutput) -> Result<String, CliError> {
    let parsed: Option<serde_json::Value> = output
        .stdout
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str(line.trim()).ok())
        .or_else(|| serde_json::from_str(output.stdout.trim()).ok());
    let Some(value) = parsed else {
        return Err(classify_failure(&output.stderr, output.exit_code));
    };
    let result = value.get("result").and_then(|r| r.as_str()).unwrap_or("");
    let is_error = value
        .get("is_error")
        .and_then(|e| e.as_bool())
        .unwrap_or(false);
    if is_error {
        let status = value.get("api_error_status").and_then(|s| s.as_i64());
        if status == Some(401) || mentions_login_problem(result) {
            return Err(CliError::NotLoggedIn);
        }
        if status == Some(429) || mentions_quota_problem(result) {
            return Err(CliError::RateLimited(result.chars().take(300).collect()));
        }
        return Err(CliError::Failed(format!(
            "Claude Code reported an error (status {status:?}): {}",
            result.chars().take(300).collect::<String>()
        )));
    }
    if let Some(structured) = value.get("structured_output").filter(|v| !v.is_null()) {
        return Ok(structured.to_string());
    }
    if result.trim().is_empty() {
        return Err(CliError::Failed(
            "Claude Code returned no answer".to_string(),
        ));
    }
    Ok(result.to_string())
}

/// The answer text of a finished Codex run: its last message, from the
/// answer file (`-o`), else its stdout.
pub fn parse_codex_output(output: &ProcessOutput) -> Result<String, CliError> {
    let answer = output
        .answer
        .as_deref()
        .filter(|answer| !answer.trim().is_empty())
        .or_else(|| (output.exit_code == Some(0)).then_some(output.stdout.as_str()))
        .filter(|answer| !answer.trim().is_empty());
    match answer {
        Some(answer) if output.exit_code == Some(0) || output.exit_code.is_none() => {
            Ok(answer.trim().to_string())
        }
        _ => Err(classify_failure(&output.stderr, output.exit_code)),
    }
}

fn classify_failure(stderr: &str, exit_code: Option<i32>) -> CliError {
    if mentions_login_problem(stderr) {
        CliError::NotLoggedIn
    } else if mentions_quota_problem(stderr) {
        CliError::RateLimited(String::new())
    } else {
        CliError::Failed(format!("the CLI exited with {exit_code:?}"))
    }
}

/// stderr as it may reach the log: every line that also occurs in the input
/// is dropped (Codex echoes the whole prompt), and the rest is capped. Short
/// lines are kept because they cannot carry a transcript.
pub fn redact_stderr(stderr: &str, input: &str) -> String {
    let kept: Vec<&str> = stderr
        .lines()
        .map(str::trim_end)
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && (trimmed.chars().count() < 12 || !input.contains(trimmed))
        })
        .collect();
    let joined = kept.join("\n");
    let tail: String = {
        let chars: Vec<char> = joined.chars().collect();
        let start = chars.len().saturating_sub(1500);
        chars[start..].iter().collect()
    };
    tail
}

/* ---------- the whole call ------------------------------------------------ */

/// One note call through a CLI: make an empty work dir, write the schema
/// when Codex needs it, run, read the answer, remove the dir. Blocking; call
/// it from a blocking task.
#[allow(clippy::too_many_arguments)]
pub fn complete(
    runner: &dyn ProcessRunner,
    cli: AgentCli,
    program: &Path,
    path_env: &str,
    model: &str,
    system_prompt: &str,
    user_content: &str,
    schema: Option<&serde_json::Value>,
    cancelled: &AtomicBool,
    timeout: Duration,
) -> Result<String, CliError> {
    let work_dir = make_work_dir().map_err(|e| CliError::Failed(format!("work dir: {e}")))?;
    let _cleanup = RemoveOnDrop(work_dir.clone());
    let (args, answer_file, schema_file) = build_args(cli, system_prompt, schema, model, &work_dir);
    if let (Some(file), Some(schema)) = (&schema_file, schema) {
        std::fs::write(file, schema.to_string())
            .map_err(|e| CliError::Failed(format!("schema file: {e}")))?;
    }
    let spec = CommandSpec {
        program: program.to_path_buf(),
        args,
        cwd: work_dir.clone(),
        path_env: path_env.to_string(),
        answer_file,
    };
    let input = stdin_for(cli, system_prompt, user_content);
    let started = Instant::now();
    let output = match runner.run(&spec, &input, cancelled, timeout) {
        Ok(output) => output,
        Err(RunError::NotFound) => return Err(CliError::NotInstalled),
        Err(RunError::Cancelled) => return Err(CliError::Cancelled),
        Err(RunError::TimedOut) => {
            warn!("{} timed out after {:?}", cli.binary_name(), timeout);
            return Err(CliError::TimedOut);
        }
        Err(RunError::Io(detail)) => return Err(CliError::Failed(detail)),
    };
    let stderr = redact_stderr(&output.stderr, &input);
    let result = match cli {
        AgentCli::ClaudeCode => parse_claude_output(&output),
        AgentCli::Codex => parse_codex_output(&output),
    };
    match &result {
        Ok(answer) => info!(
            "{} answered in {:.1}s ({} characters)",
            cli.binary_name(),
            started.elapsed().as_secs_f32(),
            answer.chars().count()
        ),
        Err(error) => warn!(
            "{} failed after {:.1}s (exit {:?}): {error:?}; stderr: {stderr}",
            cli.binary_name(),
            started.elapsed().as_secs_f32(),
            output.exit_code
        ),
    }
    result
}

fn make_work_dir() -> std::io::Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("flowstate-note-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/* ---------- status for the settings page ---------------------------------- */

/// What the settings page shows under a CLI option.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct AgentCliStatus {
    /// Where the binary was found; `None` when it was not.
    pub path: Option<String>,
    /// Whether the CLI says it is logged in; `None` when it did not answer.
    pub logged_in: Option<bool>,
}

/// Read a status command's answer: Claude prints JSON with `loggedIn`,
/// Codex exits 0 when logged in.
pub fn parse_login_status(cli: AgentCli, output: &ProcessOutput) -> Option<bool> {
    match cli {
        AgentCli::ClaudeCode => serde_json::from_str::<serde_json::Value>(output.stdout.trim())
            .ok()
            .and_then(|value| value.get("loggedIn").and_then(|v| v.as_bool()))
            .or(match output.exit_code {
                Some(0) => None,
                Some(_) => Some(false),
                None => None,
            }),
        AgentCli::Codex => match output.exit_code {
            Some(0) => Some(!output.stdout.to_lowercase().contains("not logged in")),
            Some(_) => Some(false),
            None => None,
        },
    }
}

pub fn status_args(cli: AgentCli) -> Vec<String> {
    match cli {
        AgentCli::ClaudeCode => vec!["auth".into(), "status".into()],
        AgentCli::Codex => vec!["login".into(), "status".into()],
    }
}

/// Find the CLI and ask whether it is logged in. Blocking.
pub fn check_status(cli: AgentCli, runner: &dyn ProcessRunner) -> AgentCliStatus {
    let Some(path) = discover(cli, &SystemDiscovery) else {
        return AgentCliStatus {
            path: None,
            logged_in: None,
        };
    };
    let spec = CommandSpec {
        program: path.clone(),
        args: status_args(cli),
        cwd: std::env::temp_dir(),
        path_env: child_path(Some(&path)),
        answer_file: None,
    };
    let logged_in = runner
        .run(&spec, "", &AtomicBool::new(false), STATUS_TIMEOUT)
        .ok()
        .and_then(|output| parse_login_status(cli, &output));
    AgentCliStatus {
        path: Some(path.to_string_lossy().to_string()),
        logged_in,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Mutex;

    struct FakeEnv {
        home: PathBuf,
        executables: HashSet<PathBuf>,
        npm: Option<PathBuf>,
        shell: Option<PathBuf>,
    }

    impl DiscoveryEnv for FakeEnv {
        fn home(&self) -> Option<PathBuf> {
            Some(self.home.clone())
        }
        fn is_executable(&self, path: &Path) -> bool {
            self.executables.contains(path)
        }
        fn npm_prefix(&self) -> Option<PathBuf> {
            self.npm.clone()
        }
        fn login_shell_lookup(&self, _name: &str) -> Option<PathBuf> {
            self.shell.clone()
        }
    }

    fn env(executables: &[&str]) -> FakeEnv {
        FakeEnv {
            home: PathBuf::from("/Users/u"),
            executables: executables.iter().map(PathBuf::from).collect(),
            npm: None,
            shell: None,
        }
    }

    #[test]
    fn discovery_prefers_the_installers_own_dirs_over_homebrew() {
        let found = discover(
            AgentCli::ClaudeCode,
            &env(&["/opt/homebrew/bin/claude", "/Users/u/.local/bin/claude"]),
        );
        assert_eq!(found, Some(PathBuf::from("/Users/u/.local/bin/claude")));
        let found = discover(
            AgentCli::ClaudeCode,
            &env(&["/Users/u/.claude/local/claude"]),
        );
        assert_eq!(found, Some(PathBuf::from("/Users/u/.claude/local/claude")));
        let found = discover(AgentCli::Codex, &env(&["/opt/homebrew/bin/codex"]));
        assert_eq!(found, Some(PathBuf::from("/opt/homebrew/bin/codex")));
    }

    #[test]
    fn discovery_falls_back_to_npm_then_the_login_shell() {
        let mut fake = env(&["/opt/npm/bin/codex"]);
        fake.npm = Some(PathBuf::from("/opt/npm"));
        assert_eq!(
            discover(AgentCli::Codex, &fake),
            Some(PathBuf::from("/opt/npm/bin/codex"))
        );

        let mut fake = env(&["/nix/profile/bin/claude"]);
        fake.shell = Some(PathBuf::from("/nix/profile/bin/claude"));
        assert_eq!(
            discover(AgentCli::ClaudeCode, &fake),
            Some(PathBuf::from("/nix/profile/bin/claude"))
        );

        // A shell answer that is an alias or a relative name does not count.
        let mut fake = env(&[]);
        fake.shell = Some(PathBuf::from("claude: aliased to foo"));
        assert_eq!(discover(AgentCli::ClaudeCode, &fake), None);
        assert_eq!(discover(AgentCli::Codex, &env(&[])), None);
    }

    #[test]
    fn the_child_path_puts_the_cli_dir_and_login_shell_first_without_duplicates() {
        let path = build_child_path(
            Some(Path::new("/opt/homebrew/bin/codex")),
            Some("/Users/u/.local/bin:/opt/homebrew/bin:/usr/bin"),
            &[PathBuf::from("/usr/local/bin")],
            Some("/usr/bin:/bin"),
        );
        assert_eq!(
            path,
            "/opt/homebrew/bin:/Users/u/.local/bin:/usr/bin:/usr/local/bin:/bin"
        );
        let fallback = build_child_path(None, None, &[], None);
        assert_eq!(fallback, "/usr/bin:/bin:/usr/sbin:/sbin");
    }

    #[test]
    fn claude_runs_headless_without_tools_and_takes_the_model_only_when_set() {
        let schema = serde_json::json!({"type": "object"});
        let (args, answer, schema_file) = build_args(
            AgentCli::ClaudeCode,
            "SYS",
            Some(&schema),
            "",
            Path::new("/tmp/w"),
        );
        assert!(answer.is_none() && schema_file.is_none());
        let joined = args.join(" ");
        for flag in [
            "-p",
            "--output-format json",
            "--safe-mode",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--system-prompt SYS",
        ] {
            assert!(joined.contains(flag), "{flag} in {joined}");
        }
        let tools = args.iter().position(|a| a == "--tools").expect("--tools");
        assert_eq!(args[tools + 1], "", "no tools at all");
        let at = args
            .iter()
            .position(|a| a == "--json-schema")
            .expect("schema");
        assert_eq!(args[at + 1], schema.to_string());
        assert!(!args.contains(&"--model".to_string()), "CLI default model");

        let (args, _, _) = build_args(
            AgentCli::ClaudeCode,
            "SYS",
            None,
            " sonnet ",
            Path::new("/w"),
        );
        let at = args.iter().position(|a| a == "--model").expect("model");
        assert_eq!(args[at + 1], "sonnet");
        assert!(!args.contains(&"--json-schema".to_string()));
    }

    #[test]
    fn codex_runs_read_only_outside_git_and_reads_the_prompt_from_stdin() {
        let schema = serde_json::json!({"type": "object"});
        let (args, answer, schema_file) = build_args(
            AgentCli::Codex,
            "SYS",
            Some(&schema),
            "gpt-5",
            Path::new("/tmp/w"),
        );
        assert_eq!(args[0], "exec");
        let joined = args.join(" ");
        for flag in [
            "--sandbox read-only",
            "--skip-git-repo-check",
            "--ephemeral",
            "--ignore-user-config",
            "-C /tmp/w",
            "--output-schema /tmp/w/schema.json",
            "-o /tmp/w/answer.txt",
            "-m gpt-5",
        ] {
            assert!(joined.contains(flag), "{flag} in {joined}");
        }
        assert_eq!(args.last().map(String::as_str), Some("-"), "stdin prompt");
        assert_eq!(answer, Some(PathBuf::from("/tmp/w/answer.txt")));
        assert_eq!(schema_file, Some(PathBuf::from("/tmp/w/schema.json")));
        assert!(!joined.contains("SYS"), "the prompt never rides argv");
    }

    #[test]
    fn the_transcript_rides_stdin_and_never_argv() {
        let transcript = "Kari: vi lanserer 1. mai";
        for cli in [AgentCli::ClaudeCode, AgentCli::Codex] {
            let (args, _, _) = build_args(cli, "SYS", None, "", Path::new("/w"));
            assert!(args.iter().all(|arg| !arg.contains(transcript)));
            assert!(stdin_for(cli, "SYS", transcript).contains(transcript));
        }
        assert!(stdin_for(AgentCli::Codex, "SYS", transcript).starts_with("SYS"));
    }

    fn out(code: i32, stdout: &str, stderr: &str, answer: Option<&str>) -> ProcessOutput {
        ProcessOutput {
            exit_code: Some(code),
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
            answer: answer.map(str::to_string),
        }
    }

    #[test]
    fn claude_output_yields_the_structured_answer_or_a_classified_error() {
        let ok = r#"{"type":"result","is_error":false,"result":"{\"summary\":\"s\"}","structured_output":{"summary":"s"}}"#;
        let answer = parse_claude_output(&out(0, ok, "", None)).expect("answer");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&answer).unwrap(),
            serde_json::json!({"summary": "s"})
        );

        let text_only = r#"{"type":"result","is_error":false,"result":"{\"summary\":\"t\"}"}"#;
        assert_eq!(
            parse_claude_output(&out(0, text_only, "", None)).unwrap(),
            "{\"summary\":\"t\"}"
        );

        let logged_out = r#"{"type":"result","is_error":true,"api_error_status":null,"result":"Not logged in · Please run /login"}"#;
        assert_eq!(
            parse_claude_output(&out(1, logged_out, "", None)),
            Err(CliError::NotLoggedIn)
        );

        let credits = r#"{"type":"result","is_error":true,"api_error_status":429,"result":"Fable 5.2 requires usage credits. Switch to another model."}"#;
        assert!(matches!(
            parse_claude_output(&out(1, credits, "", None)),
            Err(CliError::RateLimited(_))
        ));

        let garbage = parse_claude_output(&out(1, "", "boom", None));
        assert!(matches!(garbage, Err(CliError::Failed(_))));
    }

    #[test]
    fn codex_output_reads_the_answer_file_and_classifies_failures() {
        let ok = out(0, "", "", Some("{\"summary\":\"s\"}\n"));
        assert_eq!(parse_codex_output(&ok).unwrap(), "{\"summary\":\"s\"}");

        let stdout_only = out(0, "{\"summary\":\"x\"}", "", None);
        assert_eq!(
            parse_codex_output(&stdout_only).unwrap(),
            "{\"summary\":\"x\"}"
        );

        let unauthorized = out(
            1,
            "",
            "ERROR: unexpected status 401 Unauthorized: Missing bearer or basic authentication",
            None,
        );
        assert_eq!(
            parse_codex_output(&unauthorized),
            Err(CliError::NotLoggedIn)
        );

        let limited = out(1, "", "ERROR: You've hit your usage limit.", None);
        assert!(matches!(
            parse_codex_output(&limited),
            Err(CliError::RateLimited(_))
        ));

        let other = out(2, "", "something else", None);
        assert!(matches!(
            parse_codex_output(&other),
            Err(CliError::Failed(_))
        ));
    }

    #[test]
    fn redacted_stderr_never_carries_a_line_of_the_transcript() {
        let input = "SYS\n\nMEETING TRANSCRIPT:\n\nKari sier at budsjettet er 100 000 kroner.\nOla tar rapporten.";
        let stderr = "OpenAI Codex v0.152\nuser\nSYS\nKari sier at budsjettet er 100 000 kroner.\nOla tar rapporten.\nERROR: unexpected status 500\ncodex";
        let redacted = redact_stderr(stderr, input);
        assert!(!redacted.contains("budsjettet"));
        assert!(!redacted.contains("Ola tar"));
        assert!(redacted.contains("ERROR: unexpected status 500"));
    }

    #[test]
    fn login_status_reads_both_clis() {
        assert_eq!(
            parse_login_status(
                AgentCli::ClaudeCode,
                &out(0, r#"{"loggedIn":true}"#, "", None)
            ),
            Some(true)
        );
        assert_eq!(
            parse_login_status(
                AgentCli::ClaudeCode,
                &out(1, r#"{"loggedIn":false}"#, "", None)
            ),
            Some(false)
        );
        assert_eq!(
            parse_login_status(
                AgentCli::Codex,
                &out(0, "Logged in using ChatGPT", "", None)
            ),
            Some(true)
        );
        assert_eq!(
            parse_login_status(AgentCli::Codex, &out(1, "Not logged in", "", None)),
            Some(false)
        );
    }

    /// Answers every run with one canned result and remembers what it got.
    struct CannedRunner {
        result: Result<ProcessOutput, RunError>,
        seen: Mutex<Vec<(CommandSpec, String)>>,
    }

    impl ProcessRunner for CannedRunner {
        fn run(
            &self,
            spec: &CommandSpec,
            stdin: &str,
            _cancelled: &AtomicBool,
            _timeout: Duration,
        ) -> Result<ProcessOutput, RunError> {
            self.seen
                .lock()
                .unwrap()
                .push((spec.clone(), stdin.to_string()));
            self.result.clone()
        }
    }

    #[test]
    fn a_whole_call_runs_in_an_empty_dir_that_is_removed_afterwards() {
        let runner = CannedRunner {
            result: Ok(out(0, "", "", Some("{\"summary\":\"ok\"}"))),
            seen: Mutex::new(Vec::new()),
        };
        let schema = serde_json::json!({"type":"object"});
        let answer = complete(
            &runner,
            AgentCli::Codex,
            Path::new("/opt/homebrew/bin/codex"),
            "/usr/bin",
            "",
            "SYS",
            "TRANSCRIPT",
            Some(&schema),
            &AtomicBool::new(false),
            Duration::from_secs(5),
        )
        .expect("answer");
        assert_eq!(answer, "{\"summary\":\"ok\"}");
        let seen = runner.seen.lock().unwrap();
        let (spec, stdin) = &seen[0];
        assert!(stdin.contains("TRANSCRIPT"));
        assert!(spec
            .cwd
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("flowstate-note-"));
        assert!(!spec.cwd.exists(), "the work dir is gone after the call");
    }

    #[test]
    fn spawn_failures_map_to_not_installed_cancelled_and_timed_out() {
        for (error, expected) in [
            (RunError::NotFound, CliError::NotInstalled),
            (RunError::Cancelled, CliError::Cancelled),
            (RunError::TimedOut, CliError::TimedOut),
        ] {
            let runner = CannedRunner {
                result: Err(error),
                seen: Mutex::new(Vec::new()),
            };
            let result = complete(
                &runner,
                AgentCli::ClaudeCode,
                Path::new("/nope/claude"),
                "/usr/bin",
                "",
                "SYS",
                "T",
                None,
                &AtomicBool::new(false),
                Duration::from_secs(1),
            );
            assert_eq!(result, Err(expected));
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_system_runner_feeds_stdin_and_stops_on_cancel() {
        let spec = CommandSpec {
            program: PathBuf::from("/bin/cat"),
            args: vec![],
            cwd: std::env::temp_dir(),
            path_env: "/usr/bin:/bin".into(),
            answer_file: None,
        };
        let output = SystemRunner
            .run(
                &spec,
                "hei",
                &AtomicBool::new(false),
                Duration::from_secs(10),
            )
            .expect("cat runs");
        assert_eq!(output.stdout, "hei");
        assert_eq!(output.exit_code, Some(0));

        let sleeper = CommandSpec {
            program: PathBuf::from("/bin/sleep"),
            args: vec!["30".into()],
            ..spec.clone()
        };
        let started = Instant::now();
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            SystemRunner.run(&sleeper, "", &cancelled, Duration::from_secs(60)),
            Err(RunError::Cancelled)
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            SystemRunner.run(
                &sleeper,
                "",
                &AtomicBool::new(false),
                Duration::from_millis(200)
            ),
            Err(RunError::TimedOut)
        );
        let missing = CommandSpec {
            program: PathBuf::from("/definitely/not/here"),
            ..spec
        };
        assert_eq!(
            SystemRunner.run(
                &missing,
                "",
                &AtomicBool::new(false),
                Duration::from_secs(1)
            ),
            Err(RunError::NotFound)
        );
    }

    /// The PATH the smoke runs codex with: the production one, unless the
    /// node it resolves cannot even start (a Homebrew upgrade can leave the
    /// login shell's node pointing at a removed dylib, which kills the CLI
    /// before it answers). The smoke checks the invocation, so it falls back
    /// to the first `node` on the built PATH that answers.
    /// shortcut: production keeps the plain child PATH; fix the machine
    /// (`brew reinstall node`) instead of teaching the app about broken nodes.
    fn smoke_path(program: &Path) -> String {
        let base = child_path(Some(program));
        let working = base.split(':').find(|dir| {
            Command::new(Path::new(dir).join("node"))
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false)
        });
        match working {
            Some(dir) => format!("{dir}:{base}"),
            None => base,
        }
    }

    /// A real run of the note call against the installed, logged-in CLIs:
    /// discovery, the headless no-tools invocation, stdin, and the parsed
    /// answer. Ignored by default (a real model call that needs the CLIs
    /// logged in); run with `cargo test --lib -- --ignored --nocapture
    /// smoke_real`.
    #[test]
    #[ignore = "calls the real claude and codex; run on demand"]
    fn smoke_real_agent_cli_answers_from_a_short_transcript() {
        let transcript = "Kari: We launch the student portal on March 3.\n\
            Ola: The QR self-test still fails on Android.\n\
            Kari: Ola fixes it before Friday; I will write the launch email.\n\
            Ola: Agreed, the Android fix is mine.";
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "summary": {"type": "string"},
                "decisions": {"type": "array", "items": {"type": "string"}},
                "action_items": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "task": {"type": "string"},
                            "owner": {
                                "type": "string",
                                "description": "Empty string when no name is mentioned."
                            }
                        },
                        "required": ["task", "owner"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["summary", "decisions", "action_items"],
            "additionalProperties": false
        });
        let system = "You write a meeting note from a transcript. Answer with JSON only.";
        for cli in [AgentCli::ClaudeCode, AgentCli::Codex] {
            let Some(program) = discover(cli, &SystemDiscovery) else {
                println!("=== {} not installed; skipped ===", cli.binary_name());
                continue;
            };
            let started = Instant::now();
            match complete(
                &SystemRunner,
                cli,
                &program,
                &smoke_path(&program),
                "",
                system,
                transcript,
                Some(&schema),
                &AtomicBool::new(false),
                Duration::from_secs(4 * 60),
            ) {
                Ok(answer) => {
                    println!(
                        "=== {} (at {}, {:.0}s):\n{answer}\n===",
                        cli.binary_name(),
                        program.display(),
                        started.elapsed().as_secs_f32()
                    );
                    assert!(!answer.trim().is_empty());
                    assert!(
                        answer.contains("March 3") || answer.contains("QR"),
                        "the answer is about the meeting"
                    );
                }
                Err(error) => panic!("{} failed: {error:?}", cli.binary_name()),
            }
        }
    }
}
