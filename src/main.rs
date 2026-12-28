extern crate gpui_kit as gpui;
mod checkout;
mod checks;
mod design;
mod engine;
mod extensions;
mod flow;
mod harness;
mod history;
mod http;
mod icons;
mod meter;
mod preview;
mod privacy;
mod project;
mod projects;
mod revision;
mod snapshot;
mod subscriptions;
mod ui;
mod uploads;
mod visual;
mod worker;
use anyhow::{Context, Result, bail, ensure};
use project::Project;
use std::{path::PathBuf, time::Instant};
use worker::{Event, Request};

fn main() -> Result<()> {
    let start = Instant::now();
    let mut args = std::env::args().skip(1);
    if args.len() == 1 {
        match std::env::args().nth(1).as_deref() {
            Some("--models") => return harness::list_models(),
            Some("--usage") => return subscriptions::report(),
            Some("--claude-status") => return subscriptions::record_statusline(),
            _ => {}
        }
    }
    let mut profile = PathBuf::from("mark.local.toml")
        .is_file()
        .then(|| PathBuf::from("mark.local.toml"));
    let (mut probe, mut item, mut base) = (None, None, 0usize);
    let mut verify = None;
    let mut folder = None;
    let mut explicit = false;
    let mut chat = false;
    let mut doctor = false;
    let (mut smoke, mut ui_smoke, mut list) = (false, false, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--demo" => {
                explicit = true;
                profile = None;
                folder = None;
            }
            "--project" => {
                explicit = true;
                profile = None;
                folder = Some(
                    PathBuf::from(args.next().context("Missing project directory")?)
                        .canonicalize()?,
                );
            }
            "--chat" => chat = true,
            "--doctor" => doctor = true,
            "--verify" => {
                verify = Some(match args.next().as_deref() {
                    Some("focused") => false,
                    Some("full") => true,
                    _ => bail!("Choose --verify focused or --verify full"),
                })
            }
            "--profile" => {
                explicit = true;
                folder = None;
                profile = Some(PathBuf::from(args.next().context("Missing TOML path")?));
            }
            "--probe" => {
                probe =
                    Some(PathBuf::from(args.next().context("Missing probe path")?).canonicalize()?)
            }
            "--item" => item = Some(args.next().context("Missing component slug")?),
            "--base" => base = args.next().context("Missing baseline number")?.parse()?,
            "--smoke" => smoke = true,
            "--ui-smoke" => ui_smoke = true,
            "--list" => list = true,
            "--help" | "-h" => {
                println!(
                    "mark [--demo | --project DIR | --profile FILE] [--doctor | --models | --usage | --claude-status] [--chat | --item SLUG] [--base N] [--list | --verify focused|full | --smoke [--probe FILE] | --ui-smoke]"
                );
                return Ok(());
            }
            _ => bail!("Unknown argument {arg}. See --help."),
        }
    }
    ensure!(
        (smoke as u8) + (ui_smoke as u8) + (list as u8) + (doctor as u8) + (verify.is_some() as u8)
            <= 1,
        "Select one run mode"
    );
    ensure!(
        smoke || probe.is_none(),
        "A trusted JS probe requires --smoke"
    );
    if let Some(root) = &folder {
        profile = projects::default_profile(root);
    }
    if doctor {
        ensure!(!chat, "Use --doctor separately from --chat");
        let config = profile
            .map(|file| -> Result<_> {
                let contents = std::fs::read_to_string(&file)
                    .with_context(|| format!("Read {}", file.display()))?;
                Ok(toml::from_str::<project::Profile>(&contents)?.agents)
            })
            .transpose()?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let mut ok = true;
        for p in harness::Provider::ALL {
            // OpenCode is optional until a profile names one of its models.
            if p == harness::Provider::OpenCode
                && config.as_ref().is_none_or(|c| c.opencode_model.is_empty())
            {
                continue;
            }
            match rt.block_on(harness::discover(p, config.as_ref())) {
                Ok(summary) => println!("{summary}"),
                Err(e) => {
                    ok = false;
                    eprintln!("{p:?} unavailable · {e:#}");
                }
            }
        }
        ensure!(ok, "Some providers unavailable");
        return Ok(());
    }
    let desktop = !smoke && !ui_smoke && !list && verify.is_none();
    if desktop && !explicit {
        profile = projects::implicit_profile(profile);
    }
    let mut reopened = None;
    // Never auto-load a profile supplied by a newly selected repository.
    if desktop && (!explicit && profile.is_none() || folder.is_some()) {
        let saved = projects::list()?;
        if let Some(last) = saved.iter().find(|e| {
            folder.as_ref().map_or_else(
                || e.root.is_dir() && e.profile.as_ref().is_none_or(|p| p.is_file()),
                |root| root == &e.root,
            )
        }) {
            if last.profile.is_some() {
                reopened = Some(last.open()?);
            }
            profile = last.profile.clone().or(profile);
            folder = Some(last.root.clone());
        }
    }
    let mut project = if let Some(project) = reopened {
        project
    } else if let Some(file) = profile.as_ref() {
        let project = Project::load(file)?;
        if let Some(root) = &folder {
            ensure!(
                project.profile.as_ref().is_some_and(|p| &p.root == root),
                "A saved profile changed its project folder. Reopen the profile explicitly."
            );
        }
        project
    } else if let Some(dir) = folder {
        Project::folder(&dir)?
    } else {
        Project::demo()
    };
    ensure!(
        !chat
            || (item.is_none() && !smoke && !list && verify.is_none() && project.profile.is_some()),
        "Use --chat with a project and no item or batch command"
    );
    if list {
        for i in project.items {
            println!("{}\t{}\t{}", i.slug, i.title, i.group)
        }
        return Ok(());
    }
    let open_chat =
        chat || (item.is_none() && project.profile.is_some() && !smoke && verify.is_none());
    if desktop && project.profile.is_some() {
        engine::Engine::restore_chats(&mut project)?;
    }
    let index = if open_chat {
        project.push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))?
    } else {
        let initial = item
            .as_deref()
            .or_else(|| project.profile.as_ref().map(|p| p.initial.as_str()))
            .unwrap_or("signal");
        project
            .components()
            .find(|i| project.items[*i].slug == initial)
            .or_else(|| {
                if item.is_none() {
                    project.components().next()
                } else {
                    None
                }
            })
            .context("Unknown or unavailable component. See --list.")?
    };
    let initial = project.items[index].slug.as_str();
    ensure!(base < project.bases.len(), "Unknown baseline");
    if let Some(full) = verify {
        let profile = project
            .profile
            .as_ref()
            .context("Select a project profile to verify")?;
        let cache = history::private_dir("XDG_CACHE_HOME", ".cache")?;
        let tmp = tempfile::Builder::new()
            .prefix("checks-")
            .tempdir_in(cache)?;
        let dest = tmp.path().join("tree");
        let id = snapshot::capture(&profile.root, None, &dest)?;
        println!("{} · {} · {}", project.name(), initial, &id[..10]);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            use tokio::signal::unix::{SignalKind, signal};
            let mut interrupt = signal(SignalKind::interrupt())?;
            let mut terminate = signal(SignalKind::terminate())?;
            let mut hangup = signal(SignalKind::hangup())?;
            let checks = checks::run(&profile.checks, &dest, initial, full, |s| {
                println!("{:6.2}s  {s}", start.elapsed().as_secs_f32())
            });
            tokio::select! {
                result=checks=>result,
                _=interrupt.recv()=>bail!("Checks interrupted"),
                _=terminate.recv()=>bail!("Checks terminated"),
                _=hangup.recv()=>bail!("Checks stopped on hangup"),
            }
        })?;
        println!(
            "{:6.2}s  Checks passed in disposable copy",
            start.elapsed().as_secs_f32()
        );
        return Ok(());
    }
    let entry = if desktop && project.profile.is_some() {
        Some(projects::Entry::from_project(&project, profile)?)
    } else {
        None
    };
    let (tx, rx, thread) = worker::start(project.clone(), smoke || ui_smoke, probe)?;
    let result = if smoke {
        println!(
            "{}  ·  {} items  ·  {}",
            project.name(),
            project.items.len(),
            project.items[index].title
        );
        tx.send(Request::Start(index, base)).ok();
        let mut passed = false;
        loop {
            let Ok(event) = rx.recv_blocking() else {
                break Err(anyhow::anyhow!("Worker exited"));
            };
            print!("{:6.2}s  ", start.elapsed().as_secs_f32());
            match event {
                Event::Interrupted => break Err(anyhow::anyhow!("Review interrupted")),
                Event::Progress(s) => println!("{s}"),
                Event::Live(ids) => println!("Ready  ·  {} / {}", &ids[0][..10], &ids[1][..10]),
                Event::Passed => {
                    passed = true;
                    println!("PASS  ·  revision and note verified")
                }
                Event::History(_, _) => println!("Recorded test note in memory"),
                Event::Models(..)
                | Event::Connect(..)
                | Event::Subscriptions(..)
                | Event::Workspace { .. }
                | Event::Replies(_)
                | Event::GoalCommitted(..)
                | Event::GoalHistory(..)
                | Event::GoalDrafts(_)
                | Event::Unsent(..)
                | Event::Names(_)
                | Event::Restored(..)
                | Event::Flow(..)
                | Event::Evicted(_)
                | Event::Results(..)
                | Event::Diff(..)
                | Event::Evidence(..)
                | Event::Checkout(..)
                | Event::Submitted(..)
                | Event::Saved(..) => {
                    continue;
                }
                Event::Failed(s) | Event::SaveFailed(s) => break Err(anyhow::anyhow!(s)),
                Event::Stopped => {
                    println!("Stopped");
                    break if passed {
                        Ok(())
                    } else {
                        Err(anyhow::anyhow!("Incomplete smoke test"))
                    };
                }
            }
        }
    } else {
        ui::launch(project, index, base, tx.clone(), rx, ui_smoke, entry)
    };
    let _ = tx.send(Request::Quit);
    thread
        .join()
        .map_err(|_| anyhow::anyhow!("Review worker exited unexpectedly"))?;
    result
}

#[cfg(test)]
mod tests;
