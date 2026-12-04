//! Shared subprocess lifecycle helpers.
//!
//! On Windows, spawning a console subprocess from a GUI (windows-subsystem)
//! process flashes a console window unless the `CREATE_NO_WINDOW` creation flag
//! is set. Every place that spawns an external CLI (external agents, MCP
//! servers, skill scripts, `where`/`which` probes, …) must apply this flag or
//! users see a storm of terminal windows on launch / update / model probe.
//!
//! Both [`std::process::Command`] and [`tokio::process::Command`] implement
//! `std::os::windows::process::CommandExt::creation_flags` on Windows, so a
//! single generic extension trait covers both. On non-Windows the methods are
//! no-ops that return the command unchanged.

/// `CREATE_NO_WINDOW` — suppresses the console window for a child console
/// process. See the Windows process-creation flags documentation.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Extension trait applied to both `std::process::Command` and
/// `tokio::process::Command` so callers can write `cmd.no_console_window()`
/// regardless of which Command flavor they hold.
pub trait NoConsoleWindow {
    /// Apply `CREATE_NO_WINDOW` on Windows; no-op elsewhere. Returns `&mut Self`
    /// so it chains with the usual `Command` builder calls.
    fn no_console_window(&mut self) -> &mut Self;
}

#[cfg(windows)]
impl NoConsoleWindow for std::process::Command {
    fn no_console_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        self.creation_flags(CREATE_NO_WINDOW)
    }
}

#[cfg(windows)]
impl NoConsoleWindow for tokio::process::Command {
    fn no_console_window(&mut self) -> &mut Self {
        // tokio's Command exposes `creation_flags` as an inherent method on
        // Windows (no `CommandExt` import needed, unlike std's Command above).
        self.creation_flags(CREATE_NO_WINDOW)
    }
}

#[cfg(not(windows))]
impl NoConsoleWindow for std::process::Command {
    fn no_console_window(&mut self) -> &mut Self {
        self
    }
}

#[cfg(not(windows))]
impl NoConsoleWindow for tokio::process::Command {
    fn no_console_window(&mut self) -> &mut Self {
        self
    }
}

/// Start a separate process group so a timed-out command and its descendants can be stopped.
pub(crate) fn configure_process_group(command: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
}

/// Force-stop a child started in its own process group and reap the group leader.
pub(crate) fn kill_child_process_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .no_console_window()
            .output();
    }
    let _ = child.kill();
    let _ = child.wait();
}
