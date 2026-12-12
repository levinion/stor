use anyhow::{Context, Result};
use colored::Colorize;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use log::info;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    pub ignore: Vec<String>,
    pub no_folding: Vec<String>,
    /// Compiled form of `ignore`, built once in `load` (skipped by serde;
    /// empty for configs read fragment-by-fragment or built by hand).
    #[serde(skip)]
    pub ignore_set: GlobSet,
}

/// Compile ignore patterns into a `GlobSet`.
///
/// Patterns without a `/` that do not start with `**/` additionally get a
/// `**/<pattern>` registration so basename-style patterns like `*.tmp`
/// match at any depth, preserving the previous matching semantics.
/// An invalid glob pattern is an error.
fn compile_ignore_set(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let mut candidates = vec![pattern.clone()];
        if !pattern.contains('/') && !pattern.starts_with("**/") {
            candidates.push(format!("**/{pattern}"));
        }
        for candidate in &candidates {
            let glob = GlobBuilder::new(candidate)
                .literal_separator(true)
                .build()
                .with_context(|| format!("invalid ignore pattern: {pattern}"))?;
            builder.add(glob);
        }
    }
    builder.build().context("failed to compile ignore patterns")
}

impl Config {
    /// Load global config (~/.config/stor/stor.toml) merged with the project
    /// config (<module>/stor.toml) and CLI ignore patterns, compiling the
    /// merged ignore patterns into a `GlobSet` (invalid glob => `Err`).
    /// The module's own `stor.toml` is additionally excluded by `is_ignored`.
    pub fn load(module: &Path, cli_ignore: &[String]) -> Result<Self> {
        let global = Self::read(&global_config_path())?;
        let project = Self::read(&module.join("stor.toml"))?;
        let mut ignore = global.ignore;
        ignore.extend(project.ignore);
        ignore.extend(cli_ignore.iter().cloned());
        let mut no_folding = global.no_folding;
        no_folding.extend(project.no_folding);
        let ignore_set = compile_ignore_set(&ignore)?;
        Ok(Self {
            ignore,
            no_folding,
            ignore_set,
        })
    }

    /// Backwards-compatible alias for [`Config::load`] with no CLI patterns.
    pub fn from(module: &Path) -> Result<Self> {
        Self::load(module, &[])
    }

    fn read(path: &Path) -> Result<Self> {
        // Use symlink_metadata-based check via is_file on the config file
        // itself; a missing config is simply the default.
        if path.is_file() {
            info!("{}", format!("Found config: {}", path.display()).cyan());
            let s = std::fs::read_to_string(path)?;
            Ok(toml::from_str(&s)?)
        } else {
            Ok(Self::default())
        }
    }

    pub fn is_ignored(&self, rel: &Path) -> bool {
        // The module's own config file is never stowed.
        if rel == Path::new("stor.toml") {
            return true;
        }
        if !self.ignore_set.is_empty() {
            return self.ignore_set.is_match(rel);
        }
        // Fallback for configs built by hand (ignore list populated without
        // going through `load`): compile on the fly. Invalid patterns
        // simply do not match here; `load` is the validating entry point.
        match compile_ignore_set(&self.ignore) {
            Ok(set) => set.is_match(rel),
            Err(_) => false,
        }
    }

    pub fn should_not_fold(&self, rel: &Path, cli_no_folding: bool) -> bool {
        if cli_no_folding {
            return true;
        }
        self.no_folding.iter().any(|entry| {
            let entry_path = Path::new(entry);
            if entry_path.as_os_str().is_empty() {
                return false;
            }
            // True when the entry is `rel` itself, a descendant of `rel`
            // (e.g. entry `.config/nvim` forces `.config` unfolded), or an
            // ancestor of `rel`.
            entry_path == rel || rel.starts_with(entry_path) || entry_path.starts_with(rel)
        })
    }
}

// follow XDG: use $XDG_CONFIG_HOME if set, otherwise ~/.config
fn global_config_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            home::home_dir()
                .map(|h| h.join(".config"))
                .unwrap_or_else(|| PathBuf::from(".config"))
        })
        .join("stor/stor.toml")
}
