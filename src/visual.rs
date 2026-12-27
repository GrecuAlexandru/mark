//! Local Chromium measurements and captures. Sending a report is a separate
//! owner action. No browser scripts or file names come from a model.
use crate::preview::Preview;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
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
        if view.unassigned_errors != 0 {
            issues += 1;
            lines.push(format!(
                "Errors without a known side · {}",
                view.unassigned_errors
            ));
        }
    }
    lines.push("Checked horizontal overflow, broken images, console and script errors, and up to five Tab stops per side. Stills precede keyboard input. Motion, focus styling and touch need manual review.".into());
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
    let mut h = blake3::Hasher::new();
    h.update(&serde_json::to_vec(&(ids, name, check))?);
    h.update(&bytes);
    Ok(h.finalize().to_hex().to_string())
}

impl Report {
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
        }
        if view.unassigned_errors > 0 {
            lines.push(format!("{} unassigned errors", view.unassigned_errors));
        }
        lines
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

// Closing stdin tells the bridge to close Chromium, including its disposable
// profile. Give that cleanup time to finish even if the caller cancels a job.
struct Bridge(Option<Child>);
impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take()
            && child.id().is_some()
        {
            drop(child.stdin.take());
            tokio::spawn(async move {
                if timeout(Duration::from_secs(8), child.wait()).await.is_err() {
                    let _ = child.kill().await;
                }
            });
        }
    }
}

async fn run(preview: &mut Preview, config: Value) -> Result<[View; 2]> {
    let child = Command::new("node")
        .arg("tools/browser/bridge.mjs")
        .env("TMPDIR", "/tmp")
        .env_remove("NODE_OPTIONS")
        .env_remove("VK_DRIVER_FILES")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("Start Mark's Chromium bridge")?;
    let mut bridge = Bridge(Some(child));
    let child = bridge.0.as_mut().unwrap();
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

pub async fn inspect(preview: &mut Preview, config: &Value, evidence_dir: &Path) -> Result<Report> {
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
    let cfg = json!({
        "v": 1, "urls": preview.urls, "ids": preview.ids,
        "controller": preview.controller.url, "visual": dir.path(),
        "title": config["title"], "heading": config["heading"], "ready": config["ready"]
    });
    let checks = timeout(Duration::from_secs(180), run(preview, cfg))
        .await
        .context("Chromium inspection timed out")??;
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
        let report = inspect(&mut preview, &cfg, evidence.path()).await?;
        assert!(!evidence.path().join("pair.png").exists());
        assert!(report.summary.len() < 5000 && !report.summary.contains("private log"));
        assert_eq!(report.issues, 6);
        for view in &report.checks {
            let [a, b] = &view.sides;
            assert_eq!(a.tab_stops, 2);
            assert!(a.flags().is_empty());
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
}
