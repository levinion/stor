use anyhow::{Context, Result, anyhow};
use colored::Colorize;
use inquire::Confirm;
use log::{info, warn};
use std::path::{Path, PathBuf};

use crate::{Options, plan::Action, plan::Plan};

fn describe(action: &Action) -> String {
    match action {
        Action::CreateDir(p) => format!("CreateDir: {}", p.display()),
        Action::Symlink { src, dst } => {
            format!("Link: {} -> {}", src.display(), dst.display())
        }
        Action::CopyFile { src, dst } => {
            format!("Copy: {} -> {}", src.display(), dst.display())
        }
        Action::UnlinkSymlink(p) => format!("Unlink: {}", p.display()),
        Action::RemoveEmptyDir(p) => format!("Delete: {}", p.display()),
        Action::RemoveOverwrite(p) => format!("Delete: {}", p.display()),
        Action::AdoptFile { target, src } => {
            format!("Adopt: {} -> {}", target.display(), src.display())
        }
        Action::AdoptDir { target, src } => {
            format!("Adopt: {} -> {}", target.display(), src.display())
        }
    }
}

fn confirm(message: &str) -> bool {
    Confirm::new(message)
        .with_default(true)
        .prompt()
        .unwrap_or(true)
}

fn ensure_parent(dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
        && std::fs::symlink_metadata(parent).is_err()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    Ok(())
}

fn copy_path(src: &Path, dst: &Path) -> Result<()> {
    // Follow symlinks for the source (a module symlink leaf copies its
    // pointee's contents).
    let md = std::fs::metadata(src).with_context(|| format!("failed to stat {}", src.display()))?;
    if md.is_dir() {
        ensure_parent(dst)?;
        match std::fs::create_dir(dst) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let existing = std::fs::symlink_metadata(dst)?;
                if !existing.is_dir() {
                    return Err(anyhow!(
                        "cannot copy directory {} over non-directory {}",
                        src.display(),
                        dst.display()
                    ));
                }
            }
            Err(e) => return Err(e).with_context(|| format!("failed to create {}", dst.display())),
        }
        let mut entries: Vec<PathBuf> = Vec::new();
        for entry in std::fs::read_dir(src)? {
            entries.push(entry?.path());
        }
        entries.sort();
        for entry in entries {
            let name = entry.file_name().unwrap_or_default();
            copy_path(&entry, &dst.join(name))?;
        }
        Ok(())
    } else {
        ensure_parent(dst)?;
        std::fs::copy(src, dst)
            .with_context(|| format!("failed to copy {} -> {}", src.display(), dst.display()))?;
        Ok(())
    }
}

fn remove_path_recursive(path: &Path) -> Result<()> {
    let md = std::fs::symlink_metadata(path)?;
    if md.is_dir() {
        std::fs::remove_dir_all(path)
            .with_context(|| format!("failed to remove directory {}", path.display()))
    } else {
        std::fs::remove_file(path)
            .with_context(|| format!("failed to remove file {}", path.display()))
    }
}

fn move_path(src: &Path, dst: &Path) -> Result<()> {
    // Overwrite an existing destination leaf; merge directories.
    if let Ok(dst_md) = std::fs::symlink_metadata(dst) {
        let src_md = std::fs::symlink_metadata(src)?;
        if dst_md.is_dir() && src_md.is_dir() {
            // Merge contents, then remove the (now empty) source dir.
            let mut entries: Vec<PathBuf> = Vec::new();
            for entry in std::fs::read_dir(src)? {
                entries.push(entry?.path());
            }
            entries.sort();
            for entry in entries {
                let name = entry.file_name().unwrap_or_default();
                move_path(&entry, &dst.join(name))?;
            }
            std::fs::remove_dir(src)
                .with_context(|| format!("failed to remove directory {}", src.display()))?;
            return Ok(());
        }
        if dst_md.is_dir() {
            return Err(anyhow!(
                "cannot move {} over directory {}",
                src.display(),
                dst.display()
            ));
        }
        std::fs::remove_file(dst)
            .with_context(|| format!("failed to remove file {}", dst.display()))?;
    }
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            // Cross-device or other rename failure: copy then delete source.
            copy_path(src, dst)?;
            let md = std::fs::symlink_metadata(src)?;
            if md.is_symlink() || !md.is_dir() {
                std::fs::remove_file(src)?;
            } else {
                remove_path_recursive(src)?;
            }
            Ok(())
        }
    }
}

fn execute_one(action: &Action, target_dir: &Path) -> Result<()> {
    match action {
        Action::CreateDir(p) => match std::fs::create_dir(p) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Tolerate an already-existing real directory.
                let md = std::fs::symlink_metadata(p)?;
                if md.is_dir() {
                    Ok(())
                } else {
                    Err(e).with_context(|| format!("failed to create {}", p.display()))
                }
            }
            Err(e) => Err(e).with_context(|| format!("failed to create directory {}", p.display())),
        },
        Action::Symlink { src, dst } => {
            ensure_parent(dst)?;
            std::os::unix::fs::symlink(src, dst)
                .with_context(|| format!("failed to link {} -> {}", src.display(), dst.display()))
        }
        Action::CopyFile { src, dst } => copy_path(src, dst),
        Action::UnlinkSymlink(p) => {
            // Safety invariant: only ever unlink an actual symlink.
            let md = std::fs::symlink_metadata(p)
                .with_context(|| format!("failed to stat {}", p.display()))?;
            if !md.file_type().is_symlink() {
                return Err(anyhow!("refusing to unlink non-symlink {}", p.display()));
            }
            std::fs::remove_file(p).with_context(|| format!("failed to unlink {}", p.display()))
        }
        Action::RemoveEmptyDir(p) => {
            // Safety invariant: never remove the target dir itself or
            // anything outside it; only ever remove an empty directory.
            assert!(
                p != target_dir && p.starts_with(target_dir),
                "RemoveEmptyDir path must be strictly inside target dir: {}",
                p.display()
            );
            if p == target_dir || !p.starts_with(target_dir) {
                return Err(anyhow!(
                    "refusing to remove dir outside target: {}",
                    p.display()
                ));
            }
            // Skip silently when non-empty (e.g. interactive skip left
            // children behind). Never use remove_dir_all here.
            match std::fs::read_dir(p) {
                Ok(mut rd) => {
                    if rd.next().is_some() {
                        return Ok(());
                    }
                }
                Err(_) => return Ok(()),
            }
            match std::fs::remove_dir(p) {
                Ok(()) => Ok(()),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::DirectoryNotEmpty | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    Ok(())
                }
                Err(e) if matches!(e.raw_os_error(), Some(39 | 66)) => Ok(()),
                Err(e) => Err(e).with_context(|| format!("failed to remove dir {}", p.display())),
            }
        }
        Action::RemoveOverwrite(p) => {
            // Safety invariant: strictly inside the target directory.
            assert!(
                p != target_dir && p.starts_with(target_dir),
                "RemoveOverwrite path must be strictly inside target dir: {}",
                p.display()
            );
            if p == target_dir || !p.starts_with(target_dir) {
                return Err(anyhow!(
                    "refusing to overwrite outside target: {}",
                    p.display()
                ));
            }
            match std::fs::symlink_metadata(p) {
                Ok(md) => {
                    if md.is_dir() {
                        std::fs::remove_dir_all(p)
                            .with_context(|| format!("failed to remove directory {}", p.display()))
                    } else {
                        std::fs::remove_file(p)
                            .with_context(|| format!("failed to remove {}", p.display()))
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e).with_context(|| format!("failed to stat {}", p.display())),
            }
        }
        Action::AdoptFile { target, src } => {
            if !target.starts_with(target_dir) {
                return Err(anyhow!(
                    "refusing to adopt outside target: {}",
                    target.display()
                ));
            }
            move_path(target, src)
        }
        Action::AdoptDir { target, src } => {
            if !target.starts_with(target_dir) {
                return Err(anyhow!(
                    "refusing to adopt outside target: {}",
                    target.display()
                ));
            }
            // Move the contents of the target dir into the module dir,
            // then remove the (now empty) target dir.
            let mut entries: Vec<PathBuf> = Vec::new();
            for entry in std::fs::read_dir(target)? {
                entries.push(entry?.path());
            }
            entries.sort();
            for entry in entries {
                let name = entry.file_name().unwrap_or_default();
                move_path(&entry, &src.join(name))?;
            }
            std::fs::remove_dir(target)
                .with_context(|| format!("failed to remove adopted dir {}", target.display()))
        }
    }
}

pub fn execute(plan: &Plan, target_dir: &Path, opts: &Options) -> Result<()> {
    // Simulate mode: log only, never touch the filesystem.
    if opts.simulate {
        for action in &plan.actions {
            info!("{}", describe(action).cyan());
        }
        return Ok(());
    }
    for action in &plan.actions {
        let message = describe(action);
        let coloured = match action {
            Action::UnlinkSymlink(_) | Action::RemoveEmptyDir(_) | Action::RemoveOverwrite(_) => {
                message.red()
            }
            _ => message.cyan(),
        };
        if opts.interactive {
            if !confirm(&coloured.to_string()) {
                continue;
            }
        } else {
            info!("{}", coloured);
        }
        if let Err(e) = execute_one(action, target_dir) {
            if opts.interactive {
                warn!("{}", format!("Skip: {} ({})", describe(action), e).yellow());
                continue;
            }
            return Err(e);
        }
    }
    Ok(())
}
