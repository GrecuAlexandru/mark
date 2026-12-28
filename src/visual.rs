//! Local Chromium measurements and captures. Sending a report is a separate
//! owner action. No browser scripts or file names come from a model.
use crate::preview::Preview;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    time::{interval, timeout},
};

const VIEWS: [(&str, u32, u32); 2] = [("desktop", 1280, 800), ("mobile", 375, 812)];
const MAX_PNG: u64 = 5_000_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub ids: [String; 2],
    pub summary: String,
    pub issues: usize,
    pub images: [PathBuf; 2],
    checks: [View; 2],
    hashes: [String; 2],
    #[serde(default)]
    stale: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct View {
    sides: [Side; 2],
    unassigned_errors: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Side {
    width: u32,
    height: u32,
    overflow_px: u32,
    broken_images: u32,
    console_errors: u32,
    exceptions: u32,
    has_controls: bool,
    tab_stops: u32,
    offscreen_stops: u32,
    // Preserve the serialized structure and fingerprints of historical reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trace: Option<Trace>,
}

/// Versioned order: Tab stops, pointer hover, optional owner-selected click,
/// wheel, dark + reduced motion, then restore light + no preference. The
/// selector stays in private evidence, never in the model-facing summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Trace {
    v: u32,
    browser: String,
    focus: Vec<Stop>,
    pointer: Pointer,
    wheel: Wheel,
    theme_buttons: bool,
    dark: Media,
    restored: Media,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stop {
    visible: bool,
    keyboard: bool,
    disabled: bool,
    tab_index: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Pointer {
    selector: Option<String>,
    hover: Gesture,
    click: Gesture,
    before: Option<State>,
    after: Option<State>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Gesture {
    Observed,
    Missed,
    Disabled,
    Blocked,
    Unavailable,
    NotRequested,
}

impl Gesture {
    fn label(self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::Missed => "not delivered",
            Self::Disabled => "disabled",
            Self::Blocked => "blocked by policy",
            Self::Unavailable => "target unavailable",
            Self::NotRequested => "not requested",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    disabled: bool,
    busy: bool,
    invalid: bool,
    pressed: Option<bool>,
    expanded: Option<bool>,
    checked: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Wheel {
    before: i32,
    after: i32,
    maximum: u32,
    delta: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Media {
    dark: bool,
    reduced: bool,
    overflow_px: u32,
    running: u32,
}

impl Trace {
    fn validate(&self, side: &Side) -> Result<()> {
        ensure!(
            self.v == 1
                && !self.browser.is_empty()
                && self.browser.len() <= 64
                && self
                    .browser
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'.')
                && self.focus.len() == side.tab_stops as usize
                && self.focus.iter().filter(|s| !s.visible).count()
                    == side.offscreen_stops as usize
                && self.pointer.selector.is_none() == (self.pointer.click == Gesture::NotRequested)
                && self
                    .pointer
                    .selector
                    .as_ref()
                    .is_none_or(|s| valid_selector(s))
                && matches!(self.wheel.delta, -240 | 0 | 240)
                && (self.wheel.delta == 0) == (self.wheel.maximum == 0),
            "Invalid Chromium action sequence"
        );
        Ok(())
    }

    fn media_matched(&self) -> bool {
        self.dark.dark && self.dark.reduced && !self.restored.dark && !self.restored.reduced
    }

    fn flags(&self, normal_overflow: u32, flags: &mut Vec<String>) {
        if self.pointer.hover == Gesture::Missed {
            flags.push("hover did not reach the control".into());
        }
        match self.pointer.click {
            Gesture::Missed => flags.push("click was not delivered".into()),
            Gesture::Unavailable => flags.push("selected control missing or ambiguous".into()),
            _ => {}
        }
        if self.wheel.delta != 0 && self.wheel.before == self.wheel.after {
            flags.push("wheel did not move the page".into());
        }
        if !self.media_matched() {
            flags.push("media preferences did not match".into());
        }
        if self.dark.overflow_px > normal_overflow {
            flags.push(format!(
                "{} px overflow in dark mode",
                self.dark.overflow_px
            ));
        }
    }

    fn describe(&self) -> String {
        let focused = self.focus.iter().filter(|s| s.keyboard).count();
        let pointer = &self.pointer;
        let mut steps = vec![
            format!(":focus-visible on {focused}/{} stops", self.focus.len()),
            format!("hover {}", pointer.hover.label()),
            format!("click {}", pointer.click.label()),
        ];
        if let (Some(a), Some(b)) = (&pointer.before, &pointer.after) {
            for (name, old, new) in [
                ("pressed", a.pressed, b.pressed),
                ("expanded", a.expanded, b.expanded),
                ("checked", a.checked, b.checked),
                ("busy", Some(a.busy), Some(b.busy)),
                ("disabled", Some(a.disabled), Some(b.disabled)),
                ("invalid", Some(a.invalid), Some(b.invalid)),
            ] {
                if let (Some(old), Some(new)) = (old, new)
                    && old != new
                {
                    steps.push(format!("{name} {old} → {new}"));
                }
            }
        }
        if self.wheel.maximum == 0 {
            steps.push("page fits vertically".into());
        } else {
            steps.push(format!(
                "wheel {} → {} px",
                self.wheel.before, self.wheel.after
            ));
        }
        if self.media_matched() {
            steps.push("dark and reduced motion set, light restored".into());
        }
        if self.dark.running > 0 {
            steps.push(format!(
                "{} running animations under Reduce",
                self.dark.running
            ));
        }
        steps.join(" · ")
    }
}

fn valid_selector(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

impl Side {
    fn flags(&self) -> Vec<String> {
        let mut flags = vec![];
        if self.overflow_px > 0 {
            flags.push(format!("{} px horizontal overflow", self.overflow_px));
        }
        for (n, kind) in [
            (self.broken_images, "broken image"),
            (self.console_errors, "console error"),
            (self.exceptions, "uncaught exception"),
            (self.offscreen_stops, "hidden or offscreen stop"),
        ] {
            if n > 0 {
                flags.push(format!("{n} {kind}{}", if n == 1 { "" } else { "s" }));
            }
        }
        if self.tab_stops == 0 && self.has_controls {
            flags.push("Tab missed visible controls".into());
        }
        if let Some(trace) = &self.trace {
            trace.flags(self.overflow_px, &mut flags);
        }
        flags
    }
}

fn describe(ids: &[String; 2], checks: &[View; 2]) -> Result<(String, usize)> {
    ensure!(
        ids.iter()
            .all(|id| id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit())),
        "Invalid visual revision"
    );
    let mut issues = 0;
    let mut lines = vec![format!(
        "Chromium · A {} on the left · B {} on the right",
        &ids[0][..10],
        &ids[1][..10]
    )];
    for (view, (name, width, height)) in checks.iter().zip(VIEWS) {
        lines.push(format!(
            "{} · {width} × {height}",
            if name == "desktop" {
                "Desktop"
            } else {
                "Mobile width"
            }
        ));
        for (side, label) in view.sides.iter().zip(["A", "B"]) {
            ensure!(
                (side.width, side.height) == (width, height)
                    && side.tab_stops <= 5
                    && side.offscreen_stops <= side.tab_stops,
                "Invalid visual measurement"
            );
            let flags = side.flags();
            issues += flags.len();
            let stops = side.tab_stops;
            lines.push(format!(
                "{label} · {stops} Tab stop{} · {}",
                if stops == 1 { "" } else { "s" },
                if flags.is_empty() {
                    "No flags".into()
                } else {
                    flags.join(", ")
                }
            ));
        }
        for (side, label) in view.sides.iter().zip(["A", "B"]) {
            if let Some(trace) = &side.trace {
                trace.validate(side)?;
                lines.push(format!("{label} · {}", trace.describe()));
            }
        }
        if view.unassigned_errors != 0 {
            issues += 1;
            lines.push(format!(
                "Errors without a known side · {}",
                view.unassigned_errors
            ));
        }
    }
    if let Some(trace) = &checks[0].sides[0].trace {
        lines.push(format!("Chromium {} · Stills precede the actions. Media checks measure browser preferences. Motion quality, focus styling and touch need manual review.", trace.browser));
    } else {
        lines.push("Checked horizontal overflow, broken images, console and script errors, and up to five Tab stops per side. Stills precede keyboard input. Motion, focus styling and touch need manual review.".into());
    }
    Ok((lines.join("\n"), issues))
}

// Bind each PNG to the complete pair, viewport and recorded measurements.
// Ownership stays with the private task directory, outside editable source.
fn fingerprint(path: &Path, ids: &[String; 2], check: &View, index: usize) -> Result<String> {
    let (name, width, height) = VIEWS[index];
    ensure!(
        path.is_absolute()
            && path.canonicalize()? == path
            && path
                .file_name()
                .is_some_and(|s| s == format!("{name}.png").as_str())
            && path.symlink_metadata()?.is_file(),
        "Expected a private visual capture"
    );
    let mut bytes = vec![];
    fs::File::open(path)?
        .take(MAX_PNG + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        (45..=MAX_PNG as usize).contains(&bytes.len())
            && bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
            && bytes[16..20] == (width * 2 + 48).to_be_bytes()
            && bytes[20..24] == (height + 54).to_be_bytes()
            && bytes.ends_with(b"IEND\xaeB\x60\x82"),
        "Invalid {name} PNG capture"
    );
    image_hash(ids, name, check, &bytes)
}

fn image_hash(ids: &[String; 2], name: &str, check: &View, bytes: &[u8]) -> Result<String> {
    let mut h = blake3::Hasher::new();
    h.update(&serde_json::to_vec(&(ids, name, check))?);
    h.update(bytes);
    Ok(h.finalize().to_hex().to_string())
}

impl Report {
    pub fn key(&self) -> String {
        format!("visual-{}-{}", self.hashes[0], self.hashes[1])
    }
    pub fn mark_stale(&mut self) {
        self.stale = true;
    }
    pub fn historical(&self) -> bool {
        self.stale
            || self
                .checks
                .iter()
                .any(|v| v.sides.iter().any(|s| s.trace.is_none()))
    }
    pub fn notes(&self, index: usize) -> Vec<String> {
        let view = &self.checks[index];
        let mut lines = vec![];
        for (side, label) in view.sides.iter().zip(["A", "B"]) {
            let mut flags = side.flags();
            if flags.is_empty() {
                flags.push("No flags".into());
            }
            lines.push(format!(
                "{label}  ·  {} Tab stops  ·  {}",
                side.tab_stops,
                flags.join(", ")
            ));
            if let Some(trace) = &side.trace {
                lines.push(trace.describe());
            }
        }
        if view.unassigned_errors > 0 {
            lines.push(format!("{} unassigned errors", view.unassigned_errors));
        }
        lines
    }
    /// Verify the actual bytes captured for the provider. A second open of
    /// the path would race an image replacement between validation and read.
    pub fn verify_image(&self, index: usize, path: &Path, bytes: &[u8]) -> Result<()> {
        ensure!(
            !self.stale
                && self
                    .images
                    .get(index)
                    .is_some_and(|expected| expected == path)
                && image_hash(&self.ids, VIEWS[index].0, &self.checks[index], bytes)?
                    == self.hashes[index],
            "Saved visual evidence changed before sending"
        );
        Ok(())
    }

    pub fn verify(&self, ids: &[String; 2]) -> Result<()> {
        ensure!(
            &self.ids == ids,
            "Visual report belongs to a different revision pair"
        );
        let (summary, issues) = describe(ids, &self.checks)?;
        ensure!(
            summary == self.summary && issues == self.issues,
            "Visual report changed"
        );
        for (i, path) in self.images.iter().enumerate() {
            ensure!(
                fingerprint(path, ids, &self.checks[i], i)? == self.hashes[i],
                "Visual evidence changed"
            );
        }
        Ok(())
    }
}

/// Chromium launches separate process groups. Run Node as PID 1 so Linux
/// closes the entire namespace if the bridge exits, including an abrupt
/// crash before the first event. This does not depend on observing any PID.
fn isolated_bridge(output: Option<&Path>) -> Result<Command> {
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.args([
        "--die-with-parent",
        "--unshare-pid",
        "--as-pid-1",
        "--unshare-ipc",
        "--ro-bind",
        "/",
        "/",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--dev-bind-try",
        "/dev/dri",
        "/dev/dri",
        "--tmpfs",
        "/dev/shm",
    ]);
    crate::privacy::browser_environment(&mut cmd);
    crate::privacy::isolate(&mut cmd, None, output)?;
    if let Some(dir) = output {
        let output = fs::File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)?;
        let meta = output.metadata()?;
        ensure!(
            dir.canonicalize()? == dir && meta.permissions().mode() & 0o077 == 0,
            "Expected a private Chromium evidence directory"
        );
        // Pin the only writable host directory through exec. Renaming or
        // swapping it after validation must never grant a new write target.
        let fd = output.as_raw_fd();
        ensure!(fd > 2, "Missing standard streams for browser isolation");
        cmd.arg("--bind-fd").arg(fd.to_string()).arg(dir);
        // SAFETY: the command owns output until spawn. Clear close-on-exec
        // only in the child using async-signal-safe fcntl. bwrap consumes it.
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(output.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    // Keep host temporary paths visible for trusted probes and X11. The
    // profile and sockets in TMPDIR vanish on namespace teardown.
    cmd.arg("--")
        .env("TMPDIR", "/dev/shm")
        .env_remove("NODE_OPTIONS")
        .env_remove("VK_DRIVER_FILES")
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    Ok(cmd)
}

pub(crate) fn bridge(output: Option<&Path>) -> Result<Child> {
    isolated_bridge(output)?
        .args(["node", "tools/browser/bridge.mjs"])
        .spawn()
        .context("Start the Chromium bridge. Install Bubblewrap and enable user namespaces.")
}

#[cfg(test)]
use std::os::fd::{FromRawFd, OwnedFd};

// Pin descendants in lifecycle tests to check the original processes even
// after exit. These handles are observation-only.
#[cfg(test)]
fn descendants(pid: u32) -> Vec<OwnedFd> {
    let mut pending = vec![pid];
    let mut known = std::collections::BTreeSet::from([pid]);
    let mut workers = Vec::new();
    while let Some(parent) = pending.pop() {
        let Ok(threads) = fs::read_dir(format!("/proc/{parent}/task")) else {
            continue;
        };
        for thread in threads.flatten() {
            let Ok(children) = fs::read_to_string(thread.path().join("children")) else {
                continue;
            };
            for child in children
                .split_whitespace()
                .filter_map(|s| s.parse::<u32>().ok())
            {
                if !known.insert(child) {
                    continue;
                }
                // SAFETY: Linux returns a new file descriptor on success.
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child, 0) };
                if fd < 0 {
                    continue;
                }
                // SAFETY: This is the only owner of the newly returned handle.
                let owned = unsafe { OwnedFd::from_raw_fd(fd as i32) };
                let actual = fs::read_to_string(format!("/proc/{child}/status"))
                    .ok()
                    .and_then(|s| {
                        s.lines()
                            .find_map(|line| line.strip_prefix("PPid:")?.trim().parse::<u32>().ok())
                    });
                if actual == Some(parent) {
                    workers.push(owned);
                    pending.push(child);
                }
            }
        }
    }
    workers
}

#[cfg(test)]
fn alive(pid: &OwnedFd) -> bool {
    let mut fd = libc::pollfd {
        fd: pid.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: the array has one valid pollfd, and the descriptor stays owned.
    unsafe { libc::poll(&mut fd, 1, 0) == 0 }
}

pub(crate) async fn shutdown(child: &mut Child) -> Result<()> {
    close_with_grace(child, Duration::from_secs(8)).await
}

async fn close_with_grace(child: &mut Child, grace: Duration) -> Result<()> {
    drop(child.stdin.take());
    // Prefer Playwright's own EOF handling. Bubblewrap's parent-death
    // signal covers a wedged bridge and cancellation of this future itself.
    match timeout(grace, child.wait()).await {
        Ok(status) => {
            status.context("Wait for Chromium bridge")?;
        }
        Err(_) => {
            timeout(Duration::from_secs(2), child.kill())
                .await
                .context("Chromium bridge did not exit after shutdown")?
                .context("Stop Chromium bridge")?;
        }
    }
    Ok(())
}

async fn run(preview: &mut Preview, config: Value, child: &mut Child) -> Result<[View; 2]> {
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{config}\n").as_bytes())
        .await?;
    let mut stdout = child.stdout.take().unwrap().take(32769);
    let mut data = vec![];
    let mut health = interval(Duration::from_secs(1));
    let read = stdout.read_to_end(&mut data);
    tokio::pin!(read);
    loop {
        tokio::select! {
            _ = health.tick() => preview.check()?,
            n = &mut read => {
                ensure!(n? <= 32768, "Visual report too large");
                break;
            }
        }
    }
    let status = child.wait().await?;
    let msg: Value = serde_json::from_slice(&data).context("No complete Chromium report")?;
    if msg["type"] == "error" {
        bail!(
            "{}",
            msg["message"]
                .as_str()
                .unwrap_or("Visual inspection failed")
        );
    }
    ensure!(
        status.success()
            && msg["v"] == 1
            && msg["type"] == "visual"
            && msg["ids"] == json!(preview.ids),
        "Incomplete or stale Chromium report"
    );
    preview.check()?;
    Ok(serde_json::from_value(msg["checks"].clone())?)
}

async fn measure(
    preview: &mut Preview,
    config: Value,
    child: &mut Child,
    cancel: impl Future,
) -> Result<[View; 2]> {
    let outcome = tokio::select! {
        biased;
        _ = cancel => Err(anyhow::anyhow!("Visual check stopped")),
        result = timeout(Duration::from_secs(180), run(preview, config, child)) =>
            result.context("Chromium inspection timed out").and_then(|v| v),
    };
    shutdown(child).await?;
    outcome
}

pub async fn inspect(
    preview: &mut Preview,
    config: &Value,
    evidence_dir: &Path,
    cancel: impl Future,
) -> Result<Report> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(evidence_dir)?;
    ensure!(
        evidence_dir.canonicalize()? == evidence_dir,
        "Expected an absolute private evidence directory"
    );
    let dir = tempfile::Builder::new()
        .prefix("visual-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(evidence_dir)?;
    // Only the trusted preview supplies origins and ids. Do not pass manual
    // review controls, CLI test probes, or a destination for pair.png.
    if !config["target"].is_null() {
        ensure!(
            config["target"].as_str().is_some_and(valid_selector),
            "Invalid visual target"
        );
    }
    let cfg = json!({
        "v": 1, "urls": preview.urls, "ids": preview.ids,
        "controller": preview.controller.url, "visual": dir.path(),
        "title": config["title"], "heading": config["heading"], "ready": config["ready"],
        "target":config["target"], "dark":config["dark"], "light":config["light"]
    });
    let mut child = bridge(Some(dir.path()))?;
    let checks = measure(preview, cfg, &mut child, cancel).await?;
    ensure!(
        checks.iter().all(|view| view
            .sides
            .iter()
            .all(|side| side.trace.as_ref().is_some_and(|trace| {
                trace.pointer.selector.as_deref() == config["target"].as_str()
                    && trace.theme_buttons == config["dark"].is_string()
            }))),
        "Incomplete Chromium interaction evidence"
    );
    let ids = preview.ids.clone();
    let (summary, issues) = describe(&ids, &checks)?;
    let images = VIEWS.map(|(name, _, _)| dir.path().join(format!("{name}.png")));
    let hashes = [
        fingerprint(&images[0], &ids, &checks[0], 0)?,
        fingerprint(&images[1], &ids, &checks[1], 1)?,
    ];
    let report = Report {
        ids,
        summary,
        issues,
        images,
        checks,
        hashes,
        stale: false,
    };
    // Persist only complete runs. An interrupted or rejected inspection drops
    // the whole scratch directory without affecting the last usable report.
    let _ = dir.keep();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{http::Server, project::Project, snapshot};

    mod lifecycle;

    #[tokio::test]
    async fn chromium_inspects_both_widths_and_binds_the_report_to_the_pair() -> Result<()> {
        let project = Project::demo();
        let mut preview = Preview::prepare(None, &project.items[0], "demo", None, |_| {}).await?;
        let html = [
            "<!doctype html><button>First</button><button>Second</button>",
            "<!doctype html><button style='opacity:0'>Hidden</button><div style='width:1400px'>Wide</div><script>console.error('private log')</script>",
        ];
        let a = Server::standalone(html[0].into()).await?;
        let b = Server::standalone(html[1].into()).await?;
        preview.urls = [a.url.clone(), b.url.clone()];
        preview.ids =
            html.map(|body| snapshot::hash(std::iter::once(("", false, body.as_bytes()))));
        preview.controller = Server::controller(&preview.urls).await?;
        let evidence = tempfile::tempdir()?;
        let cfg = json!({"title":"Sample", "probe":"/not/a/trusted/probe", "smoke":true});
        let report = inspect(
            &mut preview,
            &cfg,
            evidence.path(),
            std::future::pending::<()>(),
        )
        .await?;
        assert!(!evidence.path().join("pair.png").exists());
        assert!(report.summary.len() < 5000 && !report.summary.contains("private log"));
        assert_eq!(report.issues, 6);
        for view in &report.checks {
            let [a, b] = &view.sides;
            assert_eq!(a.tab_stops, 2);
            assert!(a.flags().is_empty());
            let pointer = &a.trace.as_ref().unwrap().pointer;
            assert_eq!(pointer.hover, Gesture::Observed);
            assert_eq!(pointer.click, Gesture::NotRequested);
            assert!(pointer.after.is_none());
            assert!(b.overflow_px > 0);
            assert_eq!(b.offscreen_stops, 1);
            assert_eq!(b.console_errors, 1);
        }
        let mut restored: Report = serde_json::from_slice(&serde_json::to_vec(&report)?)?;
        restored.verify(&preview.ids)?;
        let mut swapped = preview.ids.clone();
        swapped.swap(0, 1);
        assert!(restored.verify(&swapped).is_err());
        restored.summary.push_str(" Unverified addition");
        assert!(restored.verify(&preview.ids).is_err());
        let mut png = fs::read(&report.images[1])?;
        png[40] ^= 1;
        fs::write(&report.images[1], png)?;
        assert!(report.verify(&preview.ids).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn chromium_replays_a_private_target_and_reports_measured_changes() -> Result<()> {
        let project = Project::demo();
        let mut preview = Preview::prepare(None, &project.items[0], "demo", None, |_| {}).await?;
        // Desktop includes two distinct allowed controls. At mobile width both
        // become unsafe to click. The dark preference introduces real overflow.
        let controls = [
            r#"<button id="private-target" type="button" aria-pressed="false"
                onclick="this.setAttribute('aria-pressed','true')">Sensitive text</button>"#,
            r#"<input id="private-target" type="checkbox">"#,
        ];
        let html = controls.map(|control| {
            format!(
                r#"<!doctype html>
            <style>
                body {{ min-height:1800px }}
                @media (max-width:400px) and (prefers-color-scheme:dark) {{
                    #sentinel {{ width:620px; height:12px }}
                }}
            </style>
            {control}
            <button type="button" aria-label="Dark" onclick="this.ariaLabel =
                this.ariaLabel === 'Dark' ? 'Light' : 'Dark'">Theme</button>
            <div id="sentinel"></div>
            <script>
                requestAnimationFrame(() => {{
                    const target = document.querySelector('#private-target');
                    if (innerWidth <= 400) {{
                        if (target.tagName === 'BUTTON') target.type = 'submit';
                        else target.disabled = true;
                    }}
                    document.body.dataset.ready = 'yes';
                }});
            </script>"#
            )
        });
        let a = Server::standalone(html[0].clone()).await?;
        let b = Server::standalone(html[1].clone()).await?;
        preview.urls = [a.url.clone(), b.url.clone()];
        preview.ids =
            html.map(|body| snapshot::hash(std::iter::once(("", false, body.as_bytes()))));
        preview.controller = Server::controller(&preview.urls).await?;
        let evidence = tempfile::tempdir()?;
        let cfg = json!({
            "title": "Sample", "target": "#private-target", "ready": "body[data-ready]",
            "dark": "button[aria-label='Dark']", "light": "button[aria-label='Light']",
        });
        let mut report = inspect(
            &mut preview,
            &cfg,
            evidence.path(),
            std::future::pending::<()>(),
        )
        .await?;
        report.verify(&preview.ids)?;
        assert!(!report.historical());
        assert!(!report.summary.contains("private-target"));
        assert!(!report.summary.contains("Sensitive text"));
        assert!(report.summary.contains("pressed false → true"));
        assert!(report.summary.contains("checked false → true"));
        for (i, view) in report.checks.iter().enumerate() {
            for (j, side) in view.sides.iter().enumerate() {
                let trace = side.trace.as_ref().unwrap();
                assert!(trace.theme_buttons && trace.media_matched());
                assert!(trace.focus.iter().any(|stop| stop.keyboard));
                assert!(trace.wheel.after > trace.wheel.before, "{trace:?}");
                assert_eq!(trace.restored.overflow_px, 0);
                if i == 0 {
                    assert_eq!(trace.pointer.hover, Gesture::Observed);
                    assert_eq!(trace.pointer.click, Gesture::Observed);
                    assert_eq!(trace.dark.overflow_px, 0);
                } else {
                    assert_eq!(
                        trace.pointer.click,
                        if j == 0 {
                            Gesture::Blocked
                        } else {
                            Gesture::Disabled
                        }
                    );
                    assert!(trace.pointer.after.is_none());
                    assert!(trace.dark.overflow_px > 0, "mobile trace {j} was {trace:?}");
                }
            }
        }
        let key = report.key();
        report.mark_stale();
        assert_eq!(key, report.key());
        assert!(report.historical());
        report.verify(&preview.ids)?;
        // Changing private evidence must invalidate the fingerprint even when
        // the summary has not changed.
        let pointer = &mut report.checks[0].sides[0].trace.as_mut().unwrap().pointer;
        pointer.selector = Some("#another".into());
        assert!(report.verify(&preview.ids).is_err());
        // Recreate the exact stored format from the previous release.
        for (i, view) in report.checks.iter_mut().enumerate() {
            for side in &mut view.sides {
                side.trace = None;
            }
            report.hashes[i] = fingerprint(&report.images[i], &report.ids, view, i)?;
        }
        (report.summary, report.issues) = describe(&report.ids, &report.checks)?;
        let mut legacy = serde_json::to_value(report)?;
        legacy.as_object_mut().unwrap().remove("stale");
        assert!(legacy["checks"][0]["sides"][0].get("trace").is_none());
        let legacy: Report = serde_json::from_value(legacy)?;
        legacy.verify(&preview.ids)?;
        assert!(legacy.historical());
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_before_readiness_reaps_browser_and_bridge() -> Result<()> {
        let project = Project::demo();
        let mut preview = Preview::prepare(None, &project.items[0], "demo", None, |_| {}).await?;
        let evidence = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let cfg = json!({
            "v":1, "urls":preview.urls, "ids":preview.ids,
            "controller":preview.controller.url, "visual":evidence.path(),
            "title":"Sample", "ready":"#never-ready",
        });
        let mut child = bridge(Some(evidence.path()))?;
        let pid = child.id().unwrap();
        let mut pinned = vec![];
        let cancel = async {
            loop {
                pinned = descendants(pid);
                // Bubblewrap also owns the Node namespace leader. Wait for
                // the browser and at least one of its subprocesses.
                if pinned.len() >= 3 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let result = measure(
            &mut preview,
            cfg,
            &mut child,
            timeout(Duration::from_secs(12), cancel),
        )
        .await;
        assert_eq!(result.unwrap_err().to_string(), "Visual check stopped");
        assert!(child.id().is_none());
        assert!(!pinned.is_empty() && pinned.iter().all(|fd| !alive(fd)));
        assert_eq!(fs::read_dir(evidence.path())?.count(), 0);
        Ok(())
    }
}
