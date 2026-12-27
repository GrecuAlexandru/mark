//! Present a run of simple read-only operations as one disclosure. These
//! labels only affect presentation. Never execute, split or replay a command.
use super::{Line, activity_status, count_label};
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Action<'a> {
    Read(&'a str),
    Search,
    Listing,
}

pub(super) fn command_title(command: &str) -> &str {
    // The full unmodified shell command is still available in the disclosure.
    for prefix in [
        "/bin/bash -lc ",
        "/bin/sh -c ",
        "/bin/zsh -lc ",
        "bash -lc ",
        "sh -c ",
        "zsh -lc ",
    ] {
        if let Some(script) = command.strip_prefix(prefix) {
            for quote in ['\'', '"'] {
                if let Some(body) = script
                    .strip_prefix(quote)
                    .and_then(|s| s.strip_suffix(quote))
                    && !body.contains(quote)
                {
                    return body;
                }
            }
        }
    }
    command
}

pub(super) fn action(line: &Line) -> Option<Action<'_>> {
    // Leave failures, denials, interrupted tools and requests waiting for a
    // decision visible at the top level, even inside a long run of searches.
    if !matches!(
        activity_status(&line.status).0,
        "Done" | "Running" | "Starting"
    ) {
        return None;
    }
    let title = line.title.trim();
    let (verb, target) = title.split_once(' ').unwrap_or((title, ""));
    match line.kind.as_str() {
        "read" => Some(Action::Read(title)),
        "search" => Some(Action::Search),
        "list" => Some(Action::Listing),
        "tool" | "file" if !target.is_empty() => match verb {
            "Read" => Some(Action::Read(target)),
            "Search" | "Grep" | "Glob" | "WebSearch" => Some(Action::Search),
            _ => None,
        },
        "command" => simple_read(command_title(title)),
        _ => None,
    }
}

fn simple_read(script: &str) -> Option<Action<'_>> {
    if script.contains(['\n', '\r', ';', '|', '&', '<', '>', '$', '`', '\\']) {
        return None;
    }
    let mut parts = script.split_whitespace();
    let program = parts.next()?;
    let rest = parts.collect::<Vec<_>>();
    let file = match (program, rest.as_slice()) {
        ("ls", []) => return Some(Action::Listing),
        ("ls", [_]) => return Some(Action::Listing),
        ("rg" | "grep" | "git", args)
            if !args.is_empty()
                && (program != "git" || args[0] == "grep")
                && !args.iter().any(|arg| arg.starts_with("--pre")) =>
        {
            return Some(Action::Search);
        }
        ("cat" | "head" | "tail" | "less", [path]) => *path,
        ("head" | "tail", ["-n", n, path]) if n.parse::<u32>().is_ok() => *path,
        ("sed", ["-n", range, path])
            if range
                .trim_matches(['\'', '"'])
                .strip_suffix('p')
                .is_some_and(|s| {
                    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b',')
                }) =>
        {
            *path
        }
        _ => return None,
    };
    let path = file.trim_matches(['\'', '"']);
    (!path.is_empty() && !path.starts_with('-') && !path.contains(['*', '?', '[', '{']))
        .then_some(Action::Read(path))
}

pub(super) fn summary(group: &[&Line]) -> String {
    let mut files = HashSet::new();
    let mut searches = 0;
    let mut listings = 0;
    let mut active = false;
    for line in group {
        match action(line) {
            Some(Action::Read(path)) => {
                files.insert(path);
            }
            Some(Action::Search) => searches += 1,
            Some(Action::Listing) => listings += 1,
            None => continue,
        }
        active |= activity_status(&line.status).0 != "Done";
    }
    let mut parts = Vec::new();
    if !files.is_empty() {
        parts.push(count_label(files.len(), "file"));
    }
    if searches > 0 {
        parts.push(if searches == 1 {
            "1 search".to_owned()
        } else {
            format!("{searches} searches")
        });
    }
    if listings > 0 {
        parts.push(count_label(listings, "listing"));
    }
    let verb = if active { "Exploring" } else { "Explored" };
    format!("{verb} {}", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn line(kind: &str, title: &str) -> Line {
        Line {
            kind: kind.into(),
            title: title.into(),
            status: "done".into(),
            ..Default::default()
        }
    }

    #[test]
    fn search_summary_counts_files_once_and_preserves_every_operation() {
        let a = line("file", "Read src/main.rs");
        let b = line("command", "sed -n '90,140p' src/main.rs");
        let c = line("command", "/bin/bash -lc 'cat Cargo.toml'");
        let d = line("tool", "Grep Hello");
        let mut e = line("command", "rg -n init");
        assert_eq!(
            summary(&[&a, &b, &c, &d, &e]),
            "Explored 2 files, 2 searches"
        );
        e.status = "running".into();
        assert_eq!(summary(&[&a, &e]), "Exploring 1 file, 1 search");
    }

    #[test]
    fn writes_failures_and_compound_commands_stay_separate() {
        for script in [
            "sed -i s/a/b/ src/lib.rs",
            "cat file > other",
            "cat a && run",
            "rg key; pnpm install",
            "pnpm test",
            "cat a b",
            "rg --pre helper pattern",
        ] {
            assert_eq!(action(&line("command", script)), None);
        }
        let mut failed = line("file", "Read src/lib.rs");
        failed.status = "failed · Exit 1".into();
        assert_eq!(action(&failed), None);
        assert_eq!(action(&line("file", "Edit src/lib.rs")), None);
        assert_eq!(action(&line("assistant", "Read src/lib.rs")), None);
    }
}
