pub mod cli;
pub mod config;
pub mod exec;
pub mod plan;
pub mod probe;

use anyhow::{Context, Result, anyhow};
use colored::Colorize;
use log::{debug, warn};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Stow,
    Unstow,
    Restow,
    Prune,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub simulate: bool,
    pub interactive: bool,
    pub copy: bool,
    pub overwrite: bool,
    pub adopt: bool,
    pub no_folding: bool,
}

fn log_warnings(warnings: &[String]) {
    for warning in warnings {
        warn!("{}", warning.yellow());
    }
}

pub fn run(args: cli::Args) -> Result<()> {
    if args.version {
        println!("stor version {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let mode_count = [args.delete, args.restow, args.prune]
        .into_iter()
        .filter(|flag| *flag)
        .count();
    if mode_count > 1 {
        return Err(anyhow!(
            "mutually exclusive options: --delete/-D, --restow/-R and --prune/-P cannot be combined"
        ));
    }
    let mode = if args.delete {
        Mode::Unstow
    } else if args.restow {
        Mode::Restow
    } else if args.prune {
        Mode::Prune
    } else {
        Mode::Stow
    };

    let opts = Options {
        simulate: args.simulate,
        interactive: args.interactive,
        copy: args.copy,
        overwrite: args.overwrite,
        adopt: args.adopt,
        no_folding: args.no_folding,
    };

    // CLI -t takes precedence over any configured target; validate it up
    // front. Without -t, each module's target is resolved in
    // `deploy_module` from its loaded config, falling back to the parent
    // directory of the current working directory.
    let cli_target: Option<PathBuf> = match &args.target_dir {
        Some(dir) => {
            let resolved = config::resolve_target_path(Path::new(dir))?;
            if !resolved.is_dir() {
                warn!(
                    "{}",
                    format!(
                        "Skip: target {} doesn't exist or is not a directory",
                        resolved.display()
                    )
                    .yellow()
                );
                return Ok(());
            }
            Some(resolved)
        }
        None => None,
    };

    let mut first_error: Option<anyhow::Error> = None;
    let note_error = |err: anyhow::Error, slot: &mut Option<anyhow::Error>| {
        if slot.is_none() {
            *slot = Some(err);
        }
    };

    for module_str in &args.modules {
        let module_raw = PathBuf::from(module_str);
        if !module_raw.is_dir() {
            warn!(
                "{}",
                format!(
                    "Skip: module {} doesn't exist or is not a directory",
                    module_raw.display()
                )
                .yellow()
            );
            continue;
        }
        let result = deploy_module(
            &module_raw,
            cli_target.as_deref(),
            &args.ignore,
            mode,
            &opts,
        );
        if let Err(err) = result {
            note_error(err, &mut first_error);
        }
    }

    if opts.simulate {
        warn!(
            "{}",
            "Simulate: in simulation mode so not modifying filesystem.".yellow()
        );
    }

    match first_error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn deploy_module(
    module_raw: &Path,
    cli_target: Option<&Path>,
    cli_ignore: &[String],
    mode: Mode,
    opts: &Options,
) -> Result<()> {
    let module = std::path::absolute(module_raw)
        .with_context(|| format!("cannot absolutize module {}", module_raw.display()))?;
    let config = Config::load(&module, cli_ignore)?;
    // Target priority: CLI -t > project stor.toml > global stor.toml
    // (already merged into `config.target`) > parent of the cwd (`..`).
    let target: PathBuf = match cli_target {
        Some(cli_target) => cli_target.to_path_buf(),
        None => {
            let configured = config.target.as_deref().filter(|s| !s.is_empty());
            let resolved = match configured {
                Some(raw) => config::resolve_target_path(Path::new(raw))?,
                None => {
                    let cwd = std::env::current_dir()
                        .context("cannot determine current working directory for default target")?;
                    let parent = cwd.parent().unwrap_or(&cwd);
                    config::resolve_target_path(parent)?
                }
            };
            if !resolved.is_dir() {
                warn!(
                    "{}",
                    format!(
                        "Skip: target {} doesn't exist or is not a directory",
                        resolved.display()
                    )
                    .yellow()
                );
                return Ok(());
            }
            resolved
        }
    };
    debug!(
        "{}",
        format!("target: {}", target.display()).truecolor(150, 150, 150)
    );
    debug!(
        "{}",
        format!("ignore: {:?}", config.ignore).truecolor(150, 150, 150)
    );
    debug!(
        "{}",
        format!("no_folding: {:?}", config.no_folding).truecolor(150, 150, 150)
    );

    match mode {
        Mode::Stow => {
            let plan = plan::plan_stow(&module, &target, &config, opts, &HashSet::new())?;
            log_warnings(&plan.warnings);
            exec::execute(&plan, &target, opts)?;
        }
        Mode::Unstow => {
            let plan = plan::plan_unstow(&module, &target, &config, opts)?;
            log_warnings(&plan.warnings);
            exec::execute(&plan, &target, opts)?;
        }
        Mode::Prune => {
            let plan = plan::plan_prune(&module, &target, &config)?;
            log_warnings(&plan.warnings);
            exec::execute(&plan, &target, opts)?;
        }
        Mode::Restow => {
            let unstow_plan = plan::plan_unstow(&module, &target, &config, opts)?;
            if opts.simulate {
                // Zero filesystem writes: feed the paths the unstow plan
                // would remove into the stow planner as virtually removed.
                let mut virtual_removed: HashSet<PathBuf> = HashSet::new();
                for action in &unstow_plan.actions {
                    match action {
                        plan::Action::UnlinkSymlink(p)
                        | plan::Action::RemoveOverwrite(p)
                        | plan::Action::RemoveEmptyDir(p) => {
                            virtual_removed.insert(p.clone());
                        }
                        _ => {}
                    }
                }
                let stow_plan = plan::plan_stow(&module, &target, &config, opts, &virtual_removed)?;
                log_warnings(&unstow_plan.warnings);
                log_warnings(&stow_plan.warnings);
                let mut actions = unstow_plan.actions;
                actions.extend(stow_plan.actions);
                let merged = plan::Plan {
                    actions,
                    warnings: Vec::new(),
                };
                exec::execute(&merged, &target, opts)?;
            } else {
                log_warnings(&unstow_plan.warnings);
                exec::execute(&unstow_plan, &target, opts)?;
                let stow_plan = plan::plan_stow(&module, &target, &config, opts, &HashSet::new())?;
                log_warnings(&stow_plan.warnings);
                exec::execute(&stow_plan, &target, opts)?;
            }
        }
    }
    Ok(())
}
