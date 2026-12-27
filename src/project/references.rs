//! A trusted profile names the map and its shorthand rules. Repository
//! declarations are parsed as data. No helper, import or URL is evaluated.
use super::{
    Item, Reference,
    inventory::{literal, tokens},
    slug_ok,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct References {
    pub path: PathBuf,
    export: String,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    object_provider: String,
    #[serde(default)]
    rules: Vec<Rule>,
    #[serde(default)]
    titles: HashMap<String, String>,
    #[serde(default)]
    acronyms: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    provider: String,
    href: String,
    #[serde(default)]
    slugs: Vec<String>,
}

fn key(token: &str) -> Result<String> {
    if token.starts_with(['\'', '"']) {
        literal(token)
    } else {
        ensure!(slug_ok(token), "Expected a static key");
        Ok(token.into())
    }
}

fn display(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 180 && !value.chars().any(char::is_control)
}

impl References {
    pub fn attach(&self, source: &str, items: &mut [Item]) -> Result<()> {
        ensure!(source.len() <= 512 * 1024, "Reference map is too large");
        let all = tokens(source)?;
        let mut map = HashMap::new();
        self.read_map(&all, &self.export, &mut HashSet::new(), &mut map)?;
        for item in items {
            let reference = map.remove(&item.slug);
            if let Some(group) = &self.group {
                ensure!(
                    (group == &item.group) == reference.is_some(),
                    "Reference coverage does not match the tier for {}",
                    item.slug
                );
            }
            item.reference = reference;
        }
        ensure!(map.is_empty(), "A reference has no catalog entry");
        Ok(())
    }

    fn read_map(
        &self,
        all: &[&str],
        name: &str,
        seen: &mut HashSet<String>,
        map: &mut HashMap<String, Reference>,
    ) -> Result<()> {
        ensure!(
            seen.len() < 32 && seen.insert(name.into()),
            "Repeated reference map"
        );
        let mut definitions = all
            .windows(4)
            .enumerate()
            .filter(|(_, row)| *row == ["const", name, "=", "{"]);
        let (offset, _) = definitions.next().context("Missing static reference map")?;
        ensure!(definitions.next().is_none(), "Ambiguous reference map");
        let mut rest = &all[offset + 4..];
        while !rest.starts_with(&["}"]) {
            if let [".", ".", ".", spread, tail @ ..] = rest {
                self.read_map(all, spread, seen, map)?;
                rest = tail;
            } else {
                let [token, ":", tail @ ..] = rest else {
                    anyhow::bail!("Expected a reference entry")
                };
                let slug = key(token)?;
                ensure!(slug_ok(&slug), "Invalid reference key");
                rest = tail;
                let entry = if let ["{", tail @ ..] = rest {
                    rest = tail;
                    let mut fields = HashMap::new();
                    while !rest.starts_with(&["}"]) {
                        let [field, ":", value, tail @ ..] = rest else {
                            anyhow::bail!("Expected a literal reference field")
                        };
                        let field = key(field)?;
                        ensure!(
                            matches!(field.as_str(), "provider" | "title" | "href" | "file")
                                && fields.insert(field, literal(value)?).is_none(),
                            "Unknown or duplicate reference field"
                        );
                        rest = separator(tail)?;
                    }
                    rest = &rest[1..];
                    Reference {
                        provider: fields
                            .remove("provider")
                            .unwrap_or_else(|| self.object_provider.clone()),
                        title: fields.remove("title").context("Missing reference title")?,
                        href: fields.remove("href").context("Missing reference URL")?,
                    }
                } else {
                    let path = literal(rest.first().context("Missing reference path")?)?;
                    rest = &rest[1..];
                    self.shorthand(&slug, &path)?
                };
                ensure!(
                    display(&entry.title)
                        && display(&entry.provider)
                        && entry.href.len() <= 2048
                        && !entry
                            .href
                            .chars()
                            .any(|c| c.is_control() || c.is_whitespace())
                        && entry.href.strip_prefix("https://").is_some_and(|url| {
                            let host = url.split('/').next().unwrap_or_default();
                            !host.is_empty()
                                && host
                                    .bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
                        }),
                    "Invalid reference for {slug}"
                );
                ensure!(
                    map.len() < 8192 && map.insert(slug, entry).is_none(),
                    "Excess or duplicate references"
                );
            }
            rest = separator(rest)?;
        }
        Ok(())
    }

    fn shorthand(&self, slug: &str, path: &str) -> Result<Reference> {
        ensure!(
            path.len() <= 512 && path.split('/').all(slug_ok),
            "Invalid reference path"
        );
        let rule = self
            .rules
            .iter()
            .find(|r| r.slugs.is_empty() || r.slugs.iter().any(|s| s == slug))
            .context("Missing shorthand rule")?;
        ensure!(
            rule.href.matches("{path}").count() == 1,
            "Invalid reference URL template"
        );
        let title = self.titles.get(slug).cloned().unwrap_or_else(|| {
            path.rsplit('/')
                .next()
                .unwrap_or_default()
                .split('-')
                .filter(|word| !word.is_empty())
                .map(|word| {
                    if self.acronyms.iter().any(|s| s == word) {
                        word.to_ascii_uppercase()
                    } else {
                        format!("{}{}", word[..1].to_ascii_uppercase(), &word[1..])
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        });
        Ok(Reference {
            provider: rule.provider.clone(),
            title,
            href: rule.href.replace("{path}", path),
        })
    }
}

fn separator<'a>(rest: &'a [&'a str]) -> Result<&'a [&'a str]> {
    match rest {
        [",", tail @ ..] => Ok(tail),
        ["}", ..] => Ok(rest),
        _ => anyhow::bail!("Expected a comma or end of reference map"),
    }
}
