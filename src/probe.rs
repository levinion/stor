use anyhow::{Context, Result};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    File,
    Dir,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetKind {
    Missing,
    File,
    Dir,
    Symlink {
        dest: PathBuf,
        broken: bool,
        points_to_dir: bool,
    },
}

pub fn probe_source(path: &Path) -> Result<SourceKind> {
    let md = std::fs::symlink_metadata(path)
        .with_context(|| format!("failed to stat source {}", path.display()))?;
    let ft = md.file_type();
    Ok(if ft.is_symlink() {
        SourceKind::Symlink
    } else if ft.is_dir() {
        SourceKind::Dir
    } else {
        SourceKind::File
    })
}

pub fn probe_target(path: &Path) -> Result<TargetKind> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(TargetKind::Missing),
        Err(e) => Err(e).with_context(|| format!("failed to stat target {}", path.display())),
        Ok(md) => {
            let ft = md.file_type();
            if ft.is_symlink() {
                let dest = std::fs::read_link(path)
                    .with_context(|| format!("failed to read link {}", path.display()))?;
                // Follow the link to determine brokenness / pointee type.
                // metadata() follows symlinks; any error (dangling, loop,
                // permission on pointee) is treated as broken here.
                let (broken, points_to_dir) = match std::fs::metadata(path) {
                    Ok(target_md) => (false, target_md.is_dir()),
                    Err(_) => (true, false),
                };
                Ok(TargetKind::Symlink {
                    dest,
                    broken,
                    points_to_dir,
                })
            } else if ft.is_dir() {
                Ok(TargetKind::Dir)
            } else {
                Ok(TargetKind::File)
            }
        }
    }
}

/// Lexically normalize a path: drop `.`, resolve `..` textually.
pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                // Pop if possible; keep leading `..` for relative paths.
                let last_is_root = matches!(out.components().next_back(), Some(Component::RootDir));
                if !last_is_root && out.file_name().is_some() {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn absolute_normalized(path: &Path) -> PathBuf {
    match std::path::absolute(path) {
        Ok(abs) => normalize_path(&abs),
        Err(_) => normalize_path(path),
    }
}

fn path_candidates(path: &Path) -> Vec<PathBuf> {
    let mut cands = vec![absolute_normalized(path)];
    if let Ok(canon) = std::fs::canonicalize(path) {
        let canon = normalize_path(&canon);
        if !cands.contains(&canon) {
            cands.push(canon);
        }
    }
    cands
}

fn resolve_candidates(link_path: &Path, dest: &Path) -> Vec<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    let push = |p: PathBuf, cands: &mut Vec<PathBuf>| {
        let p = normalize_path(&p);
        if !cands.contains(&p) {
            cands.push(p);
        }
    };
    if dest.is_absolute() {
        push(dest.to_path_buf(), &mut cands);
        if let Ok(canon) = std::fs::canonicalize(dest) {
            push(canon, &mut cands);
        }
    } else {
        let parent = link_path.parent().unwrap_or(Path::new(""));
        let abs_parent = absolute_normalized(parent);
        push(abs_parent.join(dest), &mut cands);
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            push(canon_parent.join(dest), &mut cands);
        }
        // Canonicalizing the joined path handles e.g. /var -> /private/var.
        let joined = abs_parent.join(dest);
        if let Ok(canon) = std::fs::canonicalize(&joined) {
            push(canon, &mut cands);
        }
    }
    cands
}

/// Resolve a (possibly relative) symlink destination against the link's
/// parent directory and lexically normalize it.
pub(crate) fn resolve_link_dest(link_path: &Path, dest: &Path) -> PathBuf {
    let cands = resolve_candidates(link_path, dest);
    // The first candidate is the lexical absolute resolution.
    cands
        .into_iter()
        .next()
        .unwrap_or_else(|| dest.to_path_buf())
}

pub(crate) fn link_points_to(link_path: &Path, dest: &Path, wanted: &Path) -> bool {
    let resolved = resolve_candidates(link_path, dest);
    let wanted_cands = path_candidates(wanted);
    resolved.iter().any(|r| wanted_cands.contains(r))
}

pub fn is_owned_by_module(link_path: &Path, link_dest: &Path, module: &Path) -> bool {
    let resolved = resolve_candidates(link_path, link_dest);
    let module_cands = path_candidates(module);
    resolved
        .iter()
        .any(|r| module_cands.iter().any(|m| r.starts_with(m)))
}
