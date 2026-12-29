//! A bundle owns one entry and a portable set of Library keys. Its disposable
//! index lives outside that directory, so even recursive clients see one skill.
mod index;
mod matching;
pub use index::{Index, Member, source};
pub use matching::{Hit, Matches};

use crate::{Workspace, ops, paths, skill, util};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Router,
    Tree,
}

/// Branches are paths, never references to other bundles. Prefix traversal
/// therefore cannot recurse into an ancestor, even with hand-edited input.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub name: String,
    pub kind: Kind,
    pub description: String,
    pub branches: BTreeMap<String, BTreeSet<String>>,
}

const MANIFEST: &str = "members.toml";

fn checked(root: &Path, parts: &[&str]) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    for part in parts {
        path.push(part);
        ensure!(
            !path.is_symlink(),
            "unexpected symlink at {}",
            path.display()
        );
    }
    Ok(path)
}

// Never follow a pre-existing temporary link, even in a shared Library.
fn publish(path: &Path, data: &[u8]) -> Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let dir = path.parent().context("missing bundle directory")?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".bundle-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    if let Err(e) = file.write_all(data).and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(tmp);
        return Err(e.into());
    }
    Ok(())
}

pub fn directory(root: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        skill::valid_name(name),
        "invalid bundle name: use lowercase letters, digits and single hyphens (1–64 characters)"
    );
    checked(root, &[paths::META_DIR, "bundles", name])
}

pub fn list(root: &Path) -> Result<Vec<Bundle>> {
    let parent = checked(root, &[paths::META_DIR, "bundles"])?;
    if !parent.try_exists()? {
        return Ok(vec![]);
    }
    let mut bundles = vec![];
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with('.') && entry.file_type()?.is_dir() {
            bundles.push(Bundle::open(root, &name)?);
        }
    }
    bundles.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(bundles)
}

pub fn in_branch(path: &str, branch: &str) -> bool {
    branch.is_empty()
        || path == branch
        || path
            .strip_prefix(branch)
            .is_some_and(|s| s.starts_with('/'))
}

impl Bundle {
    pub fn new(name: String, kind: Kind, description: String) -> Self {
        Self {
            name,
            kind,
            description,
            branches: BTreeMap::new(),
        }
    }

    pub fn open(root: &Path, name: &str) -> Result<Self> {
        let dir = directory(root, name)?;
        let file = checked(&dir, &[MANIFEST])?;
        ensure!(
            file.is_file() && checked(&dir, &[skill::SKILL_FILE])?.is_file(),
            "missing entry or manifest in bundle {name}"
        );
        let text =
            fs::read_to_string(file).with_context(|| format!("cannot open bundle {name}"))?;
        let bundle: Self = toml::from_str(&text)?;
        ensure!(
            bundle.name == name,
            "bundle name differs from its directory"
        );
        bundle.validate()?;
        Ok(bundle)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !matches!(self.description.trim(), "" | "---")
                && !self.description.chars().any(char::is_control),
            "describe when to use the bundle in one line"
        );
        for (branch, keys) in &self.branches {
            ensure!(
                branch.is_empty()
                    || (self.kind == Kind::Tree
                        && !branch.chars().any(char::is_control)
                        && branch
                            .split('/')
                            .all(|s| util::valid_skill_key(s) && !s.trim().is_empty())),
                "use a Tree branch like docs/review, or leave it empty"
            );
            for key in keys {
                ops::require_key(key)?;
                ensure!(
                    !key.chars().any(char::is_control),
                    "invalid control character in Library key"
                );
            }
        }
        Ok(())
    }

    pub fn keys(&self) -> BTreeSet<String> {
        self.branches.values().flatten().cloned().collect()
    }

    pub fn add(&mut self, branch: &str, keys: &[String]) {
        self.branches
            .entry(branch.into())
            .or_default()
            .extend(keys.iter().cloned());
    }

    pub fn remove(&mut self, branch: Option<&str>, keys: &[String]) -> Result<()> {
        for key in keys {
            let mut removed = false;
            for (path, members) in &mut self.branches {
                if branch.is_none_or(|b| path == b) {
                    removed |= members.remove(key);
                }
            }
            ensure!(removed, "{key} is not in that selection");
        }
        self.branches.retain(|_, keys| !keys.is_empty());
        Ok(())
    }

    fn entry(&self) -> String {
        let name = &self.name;
        let tree = if self.kind == Kind::Tree {
            format!(
                "- Browse with `skills bundle branches {name} --from .`. Add `--branch PATH` to browse or search a subtree.\n"
            )
        } else {
            String::new()
        };
        format!(
            r#"---
name: {name}
description: >-
  {}
---

Run these commands in the directory containing this entry. Pass task text and keys as literal arguments.

{tree}- Find candidates with `skills bundle find {name} "TASK" --from .`.
- If you already know the key, go straight to `skills bundle load {name} --key KEY --from .`.
- Read only the chosen SKILL.md. Resolve resources relative to the returned source file.
- If there is no match, stop. If ambiguous, ask which source to use.
"#,
            self.description.trim()
        )
    }

    /// Compare with the preview before writing. Membership edits replace only
    /// the manifest, leaving the deployed entry and any other files untouched.
    pub fn save(&self, ws: &Workspace, previous: Option<&Self>) -> Result<Index> {
        self.validate()?;
        let dir = directory(&ws.root, &self.name)?;
        let _lock = ws.meta.lock()?;
        if let Some(old) = previous {
            ensure!(
                Self::open(&ws.root, &self.name)? == *old,
                "bundle changed, reopen it"
            );
            ensure!(
                old.kind == self.kind && old.description == self.description,
                "cannot change bundle identity during membership edit"
            );
        } else {
            ensure!(!dir.try_exists()?, "bundle {} already exists", self.name);
        }
        let index = self.index(&ws.root, false)?;
        for (key, problem) in &index.unavailable {
            ensure!(
                previous
                    .is_some_and(|old| old.branches.values().any(|members| members.contains(key))),
                "{key}: {problem}"
            );
        }
        ensure!(
            index.members.iter().all(|m| m.name != self.name),
            "bundle would hide a member with the same declared name"
        );
        let data = toml::to_string_pretty(self)?;
        if previous.is_none() {
            checked(&ws.root, &[paths::META_DIR, ".staging"])?;
            let stage = ops::fresh_staging(&ws.root, "bundle")?;
            fs::create_dir(&stage)?;
            let result = (|| -> Result<()> {
                fs::write(stage.join(MANIFEST), data)?;
                fs::write(stage.join(skill::SKILL_FILE), self.entry())?;
                fs::create_dir_all(dir.parent().unwrap())?;
                fs::rename(&stage, &dir)?;
                Ok(())
            })();
            if result.is_err() {
                let _ = fs::remove_dir_all(stage);
            }
            result?;
        } else if previous != Some(self) {
            publish(&dir.join(MANIFEST), data.as_bytes())?;
        }
        Ok(index)
    }
}

/// Called by the same operations that maintain preset references. Never infer
/// a replacement from a declared name, which need not be unique.
pub(crate) fn change_key(ws: &Workspace, old: &str, new: Option<&str>) -> Result<()> {
    for previous in list(&ws.root)? {
        let mut bundle = previous.clone();
        for keys in bundle.branches.values_mut() {
            if keys.remove(old)
                && let Some(key) = new
            {
                keys.insert(key.into());
            }
        }
        if bundle != previous {
            bundle.branches.retain(|_, keys| !keys.is_empty());
            bundle.save(ws, Some(&previous))?;
        }
    }
    Ok(())
}
