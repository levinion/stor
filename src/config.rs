use anyhow::Result;
use colored::Colorize;
use log::info;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    pub ignore: Vec<String>,
    pub no_folding: Vec<String>,
}

impl Config {
    /// Load global config (~/.config/stor/stor.toml) merged with the project
    /// config (<module>/stor.toml) and CLI ignore patterns. The module's
    /// own `stor.toml` is additionally excluded by `is_ignored`.
    pub fn load(module: &Path, cli_ignore: &[String]) -> Result<Self> {
        let global = Self::read(&global_config_path())?;
        let project = Self::read(&module.join("stor.toml"))?;
        let mut ignore = global.ignore;
        ignore.extend(project.ignore);
        ignore.extend(cli_ignore.iter().cloned());
        let mut no_folding = global.no_folding;
        no_folding.extend(project.no_folding);
        Ok(Self { ignore, no_folding })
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
        // Match against the full relative path and against every trailing
        // suffix of it, so a pattern like `*.tmp` also matches
        // `sub/skip.tmp` (basename-style patterns work at any depth), while
        // path patterns like `**/.cache` or `sub/*.tmp` keep working.
        let parts: Vec<std::borrow::Cow<'_, str>> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect();
        if parts.is_empty() {
            let rel_str = rel.to_string_lossy();
            return self
                .ignore
                .iter()
                .any(|pattern| fast_glob::glob_match(pattern, &*rel_str));
        }
        (0..parts.len()).any(|start| {
            let suffix = parts[start..].join("/");
            self.ignore
                .iter()
                .any(|pattern| fast_glob::glob_match(pattern, &*suffix))
        })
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
