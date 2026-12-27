//! Runs the official client's own sign-in. Mark shows where to continue and
//! notices when it is done. Credentials stay with the client.
use super::*;
use tokio::io::AsyncReadExt;

/// What a sign-in is waiting for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Continue on this page. `code` is typed there when there is one.
    Page {
        url: String,
        code: Option<String>,
    },
    Done,
    Failed(String),
}

pub enum Reply {
    /// The code a page showed, for the client that asked for it.
    Code(String),
    Cancel,
}

const WAIT: Duration = Duration::from_secs(600);

/// Pages each client may send its owner to.
fn hosts(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Codex => &["auth.openai.com", "chatgpt.com"],
        Provider::Claude => &["claude.ai", "claude.com", "platform.claude.com"],
        Provider::OpenCode => &["opencode.ai", "console.opencode.ai"],
    }
}

/// Whether the client opens the page by itself.
pub fn opens_browser(provider: Provider) -> bool {
    provider != Provider::OpenCode
}

/// Drop terminal colors and cursor movement.
fn plain(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(if c == '\r' { '\n' } else { c });
            continue;
        }
        match chars.next() {
            // Control sequences end with a letter.
            Some('[') => while chars.next().is_some_and(|c| !c.is_ascii_alphabetic()) {},
            // Hyperlinks and titles end with a bell or an escaped backslash.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The page and code in what the client printed. A URL counts only when it is
/// complete and leads to the provider itself.
fn page(provider: Provider, output: &str) -> Option<Step> {
    let lines = output.split_inclusive('\n').filter(|l| l.ends_with('\n'));
    let url = lines
        .flat_map(str::split_whitespace)
        .filter(|word| word.len() <= 4096 && !word.contains(|c: char| c.is_control()))
        .find(|word| {
            word.strip_prefix("https://").is_some_and(|rest| {
                let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
                hosts(provider).contains(&host)
            })
        })?
        .to_owned();
    let code = output
        .lines()
        .find_map(|l| l.split_once("Enter code: "))
        .map(|(_, code)| code.trim())
        .filter(|code| identifier(code) && code.len() <= 24)
        .map(str::to_owned);
    Some(Step::Page { url, code })
}

/// The client's last words, without anything that could carry a secret.
fn reason(output: &str) -> String {
    output
        .lines()
        .rev()
        .map(|l| l.trim_matches(|c: char| !c.is_alphanumeric() && !".!?()'\"".contains(c)))
        .find(|l| l.len() > 3 && !l.contains("://") && *l != "Failed" && *l != "Cancelled")
        .map(|l| label(l).chars().take(160).collect())
        .unwrap_or_else(|| "The sign-in did not finish".into())
}

fn command(provider: Provider) -> Result<Command> {
    let mut cmd = Command::new(find(provider)?);
    cmd.args(match provider {
        Provider::Codex => &["login"][..],
        Provider::Claude => &["auth", "login", "--claudeai"][..],
        Provider::OpenCode => &["auth", "login", "opencode", "--method", "device"][..],
    });
    // What a browser needs to open on this desktop. API keys and gateway
    // settings stay behind, so they cannot change which account is used.
    cmd.env_clear().env("PATH", env::join_paths(client_path())?);
    for (key, value) in env::vars_os() {
        let name = key.to_string_lossy();
        if matches!(
            &*name,
            "HOME"
                | "USER"
                | "LOGNAME"
                | "SHELL"
                | "LANG"
                | "TMPDIR"
                | "DISPLAY"
                | "WAYLAND_DISPLAY"
                | "XAUTHORITY"
                | "DBUS_SESSION_BUS_ADDRESS"
                | "DESKTOP_SESSION"
                | "BROWSER"
                | "HTTPS_PROXY"
                | "https_proxy"
                | "NO_PROXY"
                | "no_proxy"
        ) || ["LC_", "XDG_", "KDE_"].iter().any(|p| name.starts_with(p))
        {
            cmd.env(key, value);
        }
    }
    if let Some(home) = env::var_os("HOME") {
        cmd.current_dir(home);
    }
    Ok(cmd)
}

/// Sign in, and report each step. Returns once the client has exited.
pub async fn connect(provider: Provider, replies: UnboundedReceiver<Reply>, report: impl Fn(Step)) {
    let result = match command(provider) {
        Ok(cmd) => follow(cmd, provider, replies, &report).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(true) => report(Step::Done),
        // Cancelled by its owner, who does not need to be told.
        Ok(false) => {}
        Err(error) => report(Step::Failed(format!("{error:#}"))),
    }
}

async fn follow(
    mut cmd: Command,
    provider: Provider,
    mut replies: UnboundedReceiver<Reply>,
    report: &impl Fn(Step),
) -> Result<bool> {
    let mut child = cmd
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Start the sign-in")?;
    // The browser it opened belongs to the desktop. Only the client's own
    // process group ends with a cancelled sign-in.
    struct Group(Option<u32>);
    impl Drop for Group {
        fn drop(&mut self) {
            if let Some(id) = self.0 {
                // SAFETY: the unreaped child still leads this process group.
                unsafe {
                    libc::kill(-(id as i32), libc::SIGTERM);
                }
            }
        }
    }
    let mut group = Group(child.id());
    let mut input = child.stdin.take();
    let mut stdout = child.stdout.take().context("No sign-in output")?;
    let mut stderr = child.stderr.take().context("No sign-in output")?;
    let mut raw = Vec::new();
    let mut shown = None;
    let deadline = tokio::time::Instant::now() + WAIT;
    let (mut out, mut err) = ([0; 4096], [0; 4096]);
    let (mut out_open, mut err_open) = (true, true);
    loop {
        let read = tokio::select! {
            _ = tokio::time::sleep_until(deadline) => bail!("The sign-in took too long"),
            reply = replies.recv() => match reply {
                Some(Reply::Code(code)) => {
                    let code = code.trim();
                    if let Some(input) = &mut input
                        && !code.is_empty()
                        && code.len() <= 2048
                        && !code.contains(char::is_whitespace)
                    {
                        input.write_all(format!("{code}\n").as_bytes()).await?;
                    }
                    continue;
                }
                Some(Reply::Cancel) | None => return Ok(false),
            },
            n = stdout.read(&mut out), if out_open => {
                let n = n?;
                out_open = n > 0;
                &out[..n]
            }
            n = stderr.read(&mut err), if err_open => {
                let n = n?;
                err_open = n > 0;
                &err[..n]
            }
            status = child.wait() => {
                group.0 = None;
                let status = status?;
                ensure!(status.success(), "{}", reason(&plain(&String::from_utf8_lossy(&raw))));
                return Ok(true);
            }
        };
        if raw.len() < 64 * 1024 {
            raw.extend_from_slice(read);
        }
        if shown.is_none()
            && let Some(step) = page(provider, &plain(&String::from_utf8_lossy(&raw)))
        {
            // OpenCode prints the code first, then the page.
            report(step.clone());
            shown = Some(step);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_providers_own_complete_page_is_offered() {
        let codex = "Starting local login server on http://localhost:1455.\nIf your browser did not open, navigate to this URL to authenticate:\n\nhttps://auth.openai.com/oauth/authorize?state=fixture\n";
        assert_eq!(
            page(Provider::Codex, codex),
            Some(Step::Page {
                url: "https://auth.openai.com/oauth/authorize?state=fixture".into(),
                code: None
            })
        );
        // Still being written, or somewhere else.
        assert_eq!(page(Provider::Codex, codex.trim_end()), None);
        for url in [
            "https://auth.openai.com.example.net/x",
            "https://user@example.net/auth.openai.com",
            "http://auth.openai.com/x",
        ] {
            assert_eq!(page(Provider::Codex, &format!("{url}\n")), None, "{url}");
        }
        assert_eq!(page(Provider::Claude, codex), None);
        let device = "\u{1b}[?25l│\n\u{1b}[34m●\u{1b}[39m  Enter code: RQHJ-PFXX\r\n│\n●  https://opencode.ai/console/device?user_code=RQHJ-PFXX\n";
        assert_eq!(
            page(Provider::OpenCode, &plain(device)),
            Some(Step::Page {
                url: "https://opencode.ai/console/device?user_code=RQHJ-PFXX".into(),
                code: Some("RQHJ-PFXX".into())
            })
        );
    }

    fn script(body: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", body]);
        cmd
    }

    async fn steps(body: &str, replies: UnboundedReceiver<Reply>) -> (Result<bool>, Vec<Step>) {
        let seen = std::sync::Mutex::new(Vec::new());
        let result = follow(script(body), Provider::Claude, replies, &|step| {
            seen.lock().unwrap().push(step)
        })
        .await;
        (result, seen.into_inner().unwrap())
    }

    #[tokio::test]
    async fn a_code_reaches_the_client_and_its_exit_decides() {
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = tx.send(Reply::Code("two words".into()));
        let _ = tx.send(Reply::Code(" fixture-code ".into()));
        let (result, seen) = steps(
            "echo 'visit:'; echo 'https://claude.ai/oauth/fixture'; read c; [ \"$c\" = fixture-code ]",
            rx,
        )
        .await;
        assert!(result.unwrap());
        assert!(matches!(&seen[..], [Step::Page { .. }] | []));
        let (_tx, rx) = mpsc::unbounded_channel();
        let (result, _) = steps(
            "echo 'https://claude.ai/x?token=secret'; echo 'Login expired.' >&2; sleep 0.2; exit 1",
            rx,
        )
        .await;
        assert_eq!(result.unwrap_err().to_string(), "Login expired.");
    }

    #[tokio::test]
    async fn cancelling_ends_the_client() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pid");
        let (tx, rx) = mpsc::unbounded_channel();
        let body = format!("echo $$ > '{}'; sleep 60", file.display());
        let wait = async {
            while std::fs::read_to_string(&file)
                .unwrap_or_default()
                .is_empty()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tx.send(Reply::Cancel).ok();
        };
        let ((result, seen), ()) = tokio::join!(steps(&body, rx), wait);
        assert!(!result.unwrap() && seen.is_empty());
        let pid: i32 = std::fs::read_to_string(&file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        for _ in 0..100 {
            // SAFETY: signal 0 only asks whether the process exists.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("The sign-in is still running");
    }
}
