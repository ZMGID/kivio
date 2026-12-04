use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Collect the direct probe's output without waiting for inherited writers to close.
/// The read end closes on return, leaving any background process in charge of its stdout.
pub(super) fn capture_stdout_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> Option<String> {
    let (stdout, writer) = probe_pipe().ok()?;
    let mut child = command.stdout(writer).spawn().ok()?;
    drop(command); // Close the parent's writer before reading.

    let result = read_child_stdout(&mut child, stdout, timeout);
    if result.is_none() {
        // Only the probe belongs to this operation. Login profiles may start
        // background processes that should continue after PATH has been resolved.
        if child.kill().is_ok() {
            let _ = child.wait();
        } else {
            let _ = child.try_wait();
        }
    }
    result
}

fn read_child_stdout(
    child: &mut Child,
    mut stdout: impl Read,
    timeout: Duration,
) -> Option<String> {
    let deadline = Instant::now().checked_add(timeout)?;
    let mut output = Vec::new();
    let mut buffer = [0; 8192];
    let mut exited = false;
    let mut closed = false;
    while Instant::now() < deadline {
        if !exited {
            if let Some(status) = child.try_wait().ok()? {
                if !status.success() {
                    return None;
                }
                exited = true;
            }
        }

        if !closed {
            match stdout.read(&mut buffer) {
                Ok(0) => closed = true,
                Ok(count) => {
                    output.extend_from_slice(&buffer[..count]);
                    continue;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => closed = true,
                Err(_) => return None,
            }
        }
        // The child cannot write any more after exit. An empty pipe is enough
        // to complete the capture even if a descendant still owns a writer.
        if exited {
            return Some(String::from_utf8_lossy(&output).into_owned());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
    None
}

#[cfg(unix)]
fn probe_pipe() -> io::Result<(impl Read, Stdio)> {
    use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};

    let (reader, writer) = io::pipe()?;
    fcntl_setfl(&reader, fcntl_getfl(&reader)? | OFlags::NONBLOCK)?;
    Ok((reader, writer.into()))
}

#[cfg(windows)]
fn probe_pipe() -> io::Result<(impl Read, Stdio)> {
    use std::io::PipeReader;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Pipes::PeekNamedPipe;

    struct NonblockingReader(PipeReader);

    impl Read for NonblockingReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            let mut available = 0;
            // This is the only reader. Read at most the bytes already queued
            // so a descendant holding stdout open cannot extend the deadline.
            if let Err(error) = unsafe {
                PeekNamedPipe(
                    HANDLE(self.0.as_raw_handle()),
                    None,
                    0,
                    None,
                    Some(&mut available),
                    None,
                )
            } {
                if error.code() == windows::Win32::Foundation::ERROR_BROKEN_PIPE.to_hresult() {
                    return Ok(0);
                }
                return Err(io::Error::other(error));
            }
            if available == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let count = buffer.len().min(available as usize);
            self.0.read(&mut buffer[..count])
        }
    }

    let (reader, writer) = io::pipe()?;
    Ok((NonblockingReader(reader), writer.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::Path;

    const MODE: &str = "KIVIO_PATH_PROBE_TEST_MODE";
    const DIRECTORY: &str = "KIVIO_PATH_PROBE_TEST_DIRECTORY";
    const LEADER_OUTPUT: &str = "path-probe-output";
    const LARGE_OUTPUT_BYTES: usize = 256 * 1024;

    fn fixture(mode: &str) -> Command {
        let (_, module) = module_path!().split_once("::").unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--ignored", "--exact"])
            .arg(format!("{module}::stdout_fixture"))
            .arg("--nocapture")
            .env(MODE, mode)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn wait_for_file(path: &Path, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if path.is_file() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn stdout_fixture() {
        let Ok(mode) = std::env::var(MODE) else {
            return;
        };
        match mode.as_str() {
            "normal" => println!("{LEADER_OUTPUT}"),
            "large" => io::stdout()
                .write_all(&vec![b'x'; LARGE_OUTPUT_BYTES])
                .unwrap(),
            "success" | "timeout" => {
                // This process exits before its background child closes stdout.
                drop(
                    fixture("descendant")
                        .stdout(Stdio::inherit())
                        .spawn()
                        .unwrap(),
                );
                // libtest prints its banner before entering the descendant fixture.
                // Let that write finish while the reader is still open.
                let directory = std::path::PathBuf::from(std::env::var_os(DIRECTORY).unwrap());
                assert!(wait_for_file(
                    &directory.join("ready"),
                    Duration::from_secs(3)
                ));
                println!("{LEADER_OUTPUT}");
                io::stdout().flush().unwrap();
                if mode == "timeout" {
                    std::thread::sleep(Duration::from_secs(7));
                }
            }
            "descendant" => {
                let directory = std::path::PathBuf::from(std::env::var_os(DIRECTORY).unwrap());
                std::fs::write(directory.join("ready"), b"started").unwrap();
                if wait_for_file(&directory.join("resume"), Duration::from_secs(6)) {
                    std::fs::write(directory.join("continued"), b"alive").unwrap();
                }
                std::process::exit(0);
            }
            _ => panic!("unknown probe fixture mode"),
        }
        io::stdout().flush().unwrap();
        std::process::exit(0);
    }

    #[test]
    fn reads_successful_probe_output() {
        let output =
            capture_stdout_with_timeout(fixture("normal"), Duration::from_secs(3)).unwrap();
        assert!(output.contains(LEADER_OUTPUT));
    }

    #[test]
    fn drains_output_that_fills_the_pipe() {
        let output = capture_stdout_with_timeout(fixture("large"), Duration::from_secs(3)).unwrap();
        assert!(output.contains(&"x".repeat(LARGE_OUTPUT_BYTES)));
    }

    fn probe_with_descendant(mode: &str) -> Option<String> {
        let directory = tempfile::tempdir().unwrap();
        let mut command = fixture(mode);
        command.env(DIRECTORY, directory.path());

        let started = Instant::now();
        let output = capture_stdout_with_timeout(command, Duration::from_secs(2));
        let elapsed = started.elapsed();
        std::fs::write(directory.path().join("resume"), b"proceed").unwrap();
        assert!(
            elapsed < Duration::from_secs(4),
            "probe waited for inherited stdout for {elapsed:?}"
        );
        assert!(
            wait_for_file(&directory.path().join("continued"), Duration::from_secs(2)),
            "the probe must leave the background process running"
        );
        output
    }

    #[test]
    fn stops_only_the_timed_out_probe() {
        assert_eq!(probe_with_descendant("timeout"), None);
    }

    #[test]
    fn returns_successful_output_while_descendant_holds_stdout_open() {
        assert!(probe_with_descendant("success")
            .unwrap()
            .contains(LEADER_OUTPUT));
    }
}
