use super::Ctx;
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use skills::{
    Workspace,
    bundle::{self, Bundle, Kind},
    ops::{
        MutationScope,
        paired::{self, Selection},
    },
    util::display_safe,
};
use std::path::PathBuf;

#[derive(Debug, Args)]
pub struct Members {
    /// Library keys, including local/... or repos/ALIAS/NAME
    keys: Vec<String>,
    /// Include the current members of this preset
    #[arg(long)]
    preset: Vec<String>,
    /// Tree path, e.g. docs/review. Omit for the root
    #[arg(long, default_value = "")]
    branch: String,
}
impl Members {
    fn resolve(self, ws: &Workspace) -> Result<(String, Vec<String>)> {
        let mut keys = self.keys;
        for name in self.preset {
            keys.extend(
                ws.presets
                    .load(&name)?
                    .with_context(|| format!("no such preset: {name}"))?
                    .skills,
            );
        }
        ensure!(!keys.is_empty(), "pass a Library key or --preset NAME");
        Ok((self.branch, keys))
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List Router and Tree entries
    List,
    /// Create a single entry from Library keys and/or presets
    Create {
        kind: Kind,
        name: String,
        /// One line describing the responsibility and when to use it
        #[arg(long, short)]
        description: String,
        #[command(flatten)]
        members: Members,
    },
    /// Add members to a bundle or Tree branch
    Add {
        name: String,
        #[command(flatten)]
        members: Members,
    },
    /// Remove keys from all branches, or just the exact --branch
    Remove {
        name: String,
        #[arg(required = true)]
        keys: Vec<String>,
        #[arg(long)]
        branch: Option<String>,
    },
    /// Show the current index, including unavailable members
    Show { name: String },
    /// Rebuild the local index from source headers
    Refresh { name: String },
    /// List the next level in a Tree
    Branches {
        name: String,
        #[arg(long, default_value = "")]
        branch: String,
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Match a task locally without loading member bodies
    Find {
        name: String,
        task: String,
        #[arg(long, default_value = "")]
        branch: String,
        #[arg(long, default_value_t = 5)]
        limit: usize,
        /// Resolve the Library from a deployed entry directory
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Read exactly one member by Library key
    Load {
        name: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Link only this entry in .agents/skills and .claude/skills
    Deploy {
        name: String,
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove just the links for this entry
    Undeploy {
        name: String,
        #[arg(long)]
        dry_run: bool,
    },
}

impl Command {
    pub fn scope(&self) -> Option<MutationScope> {
        match self {
            Self::Create { .. } | Self::Add { .. } | Self::Remove { .. } => {
                Some(MutationScope::Library)
            }
            Self::Deploy { dry_run: false, .. } | Self::Undeploy { dry_run: false, .. } => {
                Some(MutationScope::Deployment)
            }
            _ => None,
        }
    }
    pub fn entry_root(&self) -> Result<Option<PathBuf>> {
        match self {
            Self::Find {
                name,
                from: Some(path),
                ..
            }
            | Self::Load {
                name,
                from: Some(path),
                ..
            }
            | Self::Branches {
                name,
                from: Some(path),
                ..
            } => {
                let dir = std::fs::canonicalize(path)?;
                let root = dir.ancestors().nth(3).context("invalid bundle path")?;
                ensure!(
                    bundle::directory(root, name)? == dir,
                    "--from must point to this bundle's directory"
                );
                Ok(Some(root.into()))
            }
            _ => Ok(None),
        }
    }
}

pub fn paired_deploy(ctx: &Ctx, selection: Selection, install: bool, dry_run: bool) -> Result<()> {
    ensure!(
        ctx.same_name.is_none() && ctx.choices.is_empty(),
        "use --agent to resolve deployment conflicts explicitly"
    );
    let plan = paired::plan(&ctx.ws, selection, ctx.project.as_deref(), install)?;
    if !dry_run {
        plan.apply(&ctx.ws)?;
    }
    ctx.out(&serde_json::json!({"dry_run":dry_run,"project":plan.project,"destinations":plan.destinations,"notices":plan.notices,"actions":plan.actions}),||{
        for line in plan.lines(){println!("{}",display_safe(&line));}
    })
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    let ws = &ctx.ws;
    let root = &ws.root;
    let save = |bundle: Bundle, old: Option<&Bundle>| {
        let index = bundle.save(ws, old)?;
        ctx.out(&bundle, || {
            println!(
                "{:?} {} · {} members",
                bundle.kind,
                bundle.name,
                index.members.len()
            )
        })
    };
    match command {
        Command::List => {
            let list = bundle::list(root)?;
            ctx.out(&list, || {
                for item in &list {
                    println!("{:?} {} · {}", item.kind, item.name, item.keys().len())
                }
            })
        }
        Command::Create {
            name,
            kind,
            description,
            members,
        } => {
            let (branch, keys) = members.resolve(ws)?;
            let mut bundle = Bundle::new(name, kind, description);
            bundle.add(&branch, &keys);
            save(bundle, None)
        }
        Command::Add { name, members } => {
            let (branch, keys) = members.resolve(ws)?;
            let old = Bundle::open(root, &name)?;
            let mut bundle = old.clone();
            bundle.add(&branch, &keys);
            save(bundle, Some(&old))
        }
        Command::Remove { name, keys, branch } => {
            let old = Bundle::open(root, &name)?;
            let mut bundle = old.clone();
            bundle.remove(branch.as_deref(), &keys)?;
            save(bundle, Some(&old))
        }
        Command::Show { ref name } | Command::Refresh { ref name } => {
            let bundle = Bundle::open(root, name)?;
            let index = bundle.index(root, matches!(command, Command::Refresh { .. }))?;
            ctx.out(&index, || {
                println!(
                    "{:?} {name} · {} members · {} refreshed",
                    bundle.kind,
                    index.members.len(),
                    index.refreshed
                );
                for m in &index.members {
                    println!(
                        "{}  {}  {:?}\n  {}\n  {}",
                        m.key,
                        m.name,
                        m.branches,
                        display_safe(&m.description),
                        m.path.display()
                    );
                }
                for (key, reason) in &index.unavailable {
                    println!("Unavailable {key}: {reason}");
                }
            })
        }
        Command::Branches { name, branch, .. } => {
            let bundle = Bundle::open(root, &name)?;
            let children = bundle.children(&branch);
            ctx.out(&children, || {
                for (path, count) in &children {
                    println!("{path} · {count}")
                }
            })
        }
        Command::Find {
            name,
            task,
            branch,
            limit,
            ..
        } => {
            ensure!(limit > 0, "limit must be positive");
            let bundle = Bundle::open(root, &name)?;
            let index = bundle.index(root, false)?;
            let matches = index.find(&task, &branch, limit);
            ctx.out(&matches, || {
                println!("{}", matches.status);
                for hit in &matches.hits {
                    let m = hit.member;
                    println!(
                        "{}  {}  {}\n  {}\n  {}",
                        hit.score,
                        display_safe(&m.key),
                        m.name,
                        display_safe(&m.description),
                        display_safe(&m.path.to_string_lossy())
                    );
                }
                if !index.unavailable.is_empty() {
                    println!(
                        "{} unavailable. See skills bundle show {name}",
                        index.unavailable.len()
                    );
                }
            })
        }
        Command::Load { name, key, .. } => {
            let (path, text) = Bundle::open(root, &name)?.load(root, &key)?;
            ctx.out(
                &serde_json::json!({"key":key,"path":path,"content":text}),
                || {
                    eprintln!("Source {}", display_safe(&path.to_string_lossy()));
                    print!("{text}");
                },
            )
        }
        Command::Deploy { name, dry_run } => {
            paired_deploy(ctx, Selection::Bundle(name), true, dry_run)
        }
        Command::Undeploy { name, dry_run } => {
            paired_deploy(ctx, Selection::Bundle(name), false, dry_run)
        }
    }
}
