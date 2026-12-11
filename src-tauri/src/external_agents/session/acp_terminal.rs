//! ACP client `terminal/*` methods.
//!
//! 规格里这是可选能力：agent **可以**把 shell 交给宿主 `terminal/create`，也可以继续
//! 本地 exec。OpenCode / Gemini 的 glob/grep（以及多数 bash）仍在 CLI 进程里跑；
//! **Kimi Code 0.37** 则在 `terminal: true` 时把**全部** `process.spawn` 换成问宿主
//! 要终端，并且只放行 `bash -c`（Glob/Grep 的 `fd`/`rg` 在发 RPC 前就被扔掉）。
//! 握手里 `terminal` 为 false（或方法没实现）时，Kimi 会报
//! `ACP terminal capability is unavailable`——Bash 也会一起死，并不会回到 TUI 后端。

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::external_agents::spawn::AgentChild;

const MAX_LIVE_TERMINALS: usize = 16;
const MAX_UNRELEASED_TERMINALS: usize = 64;
const MAX_RETAINED_TERMINALS: usize = 32;
const MAX_RETAINED_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_OUTPUT_BYTE_LIMIT: usize = 8 * 1024 * 1024;
const OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const TERMINAL_STOP_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Debug, Clone)]
pub struct TerminalExit {
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
}

pub enum TerminalReply {
    Result(Value),
    Pending,
    Error { code: i64, message: String },
}

struct OutputState {
    bytes: Vec<u8>,
    truncated: bool,
    limit: usize,
}

struct Terminal {
    output: Arc<Mutex<OutputState>>,
    exit: Option<TerminalExit>,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::AbortHandle,
}

pub struct AcpTerminalHost {
    session_cwd: PathBuf,
    session_id: Option<String>,
    terminals: HashMap<String, Terminal>,
    pending_waits: HashMap<String, Vec<Value>>,
    aborted_waits: Vec<(Value, i64, String)>,
    completed_waits: Vec<(Value, Value)>,
    /// Spec: after `terminal/release` the RPC id is gone, but the Client SHOULD
    /// keep showing the captured output on the tool card.
    released_output: VecDeque<(String, String)>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    exit_tx: mpsc::UnboundedSender<(String, TerminalExit)>,
    exit_rx: mpsc::UnboundedReceiver<(String, TerminalExit)>,
}

impl AcpTerminalHost {
    pub fn new(session_cwd: PathBuf) -> Self {
        let (exit_tx, exit_rx) = mpsc::unbounded_channel();
        Self {
            session_cwd,
            session_id: None,
            terminals: HashMap::new(),
            pending_waits: HashMap::new(),
            aborted_waits: Vec::new(),
            completed_waits: Vec::new(),
            released_output: VecDeque::new(),
            tasks: Vec::new(),
            exit_tx,
            exit_rx,
        }
    }

    /// Last captured stdout/stderr for a live or already-released terminal.
    pub fn preview_output(&self, terminal_id: &str) -> Option<String> {
        if let Some(term) = self.terminals.get(terminal_id) {
            let (output, _) = snapshot_output(&term.output);
            return Some(output);
        }
        self.released_output
            .iter()
            .find(|(id, _)| id == terminal_id)
            .map(|(_, output)| output.clone())
    }

    #[cfg(test)]
    pub fn seed_output(&mut self, terminal_id: &str, output: impl Into<String>) {
        self.retain_output(terminal_id, output.into());
    }

    fn retain_output(&mut self, terminal_id: &str, output: String) {
        self.released_output
            .push_back((terminal_id.to_owned(), output));
        let mut bytes: usize = self
            .released_output
            .iter()
            .map(|(_, output)| output.len())
            .sum();
        while self.released_output.len() > MAX_RETAINED_TERMINALS
            || bytes > MAX_RETAINED_OUTPUT_BYTES
        {
            let (_, output) = self
                .released_output
                .pop_front()
                .expect("output exceeds retention");
            bytes -= output.len();
        }
    }

    pub fn set_extra_roots(&mut self, _roots: &[String]) {
        // Spec only requires cwd to be absolute. Workspace confinement is a
        // host policy, not an ACP rule; agents (kimi/cursor) pass temp dirs
        // and the session/new cwd spelling, which may not match extra_roots.
    }

    pub fn set_session_id(&mut self, session_id: impl Into<String>) {
        self.session_id = Some(session_id.into());
    }

    pub fn take_aborted_waits(&mut self) -> Vec<(Value, i64, String)> {
        std::mem::take(&mut self.aborted_waits)
    }

    pub fn take_completed_waits(&mut self) -> Vec<(Value, Value)> {
        std::mem::take(&mut self.completed_waits)
    }

    pub fn exit_rx(&mut self) -> &mut mpsc::UnboundedReceiver<(String, TerminalExit)> {
        &mut self.exit_rx
    }

    pub fn on_exit(&mut self, terminal_id: String, exit: TerminalExit) -> Vec<(Value, Value)> {
        if let Some(term) = self.terminals.get_mut(&terminal_id) {
            term.exit = Some(exit.clone());
        }
        let ids = self.pending_waits.remove(&terminal_id).unwrap_or_default();
        ids.into_iter()
            .map(|rpc_id| (rpc_id, wait_result(&exit)))
            .collect()
    }

    pub fn close_all(&mut self) {
        let pending: Vec<String> = self.pending_waits.keys().cloned().collect();
        for terminal_id in pending {
            self.abort_waits(&terminal_id, "session closed");
        }
        self.terminals.clear();
        self.pending_waits.clear();
        self.released_output.clear();
    }

    pub async fn close_all_and_wait(&mut self) {
        self.close_all();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        for task in &mut self.tasks {
            if tokio::time::timeout_at(deadline, &mut *task).await.is_err() {
                task.abort();
                let _ = (&mut *task).await;
            }
        }
        self.tasks.clear();
    }

    pub async fn handle(&mut self, method: &str, params: &Value, rpc_id: &Value) -> TerminalReply {
        if let Err(reply) = self.check_session(params) {
            return reply;
        }
        match method {
            "terminal/create" => self.create(params),
            "terminal/output" => self.output(params),
            "terminal/wait_for_exit" => self.wait_for_exit(params, rpc_id),
            "terminal/kill" => self.stop_terminal(params, false).await,
            "terminal/release" => self.stop_terminal(params, true).await,
            _ => TerminalReply::Error {
                code: -32601,
                message: format!("Method not found: {method}"),
            },
        }
    }

    fn create(&mut self, params: &Value) -> TerminalReply {
        if self.terminals.len() >= MAX_UNRELEASED_TERMINALS
            || self
                .terminals
                .values()
                .filter(|term| term.exit.is_none())
                .count()
                >= MAX_LIVE_TERMINALS
        {
            return TerminalReply::Error {
                code: -32603,
                message: "Too many ACP terminals. Release an existing terminal and retry."
                    .to_owned(),
            };
        }
        let command = params
            .get("command")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(command) = command else {
            return invalid("terminal/create requires command");
        };
        let args: Vec<String> = params
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let cwd = match self.resolve_cwd(params.get("cwd").and_then(|v| v.as_str())) {
            Ok(cwd) => cwd,
            Err(message) => return invalid(&message),
        };
        let limit = output_byte_limit(params.get("outputByteLimit"));
        let env = parse_env(params.get("env"));

        let mut cmd = if needs_shell(command, &args) {
            shell_line_command(command)
        } else {
            let mut cmd = Command::new(command);
            cmd.args(&args);
            cmd
        };
        cmd.current_dir(&cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .env("FORCE_COLOR", "0")
            .env("PAGER", "cat");
        // Process PATH is already enriched with the macOS login-shell PATH at
        // startup (path_env::enrich_path_macos), and `-l` adds the login profile
        // too. Plugin bins are merged first so agent-provided env still wins.
        crate::native_tools::apply_plugin_bin_path(&mut cmd);
        for (name, value) in env {
            cmd.env(name, value);
        }
        crate::external_agents::spawn::strip_parent_session_env(&mut cmd)
            .env_remove("KIVIO_INTERNAL_CLI_RESOURCE")
            .env_remove("KIVIO_ACP_MCP_URL")
            .env_remove("KIVIO_ACP_MCP_AUTHORIZATION");
        let mut child = match AgentChild::spawn(&mut cmd) {
            Ok(child) => child,
            Err(err) => {
                return TerminalReply::Error {
                    code: -32603,
                    message: format!(
                        "Failed to start command `{command}` (cwd: {}): {err}",
                        cwd.display()
                    ),
                };
            }
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let output = Arc::new(Mutex::new(OutputState {
            bytes: Vec::new(),
            truncated: false,
            limit,
        }));
        let terminal_id = format!("term_{}", uuid::Uuid::new_v4());
        let exit_tx = self.exit_tx.clone();
        let wait_id = terminal_id.clone();
        let captured = output.clone();
        let (stop, stopped) = oneshot::channel();
        self.tasks.retain(|task| !task.is_finished());
        let task = tokio::spawn(async move {
            let readers = async {
                tokio::join!(
                    read_pipe(captured.clone(), stdout),
                    read_pipe(captured, stderr),
                );
            };
            tokio::pin!(readers);
            let waiting = wait_exit(child, stopped);
            tokio::pin!(waiting);
            let exit = tokio::select! {
                exit = &mut waiting => {
                    let _ = tokio::time::timeout(OUTPUT_DRAIN_TIMEOUT, &mut readers).await;
                    exit
                },
                _ = &mut readers => waiting.await,
            };
            let _ = exit_tx.send((wait_id, exit));
        });
        let abort = task.abort_handle();
        self.tasks.push(task);

        self.terminals.insert(
            terminal_id.clone(),
            Terminal {
                output,
                exit: None,
                stop: Some(stop),
                task: abort,
            },
        );
        TerminalReply::Result(json!({ "terminalId": terminal_id }))
    }

    fn output(&self, params: &Value) -> TerminalReply {
        let Some(term) = self.terminal(params) else {
            return unknown_terminal();
        };
        let (output, truncated) = snapshot_output(&term.output);
        let mut result = json!({
            "output": output,
            "truncated": truncated,
        });
        if let Some(exit) = &term.exit {
            result["exitStatus"] = json!({
                "exitCode": exit.exit_code,
                "signal": exit.signal,
            });
        }
        TerminalReply::Result(result)
    }

    fn wait_for_exit(&mut self, params: &Value, rpc_id: &Value) -> TerminalReply {
        let Some(terminal_id) = terminal_id(params) else {
            return unknown_terminal();
        };
        let Some(term) = self.terminals.get(terminal_id) else {
            return unknown_terminal();
        };
        if let Some(exit) = &term.exit {
            return TerminalReply::Result(wait_result(exit));
        }
        self.pending_waits
            .entry(terminal_id.to_string())
            .or_default()
            .push(rpc_id.clone());
        TerminalReply::Pending
    }

    async fn stop_terminal(&mut self, params: &Value, release: bool) -> TerminalReply {
        let Some(terminal_id) = terminal_id(params) else {
            return unknown_terminal();
        };
        let Some(term) = self.terminals.get_mut(terminal_id) else {
            return unknown_terminal();
        };
        term.stop.take();
        let exit = if let Some(exit) = &term.exit {
            Some(exit.clone())
        } else {
            tokio::time::timeout(TERMINAL_STOP_TIMEOUT, self.await_exit(terminal_id))
                .await
                .ok()
                .flatten()
        };

        if release {
            let term = self.terminals.remove(terminal_id).expect("known terminal");
            if exit.is_none() {
                term.task.abort();
            }
            self.retain_output(terminal_id, snapshot_output(&term.output).0);
            self.abort_waits(terminal_id, "terminal released");
            return TerminalReply::Result(json!({}));
        }
        let Some(exit) = exit else {
            return TerminalReply::Error {
                code: -32603,
                message: "Timed out stopping terminal".to_owned(),
            };
        };
        let replies = self.on_exit(terminal_id.to_string(), exit);
        self.completed_waits.extend(replies);
        TerminalReply::Result(json!({}))
    }

    async fn await_exit(&mut self, terminal_id: &str) -> Option<TerminalExit> {
        while let Some((id, exit)) = self.exit_rx.recv().await {
            if id == terminal_id {
                return Some(exit);
            }
            let replies = self.on_exit(id, exit);
            self.completed_waits.extend(replies);
        }
        None
    }

    fn terminal(&self, params: &Value) -> Option<&Terminal> {
        self.terminals.get(terminal_id(params)?)
    }

    fn resolve_cwd(&self, requested: Option<&str>) -> Result<PathBuf, String> {
        let path = match requested.map(str::trim).filter(|s| !s.is_empty()) {
            Some(requested) => {
                let path = PathBuf::from(requested);
                if !path.is_absolute() {
                    return Err("cwd must be an absolute path".to_string());
                }
                path
            }
            None => self.session_cwd.clone(),
        };
        if !path.is_dir() {
            return Err(format!(
                "cwd does not exist or is not a directory: {}",
                path.display()
            ));
        }
        Ok(path)
    }

    fn check_session(&self, params: &Value) -> Result<(), TerminalReply> {
        let Some(expected) = self.session_id.as_deref() else {
            return Ok(());
        };
        match params
            .get("sessionId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            Some(got) if got == expected => Ok(()),
            Some(_) => Err(invalid("sessionId does not match this session")),
            None => Err(invalid("sessionId is required")),
        }
    }

    fn abort_waits(&mut self, terminal_id: &str, message: &str) {
        if let Some(ids) = self.pending_waits.remove(terminal_id) {
            for rpc_id in ids {
                self.aborted_waits
                    .push((rpc_id, -32603, message.to_string()));
            }
        }
    }
}

impl Drop for AcpTerminalHost {
    fn drop(&mut self) {
        self.close_all();
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn wait_result(exit: &TerminalExit) -> Value {
    json!({
        "exitCode": exit.exit_code,
        "signal": exit.signal,
    })
}

fn invalid(message: &str) -> TerminalReply {
    TerminalReply::Error {
        code: -32602,
        message: message.to_string(),
    }
}

fn unknown_terminal() -> TerminalReply {
    invalid("unknown terminalId")
}

fn terminal_id(params: &Value) -> Option<&str> {
    params
        .get("terminalId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
}

fn parse_env(value: Option<&Value>) -> Vec<(String, String)> {
    let Some(items) = value.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let name = item.get("name").and_then(|v| v.as_str())?;
            let value = item.get("value").and_then(|v| v.as_str())?;
            Some((name.to_string(), value.to_string()))
        })
        .collect()
}

fn output_byte_limit(value: Option<&Value>) -> usize {
    match value.and_then(|v| v.as_u64()) {
        // Schema: omitted means no truncation. Keep a host safety cap so a
        // runaway command cannot grow the buffer without bound.
        None => MAX_OUTPUT_BYTE_LIMIT,
        Some(n) => (n as usize).min(MAX_OUTPUT_BYTE_LIMIT),
    }
}

/// Empty `args` plus a shell line (whitespace or metacharacters) must go
/// through a shell. A real argv exec stays `Command::new(command).args(args)`.
fn needs_shell(command: &str, args: &[String]) -> bool {
    // An existing file path (e.g. under `C:\Program Files`) is exec'd as-is,
    // even with spaces; only non-path lines go through the shell.
    if !args.is_empty() || std::path::Path::new(command).is_file() {
        return false;
    }
    command.contains(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '|' | '&'
                    | ';'
                    | '<'
                    | '>'
                    | '('
                    | ')'
                    | '$'
                    | '`'
                    | '"'
                    | '\''
                    | '*'
                    | '?'
                    | '~'
                    | '\n'
            )
    })
}

/// Shell-line spawn. Windows reuses native `build_shell_command` (Git Bash or
/// PowerShell). Elsewhere: `$SHELL -lc <command>`, or `/bin/sh -c` when
/// `SHELL` is unset, empty, or not an existing file.
fn shell_line_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        crate::native_tools::build_shell_command(command)
    }
    #[cfg(not(windows))]
    {
        let shell = std::env::var_os("SHELL")
            .filter(|value| !value.is_empty() && std::path::Path::new(value).is_file());
        match shell {
            Some(shell) => {
                let mut cmd = Command::new(shell);
                cmd.args(["-lc", command]);
                cmd
            }
            None => {
                let mut cmd = Command::new("/bin/sh");
                cmd.args(["-c", command]);
                cmd
            }
        }
    }
}

async fn read_pipe<R>(output: Arc<Mutex<OutputState>>, reader: Option<R>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(mut reader) = reader else { return };
    let mut buf = [0u8; 8192 + 3];
    let mut pending = 0;
    while let Ok(n) = reader.read(&mut buf[pending..]).await {
        if n == 0 {
            break;
        }
        let len = pending + n;
        let mut remaining = &buf[..len];
        if let Ok(mut state) = output.lock() {
            loop {
                match std::str::from_utf8(remaining) {
                    Ok(valid) => {
                        append_output(&mut state, valid.as_bytes());
                        remaining = &[];
                        break;
                    }
                    Err(error) => {
                        append_output(&mut state, &remaining[..error.valid_up_to()]);
                        remaining = &remaining[error.valid_up_to()..];
                        let Some(invalid_len) = error.error_len() else {
                            break;
                        };
                        append_output(&mut state, "�".as_bytes());
                        remaining = &remaining[invalid_len..];
                    }
                }
            }
        }
        pending = remaining.len();
        buf.copy_within(len - pending..len, 0);
    }
    if pending != 0 {
        if let Ok(mut state) = output.lock() {
            append_output(&mut state, "�".as_bytes());
        }
    }
}

async fn wait_exit(mut child: AgentChild, stopped: oneshot::Receiver<()>) -> TerminalExit {
    let status = tokio::select! {
        status = child.wait() => status,
        _ = stopped => {
            let _ = child.start_kill();
            child.wait().await
        }
    };
    match status {
        Ok(status) => exit_from_status(status),
        Err(_) => TerminalExit {
            exit_code: None,
            signal: None,
        },
    }
}

fn exit_from_status(status: std::process::ExitStatus) -> TerminalExit {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return TerminalExit {
                exit_code: None,
                signal: Some(unix_signal_name(signal)),
            };
        }
    }
    TerminalExit {
        exit_code: status.code().map(|code| code as i64),
        signal: None,
    }
}

#[cfg(unix)]
fn unix_signal_name(signal: i32) -> String {
    match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        libc::SIGCHLD => "SIGCHLD",
        libc::SIGCONT => "SIGCONT",
        libc::SIGSTOP => "SIGSTOP",
        libc::SIGTSTP => "SIGTSTP",
        libc::SIGTTIN => "SIGTTIN",
        libc::SIGTTOU => "SIGTTOU",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        _ => return format!("SIG{signal}"),
    }
    .to_owned()
}

fn snapshot_output(output: &Arc<Mutex<OutputState>>) -> (String, bool) {
    let Ok(state) = output.lock() else {
        return (String::new(), false);
    };
    (
        String::from_utf8_lossy(&state.bytes).into_owned(),
        state.truncated,
    )
}

fn append_output(state: &mut OutputState, chunk: &[u8]) {
    state.bytes.extend_from_slice(chunk);
    if state.bytes.len() <= state.limit {
        return;
    }
    let overflow = state.bytes.len() - state.limit;
    state.bytes.drain(..overflow);
    let skip = state
        .bytes
        .iter()
        .position(|b| *b & 0b1100_0000 != 0b1000_0000)
        .unwrap_or(state.bytes.len());
    if skip > 0 {
        state.bytes.drain(..skip);
    }
    state.truncated = true;
}

#[cfg(test)]
impl OutputState {
    fn new_for_test(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            truncated: false,
            limit,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn batch_a_split_utf8_is_decoded_per_terminal_pipe() {
        use tokio::io::AsyncWriteExt;
        let output = Arc::new(Mutex::new(OutputState::new_for_test(1024)));
        let (mut stdout_w, stdout) = tokio::io::duplex(1);
        let (mut stderr_w, stderr) = tokio::io::duplex(1);
        let ((), (), ()) = tokio::join!(
            read_pipe(output.clone(), Some(stdout)),
            read_pipe(output.clone(), Some(stderr)),
            async {
                stdout_w.write_all(&"日".as_bytes()[..1]).await.unwrap();
                stderr_w.write_all("本".as_bytes()).await.unwrap();
                stdout_w.write_all(&"日".as_bytes()[1..]).await.unwrap();
                stderr_w.shutdown().await.unwrap();
                stdout_w.shutdown().await.unwrap();
            },
        );
        let (text, truncated) = snapshot_output(&output);
        assert!(text == "本日" || text == "日本", "{text}");
        assert!(!truncated);
    }

    #[tokio::test]
    async fn batch_a_released_output_is_bounded_and_cleared() {
        let mut host = AcpTerminalHost::new(std::env::temp_dir());
        for i in 0..=MAX_RETAINED_TERMINALS {
            host.seed_output(&i.to_string(), "stdout");
        }
        assert_eq!(host.preview_output("0"), None);
        let large = "汉".repeat(2_000_000);
        for id in ["large1", "large2", "large3"] {
            host.seed_output(id, large.clone());
        }
        assert_eq!(host.preview_output("large1"), None);
        assert_eq!(host.preview_output("large3").unwrap().len(), large.len());
        host.close_all();
        assert_eq!(host.preview_output("large3"), None);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn terminal_lifecycle_reclaims_descendants_and_keeps_final_output() {
        use crate::external_agents::spawn::windows_tests::{fixture_process, FIXTURE};

        for end in ["normal", "kill", "release", "close", "drop"] {
            let directory = tempfile::tempdir().unwrap();
            let mut host = AcpTerminalHost::new(directory.path().to_path_buf());
            let created = host
                .handle(
                    "terminal/create",
                    &json!({
                        "command": std::env::current_exe().unwrap(),
                        "args": ["--exact", FIXTURE, "--ignored", "--nocapture"],
                        "env": [
                            { "name": "KIVIO_PROCESS_FIXTURE", "value": "root" },
                            { "name": "KIVIO_PROCESS_FIXTURE_DIR", "value": directory.path() },
                        ],
                    }),
                    &json!(1),
                )
                .await;
            let TerminalReply::Result(created) = created else {
                panic!("{created:?}")
            };
            let id = created["terminalId"].as_str().unwrap().to_string();
            let leaf = fixture_process(directory.path(), "leaf").await;
            match end {
                "normal" => {
                    let result = host
                        .handle(
                            "terminal/wait_for_exit",
                            &json!({"terminalId": id}),
                            &json!(2),
                        )
                        .await;
                    assert!(matches!(result, TerminalReply::Pending), "{result:?}");
                    std::fs::write(directory.path().join("release"), b"").unwrap();
                    let (exited_id, exit) =
                        tokio::time::timeout(Duration::from_secs(3), host.exit_rx().recv())
                            .await
                            .expect("terminal cleanup must publish exit")
                            .unwrap();
                    assert_eq!(exited_id, id);
                    let replies = host.on_exit(exited_id, exit);
                    assert_eq!(
                        replies,
                        vec![(json!(2), json!({"exitCode": 0, "signal": null}))]
                    );
                }
                "close" => host.close_all_and_wait().await,
                "drop" => {
                    drop(host);
                    assert!(
                        leaf.stopped().await,
                        "terminal host drop must reclaim descendants"
                    );
                    continue;
                }
                method => {
                    let result = host
                        .handle(
                            &format!("terminal/{method}"),
                            &json!({"terminalId": id}),
                            &json!(2),
                        )
                        .await;
                    assert!(matches!(result, TerminalReply::Result(_)), "{result:?}");
                }
            }
            if matches!(end, "normal" | "kill") {
                let result = host
                    .handle("terminal/output", &json!({"terminalId": id}), &json!(3))
                    .await;
                let TerminalReply::Result(output) = result else {
                    panic!("{result:?}");
                };
                assert!(output["exitStatus"].is_object(), "{output}");
                let output = output["output"].as_str().unwrap();
                assert!(output.contains("fixture-output"), "{output}");
                if end == "normal" {
                    assert!(output.contains("fixture-final-output"), "{output}");
                }
            }
            if end == "release" {
                assert!(host.preview_output(&id).unwrap().contains("fixture-output"));
            }
            assert!(
                leaf.stopped().await,
                "terminal {end} must reclaim descendants"
            );
            host.close_all_and_wait().await;
        }
    }

    #[test]
    fn truncates_from_the_front_on_a_utf8_boundary() {
        let mut state = OutputState::new_for_test(3);
        append_output(&mut state, "éé".as_bytes());
        assert!(state.truncated);
        assert_eq!(String::from_utf8(state.bytes.clone()).expect("utf-8"), "é");
    }

    #[test]
    fn output_byte_limit_zero_retains_nothing() {
        let mut state = OutputState::new_for_test(0);
        append_output(&mut state, b"hello");
        assert!(state.truncated);
        assert!(state.bytes.is_empty());
    }

    #[tokio::test]
    async fn create_wait_output_and_release_a_short_command() {
        let cwd = std::env::temp_dir();
        let mut host = AcpTerminalHost::new(cwd.clone());
        let (command, args) = echo_command("kivio-acp-term");
        let created = host
            .handle(
                "terminal/create",
                &json!({
                    "command": command,
                    "args": args,
                    "cwd": cwd.to_string_lossy(),
                }),
                &json!(1),
            )
            .await;
        let terminal_id = match created {
            TerminalReply::Result(value) => value["terminalId"]
                .as_str()
                .expect("terminalId")
                .to_string(),
            other => panic!("create failed: {other:?}"),
        };

        let exit = tokio::time::timeout(Duration::from_secs(5), host.exit_rx().recv())
            .await
            .expect("exit event")
            .expect("terminal exit");
        assert_eq!(exit.0, terminal_id);
        let replies = host.on_exit(exit.0, exit.1);
        assert!(replies.is_empty(), "no waiter was registered yet");

        match host
            .handle(
                "terminal/wait_for_exit",
                &json!({ "terminalId": terminal_id }),
                &json!(2),
            )
            .await
        {
            TerminalReply::Result(value) => {
                assert_eq!(value["exitCode"], json!(0));
            }
            other => panic!("wait after exit should be immediate: {other:?}"),
        }

        match host
            .handle(
                "terminal/output",
                &json!({ "terminalId": terminal_id }),
                &json!(3),
            )
            .await
        {
            TerminalReply::Result(value) => {
                let output = value["output"].as_str().unwrap_or("");
                assert!(output.contains("kivio-acp-term"), "output={output:?}");
                assert_eq!(value["truncated"], json!(false));
                assert_eq!(value["exitStatus"]["exitCode"], json!(0));
            }
            other => panic!("output failed: {other:?}"),
        }

        match host
            .handle(
                "terminal/release",
                &json!({ "terminalId": terminal_id }),
                &json!(4),
            )
            .await
        {
            TerminalReply::Result(_) => {}
            other => panic!("release failed: {other:?}"),
        }
        let preview = host
            .preview_output(&terminal_id)
            .expect("release must keep captured output for the tool card");
        assert!(
            preview.contains("kivio-acp-term"),
            "preview after release={preview:?}"
        );
        match host
            .handle(
                "terminal/output",
                &json!({ "terminalId": terminal_id }),
                &json!(5),
            )
            .await
        {
            TerminalReply::Error { code, .. } => assert_eq!(code, -32602),
            other => panic!("released terminal must be invalid: {other:?}"),
        }
    }

    #[tokio::test]
    async fn wait_for_exit_stays_pending_until_the_process_ends() {
        let cwd = std::env::temp_dir();
        let mut host = AcpTerminalHost::new(cwd.clone());
        let (command, args) = sleep_command();
        let created = host
            .handle(
                "terminal/create",
                &json!({
                    "command": command,
                    "args": args,
                    "cwd": cwd.to_string_lossy(),
                }),
                &json!(1),
            )
            .await;
        let terminal_id = match created {
            TerminalReply::Result(value) => value["terminalId"]
                .as_str()
                .expect("terminalId")
                .to_string(),
            other => panic!("create failed: {other:?}"),
        };
        match host
            .handle(
                "terminal/wait_for_exit",
                &json!({ "terminalId": terminal_id }),
                &json!(2),
            )
            .await
        {
            TerminalReply::Pending => {}
            other => panic!("running command must pend wait_for_exit: {other:?}"),
        }
        let exit = tokio::time::timeout(Duration::from_secs(5), host.exit_rx().recv())
            .await
            .expect("exit event")
            .expect("terminal exit");
        let replies = host.on_exit(exit.0, exit.1);
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].0, json!(2));
        assert_eq!(replies[0].1["exitCode"], json!(0));
        let _ = host
            .handle(
                "terminal/release",
                &json!({ "terminalId": terminal_id }),
                &json!(3),
            )
            .await;
    }

    #[test]
    fn needs_shell_only_for_shell_lines_without_args() {
        let shell_lines = [
            "echo hi",
            "echo hi && echo there",
            "foo|bar",
            "foo&bar",
            "foo;bar",
            "foo<bar",
            "foo>bar",
            "foo(bar",
            "foo)bar",
            "foo$bar",
            "foo`bar",
            "foo\"bar",
            "foo'bar",
            "foo*bar",
            "foo?bar",
            "foo~bar",
            "foo\nbar",
            "foo\tbar",
        ];
        for line in shell_lines {
            assert!(needs_shell(line, &[]), "{line:?} should use the shell");
            assert!(
                !needs_shell(line, &["arg".to_string()]),
                "{line:?} with args should exec directly"
            );
        }
        for command in ["echo", "rg", "/usr/bin/git", r"C:\Windows\System32\cmd.exe"] {
            assert!(
                !needs_shell(command, &[]),
                "{command:?} is a direct command"
            );
            assert!(
                !needs_shell(command, &["status".to_string()]),
                "{command:?} with args is a direct command"
            );
        }
        let spaced_dir = std::env::temp_dir().join(format!("kivio acp {}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&spaced_dir).expect("create spaced dir");
        let spaced_exe = spaced_dir.join("tool bin");
        std::fs::write(&spaced_exe, b"").expect("create spaced file");
        let spaced_text = spaced_exe.to_string_lossy().to_string();
        assert!(
            !needs_shell(&spaced_text, &[]),
            "existing path with spaces must exec directly"
        );
        let _ = std::fs::remove_dir_all(&spaced_dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn create_runs_a_shell_line_without_args() {
        let cwd = std::env::temp_dir();
        let mut host = AcpTerminalHost::new(cwd.clone());
        let created = host
            .handle(
                "terminal/create",
                &json!({
                    "command": "echo hi && echo there",
                    "cwd": cwd.to_string_lossy(),
                }),
                &json!(1),
            )
            .await;
        let terminal_id = match created {
            TerminalReply::Result(value) => value["terminalId"]
                .as_str()
                .expect("terminalId")
                .to_string(),
            other => panic!("create failed: {other:?}"),
        };

        let exit = tokio::time::timeout(Duration::from_secs(5), host.exit_rx().recv())
            .await
            .expect("exit event")
            .expect("terminal exit");
        assert_eq!(exit.0, terminal_id);
        host.on_exit(exit.0, exit.1);

        match host
            .handle(
                "terminal/output",
                &json!({ "terminalId": terminal_id }),
                &json!(2),
            )
            .await
        {
            TerminalReply::Result(value) => {
                let output = value["output"].as_str().unwrap_or("");
                assert!(output.contains("hi"), "output={output:?}");
                assert!(output.contains("there"), "output={output:?}");
                assert_eq!(value["exitStatus"]["exitCode"], json!(0));
            }
            other => panic!("output failed: {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejects_cwd_that_does_not_exist() {
        let missing =
            std::env::temp_dir().join(format!("kivio-acp-missing-cwd-{}", uuid::Uuid::new_v4()));
        let missing_text = missing.display().to_string();

        let mut host = AcpTerminalHost::new(std::env::temp_dir());
        match host
            .handle(
                "terminal/create",
                &json!({
                    "command": "echo",
                    "cwd": &missing_text,
                }),
                &json!(1),
            )
            .await
        {
            TerminalReply::Error { code, message } => {
                assert_eq!(code, -32602);
                assert!(
                    message.contains(&missing_text),
                    "message should mention the path: {message}"
                );
            }
            other => panic!("expected missing cwd rejection, got {other:?}"),
        }

        let mut host = AcpTerminalHost::new(missing);
        match host
            .handle("terminal/create", &json!({ "command": "echo" }), &json!(1))
            .await
        {
            TerminalReply::Error { code, message } => {
                assert_eq!(code, -32602);
                assert!(
                    message.contains(&missing_text),
                    "session cwd message should mention the path: {message}"
                );
            }
            other => panic!("expected missing session cwd rejection, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejects_relative_cwd() {
        let mut host = AcpTerminalHost::new(std::env::temp_dir());
        match host
            .handle(
                "terminal/create",
                &json!({
                    "command": "echo",
                    "cwd": "relative/path",
                }),
                &json!(1),
            )
            .await
        {
            TerminalReply::Error { code, message } => {
                assert_eq!(code, -32602);
                assert!(message.contains("absolute"), "{message}");
            }
            other => panic!("expected relative cwd rejection, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejects_mismatched_session_id() {
        let mut host = AcpTerminalHost::new(std::env::temp_dir());
        host.set_session_id("sess-1");
        match host
            .handle(
                "terminal/create",
                &json!({
                    "sessionId": "other",
                    "command": "echo",
                }),
                &json!(1),
            )
            .await
        {
            TerminalReply::Error { code, message } => {
                assert_eq!(code, -32602);
                assert!(message.contains("sessionId"), "{message}");
            }
            other => panic!("expected sessionId rejection, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn release_answers_pending_wait_for_exit() {
        let cwd = std::env::temp_dir();
        let mut host = AcpTerminalHost::new(cwd.clone());
        let (command, args) = sleep_command();
        let created = host
            .handle(
                "terminal/create",
                &json!({
                    "command": command,
                    "args": args,
                    "cwd": cwd.to_string_lossy(),
                }),
                &json!(1),
            )
            .await;
        let terminal_id = match created {
            TerminalReply::Result(value) => value["terminalId"]
                .as_str()
                .expect("terminalId")
                .to_string(),
            other => panic!("create failed: {other:?}"),
        };
        match host
            .handle(
                "terminal/wait_for_exit",
                &json!({ "terminalId": terminal_id }),
                &json!(2),
            )
            .await
        {
            TerminalReply::Pending => {}
            other => panic!("expected pending wait: {other:?}"),
        }
        match host
            .handle(
                "terminal/release",
                &json!({ "terminalId": terminal_id }),
                &json!(3),
            )
            .await
        {
            TerminalReply::Result(_) => {}
            other => panic!("release failed: {other:?}"),
        }
        let aborted = host.take_aborted_waits();
        assert_eq!(aborted.len(), 1);
        assert_eq!(aborted[0].0, json!(2));
        assert_eq!(aborted[0].1, -32603);
    }

    fn echo_command(text: &str) -> (&'static str, Vec<String>) {
        if cfg!(windows) {
            ("cmd", vec!["/C".to_string(), format!("echo {text}")])
        } else {
            ("printf", vec![format!("{text}\n")])
        }
    }

    fn sleep_command() -> (&'static str, Vec<String>) {
        if cfg!(windows) {
            (
                "cmd",
                vec!["/C".to_string(), "ping -n 2 127.0.0.1 >NUL".to_string()],
            )
        } else {
            ("sleep", vec!["0.2".to_string()])
        }
    }
}

impl std::fmt::Debug for TerminalReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Result(value) => write!(f, "Result({value})"),
            Self::Pending => write!(f, "Pending"),
            Self::Error { code, message } => write!(f, "Error({code}, {message})"),
        }
    }
}
