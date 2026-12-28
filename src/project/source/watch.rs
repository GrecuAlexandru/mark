//! A source index needs only a dirty bit. Queue no filenames or source data.
//! Watches follow the same bounded, ignore-aware walk as the index.
use notify::{Config, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_DIRS: usize = 2048;

pub(super) struct Watch {
    watcher: RecommendedWatcher,
    changed: Arc<AtomicBool>,
    dirs: usize,
}

impl Watch {
    pub(super) fn open(root: &Path, info: &Path) -> Option<Self> {
        let changed = Arc::new(AtomicBool::new(false));
        let dirty = changed.clone();
        let watcher = RecommendedWatcher::new(
            // An error or overflow also requires a fresh walk.
            move |_: notify::Result<notify::Event>| dirty.store(true, Ordering::Release),
            Config::default()
                .with_follow_symlinks(false)
                .with_event_kinds(EventKindMask::CORE),
        )
        .ok()?;
        let mut monitor = Self {
            watcher,
            changed,
            dirs: 0,
        };
        if !monitor.add(root) || (info.is_dir() && !monitor.add(info)) {
            return None;
        }
        Some(monitor)
    }

    pub(super) fn add(&mut self, path: &Path) -> bool {
        self.dirs += 1;
        self.dirs <= MAX_DIRS
            && path.canonicalize().is_ok_and(|canonical| canonical == path)
            && self
                .watcher
                .watch(path, RecursiveMode::NonRecursive)
                .is_ok()
    }

    pub(super) fn changed(&self) -> bool {
        self.changed.load(Ordering::Acquire)
    }
}
