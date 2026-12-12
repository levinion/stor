use anyhow::{Result, anyhow};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

use crate::{
    Options,
    config::Config,
    probe::{
        SourceKind, TargetKind, is_owned_by_module, link_points_to, probe_source, probe_target,
        resolve_link_dest,
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    CreateDir(PathBuf),
    Symlink { src: PathBuf, dst: PathBuf },
    CopyFile { src: PathBuf, dst: PathBuf },
    UnlinkSymlink(PathBuf),
    RemoveEmptyDir(PathBuf),
    RemoveOverwrite(PathBuf),
    AdoptFile { target: PathBuf, src: PathBuf },
    AdoptDir { target: PathBuf, src: PathBuf },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub actions: Vec<Action>,
    pub warnings: Vec<String>,
}

fn sorted_entries(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        entries.push(entry?.path());
    }
    entries.sort();
    Ok(entries)
}

fn join_name(base: &Path, name: &std::ffi::OsStr) -> PathBuf {
    base.join(name)
}

// ---------------------------------------------------------------------------
// stow planning
// ---------------------------------------------------------------------------

struct StowPlanner<'a> {
    module: &'a Path,
    target_dir: &'a Path,
    config: &'a Config,
    opts: &'a Options,
    virtual_removed: &'a HashSet<PathBuf>,
    plan: Plan,
    unlinked: HashSet<PathBuf>,
}

impl<'a> StowPlanner<'a> {
    fn warn(&mut self, msg: String) {
        self.plan.warnings.push(msg);
    }

    fn probe_target_eff(&self, path: &Path) -> Result<TargetKind> {
        if self.virtual_removed.contains(path) {
            Ok(TargetKind::Missing)
        } else {
            probe_target(path)
        }
    }

    fn push_unlink(&mut self, p: PathBuf) {
        if self.unlinked.insert(p.clone()) {
            self.plan.actions.push(Action::UnlinkSymlink(p));
        }
    }

    fn emit_link_or_copy(&mut self, src: &Path, dst: &Path) {
        if self.opts.copy {
            self.plan.actions.push(Action::CopyFile {
                src: src.to_path_buf(),
                dst: dst.to_path_buf(),
            });
        } else {
            self.plan.actions.push(Action::Symlink {
                src: src.to_path_buf(),
                dst: dst.to_path_buf(),
            });
        }
    }

    fn dir_has_ignored_descendant(&self, dir: &Path, rel: &Path) -> Result<bool> {
        for entry in WalkDir::new(dir)
            .follow_links(false)
            .sort_by_file_name()
            .min_depth(1)
        {
            let entry = entry?;
            let Ok(child_rel) = entry.path().strip_prefix(dir) else {
                continue;
            };
            if self.config.is_ignored(&rel.join(child_rel)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn dir_is_logically_empty(&self, src_dir: &Path, rel: &Path) -> Result<bool> {
        for entry in sorted_entries(src_dir)? {
            let Some(name) = entry.file_name() else {
                continue;
            };
            let rel_child = join_name(rel, name);
            if !self.config.is_ignored(&rel_child) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Scan the direct children of a real directory `dst_dir` and unlink
    /// broken symlinks owned by this module whose names are not present in
    /// `src_dir` (stale links left over from deleted module entries).
    /// Children that do have a source entry are handled by normal
    /// per-entry processing (replacement), avoiding duplicate unlinks.
    fn scan_broken_owned_children(&mut self, dst_dir: &Path, src_dir: &Path) -> Result<()> {
        let mut src_names: HashSet<OsString> = HashSet::new();
        if let Ok(entries) = sorted_entries(src_dir) {
            for entry in entries {
                if let Some(name) = entry.file_name() {
                    src_names.insert(name.to_os_string());
                }
            }
        }
        let Ok(children) = sorted_entries(dst_dir) else {
            return Ok(());
        };
        for child in children {
            if self.virtual_removed.contains(&child) {
                continue;
            }
            if let Some(name) = child.file_name()
                && src_names.contains(name)
            {
                continue;
            }
            if let TargetKind::Symlink {
                dest, broken: true, ..
            } = probe_target(&child)?
                && is_owned_by_module(&child, &dest, self.module)
            {
                self.push_unlink(child);
            }
        }
        Ok(())
    }

    fn walk_dir(&mut self, src_dir: &Path, rel: &Path) -> Result<()> {
        for src in sorted_entries(src_dir)? {
            let Some(name) = src.file_name() else {
                continue;
            };
            let rel_child = join_name(rel, name);
            if self.config.is_ignored(&rel_child) {
                continue;
            }
            self.process_entry(&src, &rel_child)?;
        }
        Ok(())
    }

    fn plan_missing_dir(&mut self, src: &Path, rel: &Path, dst: &Path) -> Result<()> {
        let foldable = !self.opts.copy
            && !self.config.should_not_fold(rel, self.opts.no_folding)
            && !self.dir_has_ignored_descendant(src, rel)?;
        if foldable {
            self.plan.actions.push(Action::Symlink {
                src: src.to_path_buf(),
                dst: dst.to_path_buf(),
            });
        } else {
            self.plan.actions.push(Action::CreateDir(dst.to_path_buf()));
            self.walk_dir(src, rel)?;
        }
        Ok(())
    }

    /// Plan linking/copying adopted children (from a target dir being adopted
    /// wholesale into `src_dir`) into `dst`.
    fn plan_adopted_children(
        &mut self,
        target_dir: &Path,
        src_dir: &Path,
        dst: &Path,
        rel: &Path,
    ) -> Result<()> {
        for entry in sorted_entries(target_dir)? {
            let Some(name) = entry.file_name() else {
                continue;
            };
            let rel_child = join_name(rel, name);
            if self.config.is_ignored(&rel_child) {
                continue;
            }
            let mapped_src = join_name(src_dir, name);
            let dst_child = join_name(dst, name);
            if self.opts.copy {
                if probe_target(&entry)? == TargetKind::Dir {
                    self.plan.actions.push(Action::CreateDir(dst_child.clone()));
                    self.plan_adopted_children(&entry, &mapped_src, &dst_child, &rel_child)?;
                } else {
                    self.plan.actions.push(Action::CopyFile {
                        src: mapped_src,
                        dst: dst_child,
                    });
                }
            } else {
                self.plan.actions.push(Action::Symlink {
                    src: mapped_src,
                    dst: dst_child,
                });
            }
        }
        Ok(())
    }

    fn process_entry(&mut self, src: &Path, rel: &Path) -> Result<()> {
        let dst = self.target_dir.join(rel);
        let src_kind = probe_source(src)?;
        let target = self.probe_target_eff(&dst)?;
        match src_kind {
            SourceKind::File | SourceKind::Symlink => {
                self.process_leaf(src, rel, &dst, src_kind, target)
            }
            SourceKind::Dir => self.process_dir(src, rel, &dst, target),
        }
    }

    fn process_leaf(
        &mut self,
        src: &Path,
        rel: &Path,
        dst: &Path,
        src_kind: SourceKind,
        target: TargetKind,
    ) -> Result<()> {
        let _ = rel;
        match target {
            TargetKind::Missing => {
                self.emit_link_or_copy(src, dst);
                Ok(())
            }
            TargetKind::File => {
                if src_kind == SourceKind::Symlink {
                    if self.opts.overwrite {
                        self.plan
                            .actions
                            .push(Action::RemoveOverwrite(dst.to_path_buf()));
                        self.emit_link_or_copy(src, dst);
                    } else {
                        self.warn(format!(
                            "Skip: {} already exists and is not overwritten",
                            dst.display()
                        ));
                    }
                    return Ok(());
                }
                if src == dst {
                    self.warn(format!(
                        "Skip: {} is the module itself, cannot adopt",
                        dst.display()
                    ));
                } else if self.opts.adopt {
                    self.plan.actions.push(Action::AdoptFile {
                        target: dst.to_path_buf(),
                        src: src.to_path_buf(),
                    });
                    self.emit_link_or_copy(src, dst);
                } else if self.opts.overwrite {
                    self.plan
                        .actions
                        .push(Action::RemoveOverwrite(dst.to_path_buf()));
                    self.emit_link_or_copy(src, dst);
                } else {
                    self.warn(format!(
                        "Skip: {} already exists and is not overwritten",
                        dst.display()
                    ));
                }
                Ok(())
            }
            TargetKind::Dir => {
                if self.opts.adopt {
                    self.warn(format!(
                        "Skip: cannot adopt {} over {}",
                        src.display(),
                        dst.display()
                    ));
                    Ok(())
                } else if self.opts.overwrite {
                    self.plan
                        .actions
                        .push(Action::RemoveOverwrite(dst.to_path_buf()));
                    self.emit_link_or_copy(src, dst);
                    Ok(())
                } else {
                    Err(anyhow!(
                        "type mismatch: source file {} cannot be stowed over directory {}",
                        src.display(),
                        dst.display()
                    ))
                }
            }
            TargetKind::Symlink {
                dest,
                broken,
                points_to_dir,
            } => {
                if !self.opts.copy && link_points_to(dst, &dest, src) {
                    return Ok(()); // already stowed
                }
                if broken && is_owned_by_module(dst, &dest, self.module) {
                    self.push_unlink(dst.to_path_buf());
                    self.emit_link_or_copy(src, dst);
                    return Ok(());
                }
                if points_to_dir {
                    if self.opts.adopt {
                        self.warn(format!(
                            "Skip: cannot adopt {} over {}",
                            src.display(),
                            dst.display()
                        ));
                        return Ok(());
                    }
                    if self.opts.overwrite {
                        self.plan
                            .actions
                            .push(Action::RemoveOverwrite(dst.to_path_buf()));
                        self.emit_link_or_copy(src, dst);
                        return Ok(());
                    }
                    return Err(anyhow!(
                        "type mismatch: source file {} cannot be stowed over symlink to directory {}",
                        src.display(),
                        dst.display()
                    ));
                }
                // Symlink to a file, or a broken external symlink.
                if self.opts.overwrite {
                    self.plan
                        .actions
                        .push(Action::RemoveOverwrite(dst.to_path_buf()));
                    self.emit_link_or_copy(src, dst);
                } else {
                    self.warn(format!(
                        "Skip: {} already exists and is not overwritten",
                        dst.display()
                    ));
                }
                Ok(())
            }
        }
    }

    fn process_dir(
        &mut self,
        src: &Path,
        rel: &Path,
        dst: &Path,
        target: TargetKind,
    ) -> Result<()> {
        match target {
            TargetKind::Missing => self.plan_missing_dir(src, rel, dst),
            TargetKind::File => {
                if self.opts.adopt {
                    self.warn(format!(
                        "Skip: cannot adopt {} over {}",
                        src.display(),
                        dst.display()
                    ));
                    Ok(())
                } else if self.opts.overwrite {
                    self.plan
                        .actions
                        .push(Action::RemoveOverwrite(dst.to_path_buf()));
                    self.plan_missing_dir(src, rel, dst)
                } else {
                    Err(anyhow!(
                        "type mismatch: source directory {} cannot be stowed over file {}",
                        src.display(),
                        dst.display()
                    ))
                }
            }
            TargetKind::Dir => {
                self.scan_broken_owned_children(dst, src)?;
                if self.opts.adopt && src != dst && self.dir_is_logically_empty(src, rel)? {
                    self.plan.actions.push(Action::AdoptDir {
                        target: dst.to_path_buf(),
                        src: src.to_path_buf(),
                    });
                    if self.opts.copy
                        || self.config.should_not_fold(rel, self.opts.no_folding)
                        || self.dir_has_ignored_descendant(dst, rel)?
                    {
                        self.plan.actions.push(Action::CreateDir(dst.to_path_buf()));
                        self.plan_adopted_children(dst, src, dst, rel)?;
                    } else {
                        self.plan.actions.push(Action::Symlink {
                            src: src.to_path_buf(),
                            dst: dst.to_path_buf(),
                        });
                    }
                    return Ok(());
                }
                self.walk_dir(src, rel)
            }
            TargetKind::Symlink {
                dest,
                broken,
                points_to_dir,
            } => {
                if !self.opts.copy && link_points_to(dst, &dest, src) {
                    return Ok(()); // already folded to this source
                }
                if broken && is_owned_by_module(dst, &dest, self.module) {
                    self.push_unlink(dst.to_path_buf());
                    return self.plan_missing_dir(src, rel, dst);
                }
                if broken {
                    if self.opts.overwrite {
                        self.plan
                            .actions
                            .push(Action::RemoveOverwrite(dst.to_path_buf()));
                        return self.plan_missing_dir(src, rel, dst);
                    }
                    self.warn(format!(
                        "Skip: {} already exists and is not overwritten",
                        dst.display()
                    ));
                    return Ok(());
                }
                if points_to_dir {
                    if self.opts.copy {
                        if self.opts.overwrite {
                            self.plan
                                .actions
                                .push(Action::RemoveOverwrite(dst.to_path_buf()));
                            return self.plan_missing_dir(src, rel, dst);
                        }
                        self.warn(format!(
                            "Skip: {} already exists and is not overwritten",
                            dst.display()
                        ));
                        return Ok(());
                    }
                    // Unfolding: merge other module's dir with ours.
                    let other_dir = resolve_link_dest(dst, &dest);
                    self.push_unlink(dst.to_path_buf());
                    self.plan.actions.push(Action::CreateDir(dst.to_path_buf()));
                    return self.merge_unfold(src, &other_dir, rel, dst);
                }
                // Symlink to a non-directory.
                if self.opts.overwrite {
                    self.plan
                        .actions
                        .push(Action::RemoveOverwrite(dst.to_path_buf()));
                    self.plan_missing_dir(src, rel, dst)
                } else if self.opts.adopt {
                    self.warn(format!(
                        "Skip: cannot adopt {} over {}",
                        src.display(),
                        dst.display()
                    ));
                    Ok(())
                } else {
                    Err(anyhow!(
                        "type mismatch: source directory {} cannot be stowed over symlink to file {}",
                        src.display(),
                        dst.display()
                    ))
                }
            }
        }
    }

    /// Merge `src_dir` (current module) with `other_dir` (the directory the
    /// pre-existing folded symlink pointed to) into the real directory `dst`,
    /// which has just been (virtually) created by the caller.
    fn merge_unfold(
        &mut self,
        src_dir: &Path,
        other_dir: &Path,
        rel: &Path,
        dst: &Path,
    ) -> Result<()> {
        let mut src_map: HashMap<OsString, PathBuf> = HashMap::new();
        for entry in sorted_entries(src_dir)? {
            if let Some(name) = entry.file_name() {
                src_map.insert(name.to_os_string(), entry);
            }
        }
        let mut other_map: HashMap<OsString, PathBuf> = HashMap::new();
        if let Ok(entries) = sorted_entries(other_dir) {
            for entry in entries {
                if let Some(name) = entry.file_name() {
                    other_map.insert(name.to_os_string(), entry);
                }
            }
        }
        let mut names: BTreeSet<OsString> = BTreeSet::new();
        names.extend(src_map.keys().cloned());
        names.extend(other_map.keys().cloned());

        for name in names {
            let rel_child = join_name(rel, &name);
            let dst_child = join_name(dst, &name);
            let src_child = src_map.get(&name).cloned();
            let other_child = other_map.get(&name).cloned();
            let src_usable = src_child
                .as_ref()
                .filter(|_| !self.config.is_ignored(&rel_child));
            match (src_usable, other_child) {
                (None, Some(other_path)) => {
                    // Only in the other module: preserve it as a link.
                    self.plan.actions.push(Action::Symlink {
                        src: other_path,
                        dst: dst_child,
                    });
                }
                (Some(src_path), None) => {
                    // Only in this module: plan as if dst_child is missing.
                    match probe_source(src_path)? {
                        SourceKind::Dir => {
                            self.plan_missing_dir(src_path, &rel_child, &dst_child)?;
                        }
                        _ => {
                            self.plan.actions.push(Action::Symlink {
                                src: src_path.to_path_buf(),
                                dst: dst_child,
                            });
                        }
                    }
                }
                (Some(src_path), Some(other_path)) => {
                    let src_kind = probe_source(src_path)?;
                    let other_kind = probe_source(&other_path)?;
                    if src_kind == SourceKind::Dir && other_kind == SourceKind::Dir {
                        self.plan.actions.push(Action::CreateDir(dst_child.clone()));
                        self.merge_unfold(src_path, &other_path, &rel_child, &dst_child)?;
                    } else if self.opts.overwrite {
                        self.plan.actions.push(Action::Symlink {
                            src: src_path.to_path_buf(),
                            dst: dst_child,
                        });
                    } else {
                        self.warn(format!(
                            "Skip: {} already exists and is not overwritten",
                            dst_child.display()
                        ));
                        self.plan.actions.push(Action::Symlink {
                            src: other_path,
                            dst: dst_child,
                        });
                    }
                }
                (None, None) => {}
            }
        }
        Ok(())
    }
}

pub fn plan_stow(
    module: &Path,
    target_dir: &Path,
    config: &Config,
    opts: &Options,
    virtual_removed: &HashSet<PathBuf>,
) -> Result<Plan> {
    let mut planner = StowPlanner {
        module,
        target_dir,
        config,
        opts,
        virtual_removed,
        plan: Plan::default(),
        unlinked: HashSet::new(),
    };
    // Clean stale broken links owned by this module sitting directly in the
    // target root (their source entries may have been deleted).
    planner.scan_broken_owned_children(target_dir, module)?;
    planner.walk_dir(module, Path::new(""))?;
    Ok(planner.plan)
}

// ---------------------------------------------------------------------------
// unstow planning
// ---------------------------------------------------------------------------

struct UnstowPlanner<'a> {
    module: &'a Path,
    target_dir: &'a Path,
    config: &'a Config,
    opts: &'a Options,
    plan: Plan,
    unlinked: HashSet<PathBuf>,
}

impl<'a> UnstowPlanner<'a> {
    fn warn(&mut self, msg: String) {
        self.plan.warnings.push(msg);
    }

    fn push_unlink(&mut self, p: PathBuf) {
        if self.unlinked.insert(p.clone()) {
            self.plan.actions.push(Action::UnlinkSymlink(p));
        }
    }

    /// Returns true if anything in this subtree is planned for removal,
    /// so callers only recycle empty parent directories after an actual
    /// unlink/removal underneath them.
    fn walk_dir(&mut self, src_dir: &Path, rel: &Path) -> Result<bool> {
        let mut removed_any = false;
        for src in sorted_entries(src_dir)? {
            let Some(name) = src.file_name() else {
                continue;
            };
            let rel_child = join_name(rel, name);
            if self.config.is_ignored(&rel_child) {
                continue;
            }
            if self.process_entry(&src, &rel_child)? {
                removed_any = true;
            }
        }
        Ok(removed_any)
    }

    fn process_entry(&mut self, src: &Path, rel: &Path) -> Result<bool> {
        let dst = self.target_dir.join(rel);
        let src_kind = probe_source(src)?;
        match probe_target(&dst)? {
            TargetKind::Missing => Ok(false),
            TargetKind::Symlink { dest, .. } => {
                if link_points_to(&dst, &dest, src) || is_owned_by_module(&dst, &dest, self.module)
                {
                    self.push_unlink(dst.clone());
                    Ok(true)
                } else {
                    self.warn(format!(
                        "Skip: {} is a symlink not owned by this module",
                        dst.display()
                    ));
                    Ok(false)
                }
            }
            TargetKind::File => match src_kind {
                SourceKind::Dir => Err(anyhow!(
                    "type mismatch: source directory {} cannot be unstowed over file {}",
                    src.display(),
                    dst.display()
                )),
                _ => {
                    if self.opts.copy {
                        self.plan.actions.push(Action::RemoveOverwrite(dst.clone()));
                        Ok(true)
                    } else {
                        self.warn(format!(
                            "Skip: {} is a regular file and will not be deleted",
                            dst.display()
                        ));
                        Ok(false)
                    }
                }
            },
            TargetKind::Dir => match src_kind {
                SourceKind::Dir => {
                    let removed_any = self.walk_dir(src, rel)?;
                    if removed_any {
                        self.plan.actions.push(Action::RemoveEmptyDir(dst));
                    }
                    Ok(removed_any)
                }
                _ => Err(anyhow!(
                    "type mismatch: source file {} cannot be unstowed over directory {}",
                    src.display(),
                    dst.display()
                )),
            },
        }
    }
}

pub fn plan_unstow(
    module: &Path,
    target_dir: &Path,
    config: &Config,
    opts: &Options,
) -> Result<Plan> {
    let mut planner = UnstowPlanner {
        module,
        target_dir,
        config,
        opts,
        plan: Plan::default(),
        unlinked: HashSet::new(),
    };
    let _ = planner.walk_dir(module, Path::new(""))?;
    Ok(planner.plan)
}

// ---------------------------------------------------------------------------
// prune planning (scoped: only the target root's first level plus the
// module's directory skeleton are ever scanned)
// ---------------------------------------------------------------------------

fn walk_error_message(err: &walkdir::Error) -> String {
    let path = err
        .path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<unknown>".to_string());
    // walkdir 3's Display omits the underlying io error detail (e.g.
    // "Permission denied"); append it explicitly when available.
    let mut msg = format!("Skip: {path}: {err}");
    if let Some(io_err) = err.io_error() {
        msg.push_str(&format!(": {io_err}"));
    }
    msg
}

struct PrunePlanner<'a> {
    module: &'a Path,
    target_dir: &'a Path,
    config: &'a Config,
    plan: Plan,
    unlinked: HashSet<PathBuf>,
    removed_dirs: HashSet<PathBuf>,
}

struct ModuleDir {
    rel: PathBuf,
    landing: bool,
}

impl<'a> PrunePlanner<'a> {
    fn warn(&mut self, msg: String) {
        self.plan.warnings.push(msg);
    }

    fn push_unlink(&mut self, p: PathBuf) -> bool {
        if self.unlinked.insert(p.clone()) {
            self.plan.actions.push(Action::UnlinkSymlink(p));
            true
        } else {
            false
        }
    }

    fn is_broken_owned(&self, path: &Path) -> bool {
        matches!(
            probe_target(path),
            Ok(TargetKind::Symlink {
                dest,
                broken: true,
                ..
            }) if is_owned_by_module(path, &dest, self.module)
        )
    }

    /// True when every current child of `p` is already planned for removal
    /// (unlinked, or a directory planned for removal).
    fn can_remove_dir(&self, p: &Path) -> bool {
        match std::fs::read_dir(p) {
            Ok(rd) => rd.into_iter().all(|entry| match entry {
                Ok(en) => {
                    let child = en.path();
                    self.unlinked.contains(&child) || self.removed_dirs.contains(&child)
                }
                Err(_) => false,
            }),
            Err(_) => false,
        }
    }

    fn subtree_has_removal(&self, p: &Path) -> bool {
        self.unlinked.iter().any(|u| u != p && u.starts_with(p))
            || self.removed_dirs.iter().any(|d| d != p && d.starts_with(p))
    }

    fn maybe_remove_empty_dir(&mut self, p: &Path, removal_in_subtree: bool) -> bool {
        if !removal_in_subtree || p == self.target_dir || self.removed_dirs.contains(p) {
            return false;
        }
        if self.can_remove_dir(p) {
            self.plan
                .actions
                .push(Action::RemoveEmptyDir(p.to_path_buf()));
            self.removed_dirs.insert(p.to_path_buf());
            true
        } else {
            false
        }
    }

    /// True when any component of `target_dir.join(rel)` is a symlink.
    /// Such a subtree is reached through a folded (or foreign) link: its
    /// entries are not independent target entries, and scanning it could
    /// descend into the module or another external tree. The link itself
    /// is handled by the depth-1 scan of its parent scope.
    fn path_has_symlink_prefix(&self, rel: &Path) -> bool {
        let mut cur = self.target_dir.to_path_buf();
        for comp in rel.components() {
            cur.push(comp.as_os_str());
            match probe_target(&cur) {
                Ok(TargetKind::Symlink { .. }) => return true,
                Ok(_) => {}
                Err(_) => return true,
            }
        }
        false
    }

    /// Scan only the direct children of `dir`, unlinking broken symlinks
    /// owned by this module. Returns true if any link was unlinked.
    fn scan_depth1(&mut self, dir: &Path) -> bool {
        let mut links: Vec<PathBuf> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        for entry in WalkDir::new(dir)
            .min_depth(1)
            .max_depth(1)
            .follow_links(false)
            .sort_by_file_name()
        {
            match entry {
                Err(e) => warnings.push(walk_error_message(&e)),
                Ok(en) => {
                    if !en.file_type().is_symlink() {
                        continue;
                    }
                    let Ok(rel) = en.path().strip_prefix(self.target_dir) else {
                        continue;
                    };
                    if self.config.is_ignored(rel) {
                        continue;
                    }
                    links.push(en.path().to_path_buf());
                }
            }
        }
        self.plan.warnings.extend(warnings);
        let mut any = false;
        for link in links {
            if self.is_broken_owned(&link) && self.push_unlink(link) {
                any = true;
            }
        }
        any
    }

    /// Container directory: depth-1 scan only, then recycle it if the
    /// removals (here or in deeper scans) left it empty.
    fn scan_container(&mut self, dst: &Path) {
        let direct = self.scan_depth1(dst);
        let removal = direct || self.subtree_has_removal(dst);
        self.maybe_remove_empty_dir(dst, removal);
    }

    /// Landing directory: recursive scan, then bottom-up empty-dir removal.
    fn scan_landing(&mut self, dst: &Path) {
        let mut links: Vec<PathBuf> = Vec::new();
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        let target_dir = self.target_dir;
        let config = self.config;
        for entry in WalkDir::new(dst)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(move |en| match en.path().strip_prefix(target_dir) {
                Ok(rel) => !config.is_ignored(rel),
                Err(_) => true,
            })
        {
            match entry {
                Err(e) => warnings.push(walk_error_message(&e)),
                Ok(en) => {
                    if en.file_type().is_symlink() {
                        links.push(en.path().to_path_buf());
                    } else if en.file_type().is_dir() {
                        dirs.push(en.path().to_path_buf());
                    }
                }
            }
        }
        self.plan.warnings.extend(warnings);
        for link in links {
            if self.is_broken_owned(&link) {
                self.push_unlink(link);
            }
        }
        // Bottom-up: deepest directories first.
        dirs.sort_by(|a, b| {
            b.components()
                .count()
                .cmp(&a.components().count())
                .then_with(|| a.cmp(b))
        });
        for dir in dirs {
            let removal = self.subtree_has_removal(&dir);
            self.maybe_remove_empty_dir(&dir, removal);
        }
    }
}

pub fn plan_prune(module: &Path, target_dir: &Path, config: &Config) -> Result<Plan> {
    if probe_target(target_dir)? == TargetKind::Missing {
        return Ok(Plan::default());
    }

    // Collect the module's directory skeleton (skipping ignored subtrees),
    // classifying each directory as a plain container (only subdirectories)
    // or a landing directory (has a direct file/symlink, or is a leaf).
    let mut module_dirs: Vec<ModuleDir> = Vec::new();
    let mut skeleton_warnings: Vec<String> = Vec::new();
    let mut skeleton_dirs: Vec<PathBuf> = Vec::new();
    for entry in WalkDir::new(module)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|en| {
            if en.depth() == 0 {
                return true;
            }
            match en.path().strip_prefix(module) {
                Ok(rel) => !config.is_ignored(rel),
                Err(_) => true,
            }
        })
    {
        match entry {
            Err(e) => skeleton_warnings.push(walk_error_message(&e)),
            Ok(en) => {
                if en.depth() > 0 && en.file_type().is_dir() {
                    skeleton_dirs.push(en.path().to_path_buf());
                }
            }
        }
    }
    for src_dir in skeleton_dirs {
        let Ok(rel) = src_dir.strip_prefix(module) else {
            continue;
        };
        let rel = rel.to_path_buf();
        let mut has_direct_file = false;
        let mut has_direct_subdir = false;
        match sorted_entries(&src_dir) {
            Ok(children) => {
                for child in children {
                    let Some(name) = child.file_name() else {
                        continue;
                    };
                    if config.is_ignored(&join_name(&rel, name)) {
                        continue;
                    }
                    match probe_source(&child) {
                        Ok(SourceKind::Dir) => has_direct_subdir = true,
                        Ok(_) => has_direct_file = true,
                        Err(e) => skeleton_warnings.push(format!("Skip: {}: {e}", child.display())),
                    }
                }
            }
            Err(e) => {
                skeleton_warnings.push(format!("Skip: {}: {e}", src_dir.display()));
                continue;
            }
        }
        module_dirs.push(ModuleDir {
            rel,
            landing: has_direct_file || !has_direct_subdir,
        });
    }
    // Deepest directories first so empty ancestors can be recycled after
    // their descendants.
    module_dirs.sort_by(|a, b| {
        b.rel
            .components()
            .count()
            .cmp(&a.rel.components().count())
            .then_with(|| a.rel.cmp(&b.rel))
    });

    let mut planner = PrunePlanner {
        module,
        target_dir,
        config,
        plan: Plan::default(),
        unlinked: HashSet::new(),
        removed_dirs: HashSet::new(),
    };
    planner.plan.warnings.extend(skeleton_warnings);

    // 1. Target root, depth 1 only.
    let root = planner.target_dir;
    planner.scan_depth1(root);

    // 2. Module skeleton scopes.
    for dir in &module_dirs {
        if planner.path_has_symlink_prefix(&dir.rel) {
            continue;
        }
        let dst = target_dir.join(&dir.rel);
        match probe_target(&dst) {
            Ok(TargetKind::Dir) => {}
            Ok(_) => continue,
            Err(e) => {
                planner.warn(format!("Skip: {}: {e}", dst.display()));
                continue;
            }
        }
        if dir.landing {
            planner.scan_landing(&dst);
        } else {
            planner.scan_container(&dst);
        }
    }
    Ok(planner.plan)
}
