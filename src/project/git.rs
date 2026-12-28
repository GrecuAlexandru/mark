//! All project metadata, evidence and checkpoint readers use the selected
//! checkout. Ignore Git environment overrides, never fetch a missing object
//! and never invoke an external monitor, pager or hook during a read.
use anyhow::{Context, Result, ensure};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::fd::AsRawFd,
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_LIST: usize = 8 * 1024 * 1024;

fn command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            cmd.env_remove(name);
        }
    }
    cmd.current_dir(root)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-pager",
            "--no-optional-locks",
            "--no-replace-objects",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "protocol.allow=never",
        ])
        .stdin(Stdio::null());
    cmd
}

// Bound the whole operation, including a partial header or a stalled batch.
// The pipe has a single reader. poll therefore guarantees a read will either
// make progress, report EOF or return an error without another thread.
struct Output {
    pipe: ChildStdout,
    deadline: Instant,
}

impl Read for Output {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let mut descriptor = libc::pollfd {
            fd: self.pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        let millis = remaining.as_millis().min(i32::MAX as u128) as i32;
        if millis > 0 {
            // SAFETY: this pollfd points at the pipe owned throughout this read.
            match unsafe { libc::poll(&mut descriptor, 1, millis) } {
                -1 => return Err(io::Error::last_os_error()),
                0 => {}
                _ => return self.pipe.read(bytes),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Local Git read timed out",
        ))
    }
}

struct Process {
    child: Child,
    out: BufReader<Output>,
}

impl Process {
    fn start(cmd: &mut Command, timeout: Duration) -> Result<Self> {
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("Start Git")?;
        let out = BufReader::new(Output {
            pipe: child.stdout.take().unwrap(),
            deadline: Instant::now() + timeout,
        });
        Ok(Self { child, out })
    }

    fn finish(mut self) -> Result<()> {
        drop(self.child.stdin.take());
        while Instant::now() < self.out.get_ref().deadline {
            if let Some(status) = self.child.try_wait()? {
                ensure!(status.success(), "Git failed in this checkout ({status})");
                return Ok(());
            }
            std::thread::sleep(Duration::from_micros(100));
        }
        anyhow::bail!("Git did not exit in time")
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub(crate) fn read(root: &Path, args: &[&str], limit: usize) -> Result<Vec<u8>> {
    let mut process = Process::start(command(root).args(args), TIMEOUT)?;
    let mut bytes = vec![];
    process
        .out
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "Git output exceeded the review limit");
    process
        .finish()
        .with_context(|| format!("Git {}", args.first().copied().unwrap_or("read")))?;
    Ok(bytes)
}

pub(super) fn list(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    read(root, args, MAX_LIST)
}

pub(crate) fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

/// One local object reader per scan. Use literal object IDs and contents,
/// without attributes, text conversion, replacements or checkout filters.
pub(crate) struct Objects(Process);

impl Objects {
    pub(crate) fn new(root: &Path) -> Result<Self> {
        let mut cmd = command(root);
        cmd.args(["cat-file", "--batch-command"])
            .stdin(Stdio::piped());
        Ok(Self(Process::start(&mut cmd, TIMEOUT)?))
    }

    fn header(&mut self, verb: &str, oid: &str) -> Result<usize> {
        ensure!(valid_oid(oid), "Invalid Git object identifier");
        // Never queue a second request before draining the first response.
        writeln!(self.0.child.stdin.as_mut().unwrap(), "{verb} {oid}")?;
        let mut header = String::new();
        self.0.out.by_ref().take(128).read_line(&mut header)?;
        let prefix = format!("{oid} blob ");
        Ok(header
            .strip_suffix('\n')
            .and_then(|s| s.strip_prefix(&prefix))
            .context("No complete local Git blob")?
            .parse()?)
    }

    pub(crate) fn contents(&mut self, oid: &str, limit: usize) -> Result<Vec<u8>> {
        let size = self.header("contents", oid)?;
        ensure!(size <= limit, "Git blob exceeds the source limit");
        let mut bytes = vec![0; size + 1];
        self.0.out.read_exact(&mut bytes)?;
        ensure!(bytes.pop() == Some(b'\n'), "Invalid Git record");
        Ok(bytes)
    }

    pub(crate) fn matches(&mut self, oid: &str, data: &[u8]) -> Result<bool> {
        if self.header("info", oid)? != data.len() {
            return Ok(false);
        }
        Ok(self.contents(oid, data.len())? == data)
    }

    pub(crate) fn finish(self) -> Result<()> {
        self.0.finish()
    }
}

#[cfg(test)]
#[test]
fn a_stalled_local_reader_times_out_and_is_reaped() -> Result<()> {
    let mut process = Process::start(Command::new("sleep").arg("20"), Duration::from_millis(50))?;
    let id = process.child.id();
    let error = process.out.read_exact(&mut [0]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    drop(process);
    assert!(!Path::new(&format!("/proc/{id}")).exists());
    Ok(())
}
