//! Integration tests for stor: safety red lines (never delete real files,
//! external links, or the target dir), folding/unfolding, broken-link
//! cleanup and pruning, plus stow/adopt/copy regressions.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use stor::{
    Options,
    config::Config,
    plan::{Action, plan_stow},
    probe::is_owned_by_module,
};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

struct Sandbox {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    xdg: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let home = root.join("home");
        let xdg = root.join("xdg");
        let fakehome = root.join("fakehome");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&xdg).unwrap();
        fs::create_dir_all(&fakehome).unwrap();
        Self {
            _tmp: tmp,
            root,
            home,
            xdg,
        }
    }

    fn module(&self, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(&self, path: &Path, content: impl AsRef<[u8]>) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn stor(&self, args: &[String]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_stor"))
            .args(args)
            .env("XDG_CONFIG_HOME", &self.xdg)
            .env("HOME", self.root.join("fakehome"))
            .output()
            .expect("run stor")
    }

    fn stor_ok(&self, args: &[String]) -> Output {
        let out = self.stor(args);
        assert!(
            out.status.success(),
            "stor {:?} failed: {} {}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn target_args(&self, module: &Path) -> Vec<String> {
        vec![
            "-t".to_string(),
            self.home.to_str().unwrap().to_string(),
            module.to_str().unwrap().to_string(),
        ]
    }
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|md| md.file_type().is_symlink())
        .unwrap_or(false)
}

fn read_link(path: &Path) -> PathBuf {
    fs::read_link(path).unwrap_or_else(|e| panic!("expected symlink at {}: {e}", path.display()))
}

fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Recursive snapshot: relative path -> encoded kind + content/link target.
/// Never follows symlinks. Byte-exact for regular files.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(rd) = fs::read_dir(cur) else { return };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for entry in entries {
            let rel = entry.strip_prefix(base).unwrap().to_path_buf();
            let md = fs::symlink_metadata(&entry).unwrap();
            if md.file_type().is_symlink() {
                let dest = fs::read_link(&entry).unwrap();
                let mut v = b"link:".to_vec();
                v.extend(dest.to_string_lossy().as_bytes());
                out.insert(rel, v);
            } else if md.is_dir() {
                out.insert(rel.clone(), b"dir".to_vec());
                walk(base, &entry, out);
            } else {
                let mut v = b"file:".to_vec();
                v.extend(fs::read(&entry).unwrap());
                out.insert(rel, v);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

// ---------------------------------------------------------------------------
// safety red lines
// ---------------------------------------------------------------------------

#[test]
fn unstow_does_not_delete_real_file() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("x.txt"), "from module\n");
    sb.stor_ok(&sb.target_args(&module));
    assert!(is_symlink(&sb.home.join("x.txt")));

    // Replace the link with a real user file, then unstow.
    fs::remove_file(sb.home.join("x.txt")).unwrap();
    sb.write(&sb.home.join("x.txt"), b"live user bytes\x00\xff");
    let mut args: Vec<String> = vec!["-D".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(present(&sb.home.join("x.txt")), "real file must survive -D");
    assert!(!is_symlink(&sb.home.join("x.txt")));
    assert_eq!(
        fs::read(sb.home.join("x.txt")).unwrap(),
        b"live user bytes\x00\xff".to_vec(),
        "real file content must be byte-identical"
    );
    assert!(sb.home.is_dir(), "target dir itself must survive");
}

#[test]
fn unstow_does_not_delete_external_symlink() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    let outside = sb.root.join("outside.txt");
    sb.write(&outside, "outside content");
    sb.write(&module.join("ext.txt"), "module content");
    symlink(&outside, sb.home.join("ext.txt")).unwrap();

    let mut args: Vec<String> = vec!["-D".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(
        is_symlink(&sb.home.join("ext.txt")),
        "external link must survive -D"
    );
    assert_eq!(read_link(&sb.home.join("ext.txt")), outside);
    assert_eq!(fs::read_to_string(&outside).unwrap(), "outside content");
}

#[test]
fn unstow_never_deletes_target_dir_and_recycles_empty_parents() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    // Pre-existing real directories in the target.
    fs::create_dir_all(sb.home.join("a/b")).unwrap();
    sb.write(&module.join("a/b/deep.txt"), "deep");
    sb.stor_ok(&sb.target_args(&module));
    assert!(is_symlink(&sb.home.join("a/b/deep.txt")));

    let mut args: Vec<String> = vec!["-D".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(sb.home.is_dir(), "target dir must never be removed");
    assert!(
        !present(&sb.home.join("a")),
        "empty parents a/b must be recycled"
    );
    assert_eq!(
        fs::read_to_string(module.join("a/b/deep.txt")).unwrap(),
        "deep"
    );
}

#[test]
fn conflict_without_force_preserves_bytes() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    let original: Vec<u8> = vec![0, 1, 2, 250, 251, b'x', b'\n'];
    sb.write(&sb.home.join("x.txt"), &original);
    sb.write(&module.join("x.txt"), "module version");

    sb.stor_ok(&sb.target_args(&module));

    assert!(!is_symlink(&sb.home.join("x.txt")));
    assert_eq!(fs::read(sb.home.join("x.txt")).unwrap(), original);
}

#[test]
fn simulate_stow_changes_nothing() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join(".config/nvim/init.lua"), "init");
    sb.write(&module.join("top.txt"), "top");
    let before = snapshot(&sb.home);

    let mut args: Vec<String> = vec!["-n".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert_eq!(snapshot(&sb.home), before);
}

#[test]
fn simulate_restow_changes_nothing() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("f.txt"), "v1");
    sb.stor_ok(&sb.target_args(&module));
    let before = snapshot(&sb.home);

    let mut args: Vec<String> = vec!["-n".to_string(), "-R".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert_eq!(
        snapshot(&sb.home),
        before,
        "-n -R must be a zero-change preview"
    );
    assert!(is_symlink(&sb.home.join("f.txt")));
}

#[test]
fn simulate_adopt_changes_nothing() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join(".bashrc"), "placeholder");
    sb.write(&sb.home.join(".bashrc"), "live");
    let home_before = snapshot(&sb.home);
    let mod_before = snapshot(&module);

    let mut args: Vec<String> = vec!["-n".to_string(), "--adopt".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert_eq!(snapshot(&sb.home), home_before);
    assert_eq!(
        snapshot(&module),
        mod_before,
        "-n --adopt must not move files"
    );
}

#[test]
fn planner_without_force_never_emits_remove_overwrite() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("x.txt"), "module");
    sb.write(&sb.home.join("x.txt"), "live conflict");
    let config = Config::load(&module, &[]).unwrap();

    let plan = plan_stow(
        &module,
        &sb.home,
        &config,
        &Options::default(),
        &HashSet::new(),
    )
    .unwrap();
    assert!(
        !plan
            .actions
            .iter()
            .any(|a| matches!(a, Action::RemoveOverwrite(_))),
        "plan without -f must not contain RemoveOverwrite: {:?}",
        plan.actions
    );

    // Positive control: -f does allow it.
    let forced = plan_stow(
        &module,
        &sb.home,
        &config,
        &Options {
            overwrite: true,
            ..Default::default()
        },
        &HashSet::new(),
    )
    .unwrap();
    assert!(
        forced
            .actions
            .iter()
            .any(|a| matches!(a, Action::RemoveOverwrite(_))),
        "plan with -f should contain RemoveOverwrite"
    );
}

// ---------------------------------------------------------------------------
// folding / unfolding
// ---------------------------------------------------------------------------

#[test]
fn defaults_to_folding() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join(".config/nvim/init.lua"), "init");
    sb.stor_ok(&sb.target_args(&module));

    let link = sb.home.join(".config");
    assert!(is_symlink(&link), "whole .config should be one folded link");
    assert_eq!(read_link(&link), module.join(".config"));
    assert_eq!(
        fs::read_to_string(link.join("nvim/init.lua")).unwrap(),
        "init"
    );
}

#[test]
fn unfolding_second_module_preserves_first() {
    let sb = Sandbox::new();
    let a = sb.module("a");
    let b = sb.module("b");
    sb.write(&a.join(".config/nvim/init.lua"), "A init");
    sb.write(&b.join(".config/nvim/colors.lua"), "B colors");

    sb.stor_ok(&sb.target_args(&a));
    assert!(
        is_symlink(&sb.home.join(".config")),
        "A should fold .config"
    );

    sb.stor_ok(&sb.target_args(&b));
    let config_dir = sb.home.join(".config");
    assert!(!is_symlink(&config_dir), "B must unfold the folded .config");
    assert!(config_dir.is_dir());

    let init = config_dir.join("nvim/init.lua");
    let colors = config_dir.join("nvim/colors.lua");
    assert!(is_symlink(&init));
    assert!(is_symlink(&colors));
    assert_eq!(fs::read_to_string(&init).unwrap(), "A init");
    assert_eq!(fs::read_to_string(&colors).unwrap(), "B colors");
    assert_eq!(read_link(&init), a.join(".config/nvim/init.lua"));
    assert_eq!(read_link(&colors), b.join(".config/nvim/colors.lua"));
}

#[test]
fn no_folding_cli_option() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join(".config/nvim/init.lua"), "init");

    let mut args: Vec<String> = vec!["--no-folding".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(!is_symlink(&sb.home.join(".config")));
    assert!(!is_symlink(&sb.home.join(".config/nvim")));
    assert!(is_symlink(&sb.home.join(".config/nvim/init.lua")));
}

#[test]
fn no_folding_config_local_path() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join(".config/nvim/init.lua"), "init");
    sb.write(&module.join(".config/top.txt"), "top");
    sb.write(
        &module.join("stor.toml"),
        "no_folding = [\".config/nvim\"]\n",
    );

    sb.stor_ok(&sb.target_args(&module));

    // Listing the child .config/nvim forces parent .config unfolded too.
    assert!(
        !is_symlink(&sb.home.join(".config")),
        ".config must be a real dir"
    );
    assert!(
        !is_symlink(&sb.home.join(".config/nvim")),
        "nvim must be a real dir"
    );
    assert!(is_symlink(&sb.home.join(".config/nvim/init.lua")));
    assert!(is_symlink(&sb.home.join(".config/top.txt")));
    assert!(
        !present(&sb.home.join("stor.toml")),
        "stor.toml is never stowed"
    );
}

#[test]
fn ignored_descendant_prevents_folding() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("sub/keep.txt"), "keep");
    sb.write(&module.join("sub/skip.tmp"), "skip");

    let mut args: Vec<String> = vec!["-I".to_string(), "*.tmp".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(
        !is_symlink(&sb.home.join("sub")),
        "dir with ignored descendant must not fold"
    );
    assert!(is_symlink(&sb.home.join("sub/keep.txt")));
    assert!(!present(&sb.home.join("sub/skip.tmp")));
}

#[test]
fn should_not_fold_parent_of_listed_child() {
    let config = Config {
        ignore: vec![],
        no_folding: vec![".config/nvim".to_string()],
        ..Default::default()
    };
    assert!(config.should_not_fold(Path::new(".config"), false));
    assert!(config.should_not_fold(Path::new(".config/nvim"), false));
    assert!(config.should_not_fold(Path::new(".config/nvim/deep"), false));
    assert!(!config.should_not_fold(Path::new("other"), false));
    assert!(config.should_not_fold(Path::new("other"), true));

    // Non-UTF-8 paths must not panic.
    #[cfg(unix)]
    {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let weird = PathBuf::from(OsString::from_vec(vec![0xff, 0xfe]));
        let _ = config.should_not_fold(&weird, false);
        let _ = config.is_ignored(&weird);
    }
}

// ---------------------------------------------------------------------------
// broken links & prune
// ---------------------------------------------------------------------------

#[test]
fn broken_owned_symlink_is_replaced_on_stow() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("f.txt"), "new content");
    // Owned by this module (points under it) but dangling.
    symlink(module.join("gone.txt"), sb.home.join("f.txt")).unwrap();

    sb.stor_ok(&sb.target_args(&module));

    assert!(is_symlink(&sb.home.join("f.txt")));
    assert_eq!(read_link(&sb.home.join("f.txt")), module.join("f.txt"));
    assert_eq!(
        fs::read_to_string(sb.home.join("f.txt")).unwrap(),
        "new content"
    );
}

#[test]
fn external_broken_symlink_not_deleted_without_force() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("ext.txt"), "module");
    let dangling = PathBuf::from("/nonexistent-stor-test-dir/missing.txt");
    symlink(&dangling, sb.home.join("ext.txt")).unwrap();

    sb.stor_ok(&sb.target_args(&module));

    assert!(is_symlink(&sb.home.join("ext.txt")));
    assert_eq!(read_link(&sb.home.join("ext.txt")), dangling);
    assert!(
        fs::metadata(sb.home.join("ext.txt")).is_err(),
        "still dangling"
    );
}

#[test]
fn prune_removes_broken_owned_and_recycles_empty_parents() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    fs::create_dir_all(sb.home.join("a/b/c")).unwrap();
    sb.write(&module.join("a/b/c/deep.txt"), "deep");
    sb.stor_ok(&sb.target_args(&module));
    assert!(is_symlink(&sb.home.join("a/b/c/deep.txt")));

    // Delete the module source: the target link becomes a broken owned link.
    fs::remove_file(module.join("a/b/c/deep.txt")).unwrap();

    let mut args: Vec<String> = vec!["-P".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(
        !present(&sb.home.join("a")),
        "all empty parents must be recycled"
    );
    assert!(sb.home.is_dir(), "target dir itself must survive prune");
}

#[test]
fn prune_preserves_nonempty_parent() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    fs::create_dir_all(sb.home.join("a/b")).unwrap();
    sb.write(&module.join("a/b/deep.txt"), "deep");
    sb.stor_ok(&sb.target_args(&module));
    sb.write(&sb.home.join("a/b/keep.txt"), "unrelated");
    fs::remove_file(module.join("a/b/deep.txt")).unwrap();

    let mut args: Vec<String> = vec!["--prune".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(
        !present(&sb.home.join("a/b/deep.txt")),
        "broken owned link pruned"
    );
    assert_eq!(
        fs::read_to_string(sb.home.join("a/b/keep.txt")).unwrap(),
        "unrelated"
    );
    assert!(sb.home.join("a/b").is_dir(), "non-empty parent preserved");
    assert!(sb.home.join("a").is_dir());
}

#[test]
fn stow_scans_real_dirs_and_cleans_broken_owned() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    fs::create_dir_all(sb.home.join("a/b")).unwrap();
    sb.write(&module.join("a/b/deep.txt"), "deep");
    sb.write(&module.join("a/b/other.txt"), "other");
    sb.stor_ok(&sb.target_args(&module));

    fs::remove_file(module.join("a/b/deep.txt")).unwrap();
    // Re-running plain stow must clean the now-broken owned link found while
    // recursing into the existing real directory a/b.
    sb.stor_ok(&sb.target_args(&module));

    assert!(!present(&sb.home.join("a/b/deep.txt")));
    assert!(is_symlink(&sb.home.join("a/b/other.txt")));
    assert_eq!(
        fs::read_to_string(sb.home.join("a/b/other.txt")).unwrap(),
        "other"
    );
}

#[test]
fn prune_does_not_follow_symlinked_dirs() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("f.txt"), "data");
    let outside = sb.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    // A broken link inside the external dir that merely looks owned.
    symlink(module.join("missing.txt"), outside.join("inner.txt")).unwrap();
    symlink(&outside, sb.home.join("dirlink")).unwrap();

    let mut args: Vec<String> = vec!["-P".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(is_symlink(&sb.home.join("dirlink")));
    assert!(
        present(&outside.join("inner.txt")),
        "prune must not recurse through symlinks into external trees"
    );
}

#[test]
fn relative_symlink_ownership_resolves_against_link_parent() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join(".config/nvim.txt"), "nvim");
    fs::create_dir_all(sb.home.join(".config")).unwrap();
    // home/.config/nvim.txt -> ../../mod/.config/nvim.txt (relative)
    let link = sb.home.join(".config/nvim.txt");
    symlink("../../mod/.config/nvim.txt", &link).unwrap();
    let dest = fs::read_link(&link).unwrap();
    assert!(dest.is_relative());
    assert!(
        is_owned_by_module(&link, &dest, &module),
        "relative owned link must be recognised"
    );

    let external = sb.home.join("ext.txt");
    symlink("../outside.txt", &external).unwrap();
    let ext_dest = fs::read_link(&external).unwrap();
    assert!(!is_owned_by_module(&external, &ext_dest, &module));
}

// ---------------------------------------------------------------------------
// stow regressions & boundaries
// ---------------------------------------------------------------------------

#[test]
fn restow_without_force_relinks_owned_links() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("app.conf"), "v1");
    sb.stor_ok(&sb.target_args(&module));

    sb.write(&module.join("app.conf"), "v2");
    let mut args: Vec<String> = vec!["-R".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);
    assert!(is_symlink(&sb.home.join("app.conf")));
    assert_eq!(fs::read_to_string(sb.home.join("app.conf")).unwrap(), "v2");

    // A broken owned link is also restored by -R without -f.
    fs::remove_file(sb.home.join("app.conf")).unwrap();
    symlink(module.join("gone.txt"), sb.home.join("app.conf")).unwrap();
    sb.stor_ok(&args);
    assert_eq!(
        read_link(&sb.home.join("app.conf")),
        module.join("app.conf")
    );
    assert_eq!(fs::read_to_string(sb.home.join("app.conf")).unwrap(), "v2");
}

#[test]
fn stow_twice_is_idempotent() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join(".config/nvim/init.lua"), "init");
    sb.write(&module.join("top.txt"), "top");
    sb.stor_ok(&sb.target_args(&module));
    let first = snapshot(&sb.home);
    sb.stor_ok(&sb.target_args(&module));
    assert_eq!(snapshot(&sb.home), first);
}

#[test]
fn type_mismatch_file_over_dir_fails_without_panic() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("foo"), "module file");
    sb.write(&sb.home.join("foo/keep.txt"), "keep me");

    let out = sb.stor(&sb.target_args(&module));
    assert!(!out.status.success(), "type mismatch must exit non-zero");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!combined.contains("panicked"), "must not panic: {combined}");
    assert_eq!(
        fs::read_to_string(sb.home.join("foo/keep.txt")).unwrap(),
        "keep me"
    );
    assert_eq!(
        fs::read_to_string(module.join("foo")).unwrap(),
        "module file"
    );
}

#[test]
fn type_mismatch_dir_over_file_fails_without_panic() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("bar/inner.txt"), "inner");
    sb.write(&sb.home.join("bar"), "real file");

    let out = sb.stor(&sb.target_args(&module));
    assert!(!out.status.success(), "type mismatch must exit non-zero");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!combined.contains("panicked"), "must not panic: {combined}");
    assert_eq!(
        fs::read_to_string(sb.home.join("bar")).unwrap(),
        "real file"
    );
}

#[test]
fn copy_respects_ignore() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("sub/keep.txt"), "keep");
    sb.write(&module.join("sub/skip.tmp"), "skip");

    let mut args: Vec<String> = vec!["-c".to_string(), "-I".to_string(), "*.tmp".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    let copied = sb.home.join("sub/keep.txt");
    assert!(present(&copied));
    assert!(!is_symlink(&copied), "-c must create real copies");
    assert_eq!(fs::read_to_string(&copied).unwrap(), "keep");
    assert!(
        !present(&sb.home.join("sub/skip.tmp")),
        "ignored file must not be copied"
    );
}

#[test]
fn copy_unstow_removes_copies() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("sub/data.txt"), "data");

    let mut stow: Vec<String> = vec!["-c".to_string()];
    stow.extend(sb.target_args(&module));
    sb.stor_ok(&stow);
    assert!(present(&sb.home.join("sub/data.txt")));

    let mut unstow: Vec<String> = vec!["-c".to_string(), "-D".to_string()];
    unstow.extend(sb.target_args(&module));
    sb.stor_ok(&unstow);
    assert!(
        !present(&sb.home.join("sub/data.txt")),
        "copied file removed by -c -D"
    );
    assert!(!present(&sb.home.join("sub")), "empty copy dirs recycled");
    assert!(sb.home.is_dir());
    assert_eq!(
        fs::read_to_string(module.join("sub/data.txt")).unwrap(),
        "data"
    );
}

#[test]
fn mutually_exclusive_modes_are_an_error() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("x.txt"), "x");
    for flags in [&["-D", "-R"][..], &["-D", "-P"][..], &["-R", "--prune"][..]] {
        let mut args: Vec<String> = flags.iter().map(|f| f.to_string()).collect();
        args.extend(sb.target_args(&module));
        let out = sb.stor(&args);
        assert!(!out.status.success(), "flags {flags:?} must be rejected");
    }
    assert!(
        !present(&sb.home.join("x.txt")),
        "rejected runs change nothing"
    );
}

// ---------------------------------------------------------------------------
// adopt
// ---------------------------------------------------------------------------

#[test]
fn adopt_file() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join(".bashrc"), "placeholder");
    sb.write(&sb.home.join(".bashrc"), "live");

    let mut args: Vec<String> = vec!["--adopt".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert_eq!(fs::read_to_string(module.join(".bashrc")).unwrap(), "live");
    assert!(is_symlink(&sb.home.join(".bashrc")));
    assert_eq!(read_link(&sb.home.join(".bashrc")), module.join(".bashrc"));
}

#[test]
fn adopt_empty_module_dir() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    fs::create_dir_all(module.join(".config/nvim")).unwrap();
    sb.write(&sb.home.join(".config/nvim/init.lua"), "v2");
    sb.write(&sb.home.join(".config/nvim/colors.txt"), "colors");

    let mut args: Vec<String> = vec!["--adopt".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(is_symlink(&sb.home.join(".config/nvim")));
    assert_eq!(
        fs::read_to_string(module.join(".config/nvim/init.lua")).unwrap(),
        "v2"
    );
    assert_eq!(
        fs::read_to_string(module.join(".config/nvim/colors.txt")).unwrap(),
        "colors"
    );
}

#[test]
fn adopt_merges_nonempty_dirs() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join(".config/nvim/init.lua"), "module");
    sb.write(&sb.home.join(".config/nvim/init.lua"), "live");
    sb.write(&sb.home.join(".config/nvim/extra.txt"), "extra");

    let mut args: Vec<String> = vec!["--adopt".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert_eq!(
        fs::read_to_string(module.join(".config/nvim/init.lua")).unwrap(),
        "live"
    );
    assert!(is_symlink(&sb.home.join(".config/nvim/init.lua")));
    // Unrelated target-only file is untouched.
    assert!(!is_symlink(&sb.home.join(".config/nvim/extra.txt")));
    assert_eq!(
        fs::read_to_string(sb.home.join(".config/nvim/extra.txt")).unwrap(),
        "extra"
    );
}

#[test]
fn adopt_is_idempotent() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    fs::create_dir_all(module.join(".config/nvim")).unwrap();
    sb.write(&sb.home.join(".config/nvim/init.lua"), "live");

    let mut args: Vec<String> = vec!["--adopt".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);
    let first = snapshot(&sb.home);
    sb.stor_ok(&args);

    assert_eq!(snapshot(&sb.home), first);
    assert!(is_symlink(&sb.home.join(".config/nvim")));
    assert_eq!(
        fs::read_to_string(module.join(".config/nvim/init.lua")).unwrap(),
        "live"
    );
}

#[test]
fn unfolding_conflict_without_force_preserves_other_module_file() {
    let sb = Sandbox::new();
    let a = sb.module("a");
    let b = sb.module("b");
    sb.write(&a.join(".config/nvim/init.lua"), "A version");
    sb.write(&b.join(".config/nvim/init.lua"), "B version");

    sb.stor_ok(&sb.target_args(&a));
    sb.stor_ok(&sb.target_args(&b));

    let init = sb.home.join(".config/nvim/init.lua");
    assert!(is_symlink(&init));
    assert_eq!(read_link(&init), a.join(".config/nvim/init.lua"));
    assert_eq!(fs::read_to_string(&init).unwrap(), "A version");
    assert_eq!(
        fs::read_to_string(b.join(".config/nvim/init.lua")).unwrap(),
        "B version",
        "module B source must be untouched"
    );
}

#[test]
fn unfolding_conflict_with_force_takes_current_module_file() {
    let sb = Sandbox::new();
    let a = sb.module("a");
    let b = sb.module("b");
    sb.write(&a.join(".config/nvim/init.lua"), "A version");
    sb.write(&b.join(".config/nvim/init.lua"), "B version");
    sb.write(&b.join(".config/nvim/extra.lua"), "B extra");

    sb.stor_ok(&sb.target_args(&a));
    let mut args = vec!["-f".to_string()];
    args.extend(sb.target_args(&b));
    sb.stor_ok(&args);

    let init = sb.home.join(".config/nvim/init.lua");
    assert_eq!(read_link(&init), b.join(".config/nvim/init.lua"));
    assert_eq!(fs::read_to_string(&init).unwrap(), "B version");
    assert_eq!(
        fs::read_to_string(sb.home.join(".config/nvim/extra.lua")).unwrap(),
        "B extra"
    );
}

#[test]
fn copy_restow_replaces_copies() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("sub/data.txt"), "v1");

    let mut stow = vec!["-c".to_string()];
    stow.extend(sb.target_args(&module));
    sb.stor_ok(&stow);
    assert!(!is_symlink(&sb.home.join("sub/data.txt")));

    sb.write(&module.join("sub/data.txt"), "v2");
    let mut restow = vec!["-c".to_string(), "-R".to_string()];
    restow.extend(sb.target_args(&module));
    sb.stor_ok(&restow);

    let copied = sb.home.join("sub/data.txt");
    assert!(present(&copied) && !is_symlink(&copied));
    assert_eq!(fs::read_to_string(&copied).unwrap(), "v2");
}

#[test]
fn scoped_prune_does_not_touch_unrelated_dirs() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    // The module skeleton only declares .config/nvim.
    sb.write(&module.join(".config/nvim/init.lua"), "init");

    // Broken owned-looking links in places the module does not declare.
    let unrelated = sb.home.join("unrelated_dir");
    fs::create_dir_all(&unrelated).unwrap();
    symlink(module.join("missing1"), unrelated.join("broken")).unwrap();
    let other_app = sb.home.join(".config/other_app");
    fs::create_dir_all(&other_app).unwrap();
    symlink(module.join("missing2"), other_app.join("broken")).unwrap();

    // In-scope landing-dir stale link for contrast, plus a healthy link.
    fs::create_dir_all(sb.home.join(".config/nvim")).unwrap();
    symlink(
        module.join("missing3"),
        sb.home.join(".config/nvim/stale.lua"),
    )
    .unwrap();
    symlink(
        module.join(".config/nvim/init.lua"),
        sb.home.join(".config/nvim/init.lua"),
    )
    .unwrap();

    let mut args: Vec<String> = vec!["-P".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(
        is_symlink(&unrelated.join("broken")),
        "unrelated_dir must not be scanned by scoped prune"
    );
    assert_eq!(
        read_link(&unrelated.join("broken")),
        module.join("missing1")
    );
    assert!(
        is_symlink(&other_app.join("broken")),
        ".config/other_app (undeclared sibling) must not be scanned"
    );
    assert!(
        !present(&sb.home.join(".config/nvim/stale.lua")),
        "in-scope landing-dir broken link is pruned"
    );
    assert!(is_symlink(&sb.home.join(".config/nvim/init.lua")));
}

#[test]
fn scoped_prune_hits_root_container_and_landing_depths() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    // .config is a pure container (only the nvim subdir), .config/nvim is
    // a landing directory.
    sb.write(&module.join(".config/nvim/init.lua"), "init");
    sb.write(&module.join(".gitconfig"), "gitconfig");

    fs::create_dir_all(sb.home.join(".config/nvim/lua")).unwrap();
    // Depth 1 (target root).
    symlink(module.join("missing-gc"), sb.home.join(".gitconfig")).unwrap();
    // Container (.config) depth 1: a stale folded-dir link.
    symlink(
        module.join("missing-fold"),
        sb.home.join(".config/old_folded"),
    )
    .unwrap();
    // Landing directory, deep.
    symlink(
        module.join("missing-lua"),
        sb.home.join(".config/nvim/lua/old.lua"),
    )
    .unwrap();
    symlink(
        module.join(".config/nvim/init.lua"),
        sb.home.join(".config/nvim/init.lua"),
    )
    .unwrap();

    let mut args: Vec<String> = vec!["-P".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(
        !present(&sb.home.join(".gitconfig")),
        "root depth-1 link pruned"
    );
    assert!(
        !present(&sb.home.join(".config/old_folded")),
        "container depth-1 link pruned"
    );
    assert!(
        !present(&sb.home.join(".config/nvim/lua/old.lua")),
        "deep landing-dir link pruned"
    );
    assert!(
        !present(&sb.home.join(".config/nvim/lua")),
        "emptied lua/ directory recycled"
    );
    assert!(is_symlink(&sb.home.join(".config/nvim/init.lua")));
    assert!(sb.home.is_dir(), "target dir itself must survive prune");
}

#[test]
fn invalid_glob_returns_error() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join("f.txt"), "x");
    sb.write(&module.join("stor.toml"), "ignore = [\"[unclosed\"]\n");

    // Directly through Config::load.
    match Config::load(&module, &[]) {
        Ok(_) => panic!("invalid glob in stor.toml must be an error"),
        Err(e) => assert!(
            format!("{e}").contains("[unclosed"),
            "error should name the invalid pattern: {e}"
        ),
    }

    // And through the binary (non-zero exit, nothing stowed).
    let out = sb.stor(&sb.target_args(&module));
    assert!(!out.status.success(), "invalid stor.toml glob must fail");
    assert!(!present(&sb.home.join("f.txt")));

    // Invalid CLI pattern likewise (fresh module without a bad stor.toml).
    let module2 = sb.module("mod2");
    sb.write(&module2.join("f.txt"), "y");
    assert!(Config::load(&module2, &["[unclosed".to_string()]).is_err());
    let mut args: Vec<String> = vec!["-I".to_string(), "[unclosed".to_string()];
    args.extend(sb.target_args(&module2));
    let out = sb.stor(&args);
    assert!(!out.status.success(), "invalid -I glob must fail");
    assert!(!present(&sb.home.join("f.txt")));
}

#[test]
fn prune_permission_denied_warns_and_continues() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join(".config/nvim/init.lua"), "init");
    let secret = sb.home.join(".config/nvim/secret");
    fs::create_dir_all(&secret).unwrap();
    symlink(module.join("miss"), sb.home.join(".config/nvim/stale.lua")).unwrap();
    symlink(module.join("miss2"), secret.join("hidden.lua")).unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&secret).is_ok() {
        // Running as root: permissions do not restrict access; restore and
        // skip the assertions that depend on denial.
        let _ = fs::set_permissions(&secret, fs::Permissions::from_mode(0o755));
        return;
    }

    let mut args: Vec<String> = vec!["-P".to_string()];
    args.extend(sb.target_args(&module));
    let out = sb.stor(&args);
    // Restore before assertions (and so TempDir cleanup works).
    let _ = fs::set_permissions(&secret, fs::Permissions::from_mode(0o755));

    assert!(
        out.status.success(),
        "permission errors must not abort prune"
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("Permission denied") || combined.contains("permission"),
        "warning expected: {combined}"
    );
    assert!(
        !present(&sb.home.join(".config/nvim/stale.lua")),
        "prune continues past the denied directory"
    );
    assert!(
        present(&secret.join("hidden.lua")),
        "unreadable directory contents are left alone"
    );
}

#[test]
fn exec_remove_guards_return_err_not_panic() {
    let sb = Sandbox::new();
    for action in [
        stor::plan::Action::RemoveEmptyDir(sb.home.clone()),
        stor::plan::Action::RemoveOverwrite(sb.home.clone()),
        stor::plan::Action::RemoveEmptyDir(sb.root.join("outside-dir")),
        stor::plan::Action::RemoveOverwrite(sb.root.join("../outside-file")),
    ] {
        let plan = stor::plan::Plan {
            actions: vec![action],
            warnings: vec![],
        };
        let result = stor::exec::execute(&plan, &sb.home, &Options::default());
        assert!(result.is_err(), "out-of-target removal must return Err");
    }
    assert!(sb.home.is_dir(), "target dir must survive guarded removals");
}

#[test]
fn scoped_prune_through_folded_link_never_touches_module() {
    let sb = Sandbox::new();
    let module = sb.module("mod");
    sb.write(&module.join(".config/nvim/init.lua"), "init");
    // A dangling symlink living *inside* the module itself.
    symlink(
        module.join("missing-target"),
        module.join(".config/nvim/stale-link"),
    )
    .unwrap();
    // Stowing folds home/.config -> module/.config.
    sb.stor_ok(&sb.target_args(&module));
    assert!(is_symlink(&sb.home.join(".config")));

    let mut args: Vec<String> = vec!["-P".to_string()];
    args.extend(sb.target_args(&module));
    sb.stor_ok(&args);

    assert!(
        present(&module.join(".config/nvim/stale-link")),
        "prune must not reach module files through the folded .config link"
    );
    assert!(
        is_symlink(&sb.home.join(".config")),
        "healthy folded link kept"
    );
    assert_eq!(
        fs::read_to_string(sb.home.join(".config/nvim/init.lua")).unwrap(),
        "init"
    );
}
