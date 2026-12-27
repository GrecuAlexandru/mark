//! Catalog refresh only reads metadata. Never import or execute project code.
use super::{Item, Profile, slug_ok};
use crate::snapshot::{Dir, LIMIT};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path},
};

impl Profile {
    pub fn read_inventory(&self) -> Result<Vec<Item>> {
        if self.inventory.as_os_str().is_empty() {
            return Ok(Vec::new());
        }
        let root = Dir::open(&self.root)?;
        let mut budget = LIMIT;
        let catalog = &self.inventory;
        let source = read(&root, catalog, &mut budget)
            .with_context(|| format!("Read inventory {}", catalog.display()))?;
        let mut items: Vec<Item> = if catalog.extension().is_some_and(|ext| ext == "json") {
            serde_json::from_str(&source).context("Invalid JSON inventory")?
        } else {
            let dir = catalog.parent().context("Missing inventory directory")?;
            let mut rows = Vec::new();
            for path in imports(&source)? {
                let file = dir.join(path);
                let source = read(&root, &file, &mut budget)
                    .with_context(|| format!("Read {}", file.display()))?;
                if let Some(item) = declaration(&source)
                    .with_context(|| format!("Invalid metadata in {}", file.display()))?
                {
                    rows.push(item);
                }
            }
            rows
        };
        let mut seen = HashSet::new();
        for item in &items {
            ensure!(slug_ok(&item.slug), "Invalid inventory identifier");
            ensure!(
                !item.title.trim().is_empty(),
                "Missing title for {}",
                item.slug
            );
            ensure!(
                seen.insert(&item.slug),
                "Duplicate inventory entry {}",
                item.slug
            );
        }
        if let Some(references) = &self.references {
            let source = read(&root, &references.path, &mut budget)
                .with_context(|| format!("Read reference map {}", references.path.display()))?;
            references
                .attach(&source, &mut items)
                .context("Invalid reference map")?;
        }
        items.sort_by_cached_key(Item::order);
        Ok(items)
    }
}

// Revalidate on every refresh. A catalog, an item file or any of their
// ancestors may have been replaced while Mark was open.
fn read(root: &Dir, path: &Path, budget: &mut usize) -> Result<String> {
    // An explicitly configured inventory can live in a generated directory
    // omitted from draft snapshots. Only its path containment matters here.
    let mut parent = Dir(root.0.try_clone()?);
    let mut parts = path
        .components()
        .filter(|c| *c != Component::CurDir)
        .peekable();
    let file = loop {
        let Some(Component::Normal(part)) = parts.next() else {
            bail!("Inventory paths must stay inside the project");
        };
        let child = parent.at(part.to_str().context("Expected a UTF-8 inventory path")?);
        if parts.peek().is_none() {
            break child;
        }
        parent = Dir::open(&child)?;
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(file)?;
    ensure!(
        file.metadata()?.is_file(),
        "Expected a regular inventory file"
    );
    let mut source = String::new();
    file.take(*budget as u64 + 1).read_to_string(&mut source)?;
    *budget = budget
        .checked_sub(source.len())
        .context("Inventory exceeds the source limit")?;
    Ok(source)
}

// The TypeScript adapter recognizes static import declarations and literal
// properties. It skips comments and quoted material, including example code.
pub(super) fn tokens(mut source: &str) -> Result<Vec<&str>> {
    let mut out = Vec::new();
    let mut delimiters = Vec::new();
    while !source.is_empty() {
        source = source.trim_start();
        if let Some(comment) = source.strip_prefix("//") {
            source = comment.split_once('\n').map_or("", |(_, tail)| tail);
            continue;
        }
        if let Some(comment) = source.strip_prefix("/*") {
            source = comment
                .split_once("*/")
                .context("Unclosed catalog comment")?
                .1;
            continue;
        }
        let Some(first) = source.chars().next() else {
            break;
        };
        let length = if matches!(first, '"' | '\'' | '`') {
            let mut chars = source.char_indices().skip(1);
            loop {
                let (at, ch) = chars
                    .next()
                    .context("Unclosed string in catalog metadata")?;
                if ch == first {
                    break at + 1;
                }
                if ch == '\\' {
                    chars.next();
                }
            }
        } else {
            let word = source
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$'))
                .count();
            word.max(first.len_utf8())
        };
        let (token, rest) = source.split_at(length);
        match token {
            "(" => delimiters.push(")"),
            "[" => delimiters.push("]"),
            "{" => delimiters.push("}"),
            ")" | "]" | "}" => ensure!(
                delimiters.pop() == Some(token),
                "Unmatched delimiter in inventory"
            ),
            _ => {}
        }
        out.push(token);
        source = rest;
    }
    ensure!(delimiters.is_empty(), "Incomplete inventory declaration");
    Ok(out)
}

pub(super) fn literal(token: &str) -> Result<String> {
    if let Some(single) = token.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        let mut normalized = String::from("\"");
        let mut chars = single.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => normalized.push_str("\\\""),
                '\\' => {
                    let escape = chars.next().context("Invalid escape")?;
                    if escape != '\'' {
                        normalized.push('\\');
                    }
                    normalized.push(escape);
                }
                _ => normalized.push(c),
            }
        }
        normalized.push('"');
        Ok(serde_json::from_str(&normalized)?)
    } else {
        Ok(serde_json::from_str(token)?)
    }
}

fn imports(source: &str) -> Result<Vec<String>> {
    let tokens = tokens(source)?;
    let mut paths = Vec::new();
    for (i, word) in tokens.iter().enumerate() {
        if *word != "import" {
            continue;
        }
        let tail = &tokens[i + 1..];
        let first = *tail.first().context("Incomplete import")?;
        if matches!(first, "type" | "(" | ".") {
            continue;
        }
        let path = if first.starts_with(['"', '\'']) {
            literal(first)?
        } else {
            let from = tail
                .iter()
                .take_while(|t| !matches!(**t, ";" | "import" | "export"))
                .position(|t| *t == "from")
                .context("Incomplete catalog import")?;
            literal(tail.get(from + 1).context("Missing catalog import path")?)?
        };
        if path != "./item.ts" && path.ends_with("/item.ts") {
            paths.push(path);
        }
    }
    ensure!(
        !paths.is_empty()
            || tokens
                .windows(2)
                .any(|p| p == ["[", "]"] || p == ["{", "}"]),
        "Expected an inventory declaration"
    );
    Ok(paths)
}

fn declaration(source: &str) -> Result<Option<Item>> {
    let tokens = tokens(source)?;
    let field = |key: &str| -> Result<Option<String>> {
        let Some(i) = tokens.windows(2).position(|pair| pair == [key, ":"]) else {
            return Ok(None);
        };
        ensure!(
            matches!(tokens.get(i + 3), None | Some(&"," | &"}")),
            "Expected literal {key}"
        );
        let value = tokens
            .get(i + 2)
            .with_context(|| format!("Missing {key} value"))?;
        Ok(Some(
            literal(value).with_context(|| format!("Expected literal {key}"))?,
        ))
    };
    let required = |key: &str| field(key)?.with_context(|| format!("Missing {key}"));
    if required("layer")? == "foundation" {
        return Ok(None);
    }
    let slug = required("name")?;
    let group = match required("tier")?.as_str() {
        "premium" => "Pro",
        "free" => "Free",
        _ => bail!("Unknown tier for {slug}"),
    };
    Ok(Some(Item {
        slug,
        title: required("title")?,
        group: group.into(),
        description: field("description")?.unwrap_or_default(),
        reference: None,
    }))
}
