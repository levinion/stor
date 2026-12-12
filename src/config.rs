use anyhow::{Context, Result};
use colored::Colorize;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use log::info;
use std::path::{Path, PathBuf};
use vipera::{ArrayMerge, Vipera};

#[derive(Debug, Default, Clone, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    pub ignore: Vec<String>,
    pub no_folding: Vec<String>,
    pub target: Option<String>,
    /// Compiled form of `ignore`, built once in `load` (skipped by serde;
    /// empty for configs built by hand).
    #[serde(skip)]
    pub ignore_set: GlobSet,
}

/// Resolve a configured target path to a normalized absolute path.
///
/// A leading `~` expands to the home directory (via `home::home_dir()`,
/// erroring with context when it cannot be determined). Other paths are
/// made absolute against the current working directory and normalized
/// lexically (`.` / `..` resolved textually) without canonicalizing
/// symlinks, so macOS `/var -> /private/var` lexical paths are preserved.
pub fn resolve_target_path(raw: &Path) -> Result<PathBuf> {
    let joined: PathBuf = if raw == Path::new("~") || raw.starts_with("~/") {
        let home =
            home::home_dir().context("cannot determine home directory to expand '~' in target")?;
        match raw.strip_prefix("~") {
            Ok(rest) if !rest.as_os_str().is_empty() => home.join(rest),
            _ => home,
        }
    } else {
        raw.to_path_buf()
    };
    let abs = std::path::absolute(&joined)
        .with_context(|| format!("cannot absolutize target {}", joined.display()))?;
    Ok(crate::probe::normalize_path(&abs))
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
    /// Load layered configuration via vipera: the global XDG config
    /// (`$XDG_CONFIG_HOME/stor/stor.toml`, falling back to
    /// `$HOME/.config/stor/stor.toml`) merged low-to-high with the project
    /// config (`<module>/stor.toml`), with array fields appended across
    /// layers. CLI ignore patterns are appended afterwards, then the merged
    /// ignore patterns are compiled into a `GlobSet` (invalid glob =>
    /// `Err`). The module's own `stor.toml` is additionally excluded by
    /// `is_ignored`.
    pub fn load(module: &Path, cli_ignore: &[String]) -> Result<Self> {
        let loaded = Vipera::new()
            .set_config_name("stor.toml")
            .add_xdg_config_path("stor")
            .add_config_path(module)
            .array_merge(ArrayMerge::Append)
            .load_merged_or_default::<Self>()?;
        for path in &loaded.files {
            info!("{}", format!("Found config: {}", path.display()).cyan());
        }
        let mut config = loaded.value;
        config.ignore.extend(cli_ignore.iter().cloned());
        config.ignore_set = compile_ignore_set(&config.ignore)?;
        Ok(config)
    }

    /// Backwards-compatible alias for [`Config::load`] with no CLI patterns.
    pub fn from(module: &Path) -> Result<Self> {
        Self::load(module, &[])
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
