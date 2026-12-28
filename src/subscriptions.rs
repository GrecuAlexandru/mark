//! Only the normalized counters and reset times go to disk. Never store a
//! provider envelope, credentials, the status line's prompt or local paths.
use crate::{
    harness::{self, Limit, Provider},
    history,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Report only an explicit client restriction. A visible percentage or a
/// reset timestamp cannot prove whether the account can run a new request.
pub fn restriction(limit: &Limit) -> Option<&'static str> {
    match limit.status.as_str() {
        "included_usage_unavailable" => Some("Included usage unavailable"),
        "spend_control_reached" => Some("Spend limit reached"),
        "workspace_owner_credits_depleted" | "workspace_member_credits_depleted" => {
            Some("Workspace credits depleted")
        }
        "workspace_owner_usage_limit_reached" | "workspace_member_usage_limit_reached" => {
            Some("Workspace usage limit reached")
        }
        "rate_limit_reached" | "rejected" => Some("Usage limit reached"),
        _ => None,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reading {
    pub value: Limit,
    pub at: i64,
}

impl Reading {
    fn valid(&self, time: i64) -> bool {
        self.at <= time + 60
            && time.saturating_sub(self.at) < 86400 * 7
            && Self::usable(&self.value, time)
    }
    pub fn usable(value: &Limit, time: i64) -> bool {
        // Codex RateLimitWindow::used_percent explicitly allows overages.
        // Its app-server wire field is an i32. Other clients use 0–100.
        let maximum = match value.provider {
            Provider::Codex => f64::from(i32::MAX),
            Provider::Claude | Provider::OpenCode => 100.,
        };
        value.resets_at.is_none_or(|t| t > time)
            && value
                .used_percent
                .is_none_or(|p| (0.0..=maximum).contains(&p))
            && (value.used_percent.is_some() || !value.status.trim().is_empty())
            && value
                .account
                .as_ref()
                .is_none_or(|id| !id.is_empty() && id.len() <= 128)
            && value.label.len() <= 96
            && value.status.len() <= 96
    }
    pub fn stale(&self, time: i64) -> bool {
        time.saturating_sub(self.at) > 900
    }
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Book(pub Vec<Reading>);
impl Book {
    pub(crate) const MAX_WINDOWS: usize = 64;

    pub fn merge(&mut self, values: Vec<Reading>, time: i64) {
        self.0.retain(|v| v.valid(time));
        for v in values.into_iter().filter(|v| v.valid(time)) {
            if let Some(old) = self.0.iter_mut().find(|other| {
                other.value.provider == v.value.provider
                    && other.value.account == v.value.account
                    && other.value.window_minutes == v.value.window_minutes
                    && other.value.label == v.value.label
            }) {
                if old.at <= v.at {
                    *old = v;
                }
            } else {
                if self.0.len() >= Self::MAX_WINDOWS
                    && let Some((oldest, row)) = self.0.iter().enumerate().min_by_key(|(_, r)| r.at)
                {
                    if row.at > v.at {
                        continue;
                    }
                    self.0.swap_remove(oldest);
                }
                self.0.push(v);
            }
        }
        self.0.sort_by_key(|r| {
            (
                r.value.label != format!("{:?}", r.value.provider),
                r.value.window_minutes.unwrap_or(u64::MAX),
            )
        });
    }
    pub fn for_account<'a>(
        &'a self,
        p: Provider,
        account: Option<&'a str>,
        time: i64,
    ) -> impl Iterator<Item = &'a Reading> {
        self.0.iter().filter(move |r| {
            r.value.provider == p && r.value.account.as_deref() == account && r.valid(time)
        })
    }
    pub fn ingest(&mut self, values: Vec<Limit>, time: i64) {
        self.merge(
            values
                .into_iter()
                .map(|value| Reading { value, at: time })
                .collect(),
            time,
        );
    }
    fn read(path: &Path) -> Result<Self> {
        let file = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path.join("usage.json"))
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        ensure!(file.metadata()?.is_file(), "Expected a usage file");
        let saved: Self = serde_json::from_reader(file.take(65536))?;
        let mut book = Self::default();
        book.merge(saved.0, now());
        Ok(book)
    }
    pub fn load() -> Self {
        history::private_dir("XDG_STATE_HOME", ".local/state")
            .and_then(|path| Self::read(&path))
            .unwrap_or_default()
    }
    fn write(&self, path: &Path) -> Result<()> {
        let guard = File::open(path)?;
        guard.lock()?;
        let mut all = Self::read(path).unwrap_or_default();
        all.merge(self.0.clone(), now());
        let mut tmp = NamedTempFile::new_in(path)?;
        serde_json::to_writer(&mut tmp, &all)?;
        tmp.persist(path.join("usage.json"))?;
        Ok(())
    }
    pub fn save(&self) -> Result<()> {
        self.write(&history::private_dir("XDG_STATE_HOME", ".local/state")?)
    }
}

fn statusline(data: &serde_json::Value) -> Vec<Limit> {
    [("five_hour", 300), ("seven_day", 10080)]
        .into_iter()
        .filter_map(|(name, minutes)| {
            let window = &data["rate_limits"][name];
            let pct = window["used_percentage"].as_f64()?;
            if !(0.0..=100.0).contains(&pct) {
                return None;
            }
            Some(Limit {
                account: None,
                provider: Provider::Claude,
                window_minutes: Some(minutes),
                label: "Claude".into(),
                used_percent: Some(pct),
                resets_at: window["resets_at"].as_i64(),
                status: String::new(),
            })
        })
        .collect()
}

/// Opt-in sidecar for users who already run the official Claude status line.
pub fn record_statusline() -> Result<()> {
    let v: serde_json::Value = serde_json::from_reader(std::io::stdin().lock().take(1024 * 1024))
        .context("Expected Claude status line JSON on stdin")?;
    let values = statusline(&v);
    if !values.is_empty() {
        let mut fresh = Book::default();
        fresh.ingest(values, now());
        fresh.save()?;
    }
    Ok(())
}

pub fn report() -> Result<()> {
    // A cached window cannot be attributed to whoever is signed in now
    // without fresh identification from that client's response.
    let mut book = Book::default();
    let mut accounts: [Option<String>; Provider::ALL.len()] = Default::default();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let read = harness::subscription_limits;
    let (a, b, c) = rt.block_on(async {
        tokio::join!(
            read(Provider::Codex),
            read(Provider::Claude),
            read(Provider::OpenCode)
        )
    });
    for (p, result) in Provider::ALL.into_iter().zip([a, b, c]) {
        match result {
            Ok(rows) => {
                accounts[p.slot()] = rows.first().and_then(|row| row.account.clone());
                book.ingest(rows, now());
            }
            Err(e) => eprintln!("{p:?} · Live usage unavailable · {e:#}"),
        }
    }
    let mut bound = book.clone();
    bound.0.retain(|row| row.value.account.is_some());
    if !bound.0.is_empty() {
        bound.save()?;
    }
    for p in Provider::ALL {
        let mut rows = book
            .for_account(p, accounts[p.slot()].as_deref(), now())
            .peekable();
        if rows.peek().is_none() {
            println!("{p:?} · no current report");
            if p == Provider::Claude {
                for row in Book::load().for_account(Provider::Claude, None, now()) {
                    if let Some(pct) = row.value.used_percent {
                        println!(
                            "Claude · cached without account verification · {} · {pct:.1}% used · {}s ago · {}",
                            window(&row.value),
                            now().saturating_sub(row.at),
                            reset(&row.value, now())
                        );
                    }
                }
            }
        }
        for row in rows {
            let item = &row.value;
            let pct = match (item.used_percent, restriction(item)) {
                (Some(n), Some(reason)) => format!("{n:.1}% used · {reason}"),
                (Some(n), None) => format!("{n:.1}% used"),
                (None, Some(reason)) => reason.into(),
                (None, None) => item.status.clone(),
            };
            let age = now().saturating_sub(row.at);
            println!(
                "{} · {} · {} · {}s ago · {}",
                item.label,
                window(item),
                pct,
                age,
                reset(item, now())
            );
        }
    }
    ensure!(!book.0.is_empty(), "No provider returned a fresh report");
    Ok(())
}

pub fn window(limit: &Limit) -> String {
    match limit.window_minutes {
        Some(0) | None => "Plan".into(),
        Some(n) if n % 1440 == 0 => format!("{}d", n / 1440),
        Some(n) if n % 60 == 0 => format!("{}h", n / 60),
        Some(n) => format!("{n}m"),
    }
}

pub fn reset(limit: &Limit, time: i64) -> String {
    match limit.resets_at.map(|t| t.saturating_sub(time)) {
        Some(s) if s >= 86400 => format!("Resets in {}d {}h", s / 86400, (s % 86400) / 3600),
        Some(s) if s >= 3600 => format!("Resets in {}h {}m", s / 3600, (s % 3600) / 60),
        Some(s) if s > 0 => format!("Resets in {}m", (s + 59) / 60),
        Some(_) => "Awaiting update".into(),
        None => "Reset unknown".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_overage_replaces_the_old_report_and_survives_reload() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let time = now();
        let mut book = Book::default();
        let mut report = Limit {
            provider: Provider::Codex,
            account: Some("example".into()),
            label: "Codex".into(),
            window_minutes: Some(300),
            used_percent: Some(95.),
            resets_at: Some(time + 600),
            status: String::new(),
        };
        book.ingest(vec![report.clone()], time - 60);
        report.used_percent = Some(103.);
        book.ingest(vec![report.clone()], time);
        book.write(dir.path())?;
        let saved = Book::read(dir.path())?;
        assert_eq!(saved.0.len(), 1);
        assert_eq!(saved.0[0].value, report);
        assert!(!Reading::usable(&report, time + 600));
        report.provider = Provider::Claude;
        assert!(!Reading::usable(&report, time));
        report.provider = Provider::Codex;
        for invalid in [-1., f64::NAN, f64::INFINITY, f64::from(i32::MAX) + 1.] {
            report.used_percent = Some(invalid);
            assert!(!Reading::usable(&report, time));
        }
        Ok(())
    }

    #[test]
    fn only_status_line_quotas_survive_and_expired_windows_disappear() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let time = now();
        let data = serde_json::json!({"cwd":"/private","prompt":"sensitive","rate_limits":{"five_hour":{"used_percentage":36,"resets_at":time+60},"seven_day":{"used_percentage":89.4,"resets_at":time+9000}}});
        let mut book = Book::default();
        book.ingest(statusline(&data), time);
        book.write(dir.path())?;
        let source = std::fs::read_to_string(dir.path().join("usage.json"))?;
        assert!(!source.contains("sensitive") && !source.contains("/private"));
        let mut restored = Book::read(dir.path())?;
        restored.ingest(statusline(&data), time - 1);
        assert_eq!(restored.0.len(), 2);
        assert_eq!(restored.0[0].at, time);
        assert_eq!(
            restored
                .for_account(Provider::Claude, None, time + 61)
                .count(),
            1
        );
        assert_eq!(
            restored
                .for_account(Provider::Claude, None, time + 9000)
                .count(),
            0
        );
        assert_eq!(restored.for_account(Provider::Codex, None, time).count(), 0);
        Ok(())
    }

    #[test]
    fn quota_windows_do_not_cross_logins_or_adopt_unbound_legacy_data() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let time = now();
        let mut book = Book::default();
        for (account, percent) in [(Some("one"), 80.), (Some("two"), 3.), (None, 42.)] {
            let mut rows = statusline(
                &serde_json::json!({"rate_limits":{"five_hour":{"used_percentage":percent}}}),
            );
            rows[0].account = account.map(str::to_owned);
            book.ingest(rows, time);
        }
        book.write(dir.path())?;
        let read = Book::read(dir.path())?;
        for (account, percent) in [(Some("one"), 80.), (Some("two"), 3.), (None, 42.)] {
            let mut rows = read.for_account(Provider::Claude, account, time);
            assert_eq!(rows.next().unwrap().value.used_percent, Some(percent));
            assert!(rows.next().is_none());
        }
        Ok(())
    }
}
