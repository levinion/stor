//! Process-level CLI tests for the `stor` binary.
//!
//! These replace the former shell-based test suite for behaviours that
//! are inherently about the spawned process: exit codes, `--version` /
//! `--help` output, the default `$HOME` target, and the global
//! `$XDG_CONFIG_HOME/stor/stor.toml` config. Deeper filesystem semantics
//! are covered by `tests/integration.rs`.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use tempfile::TempDir;

struct TestEnv {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    xdg: PathBuf,
    fakehome: PathBuf,
}

impl TestEnv {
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
            fakehome,
        }
    }

    fn module(&self, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(&self, path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    /// Run the binary with an isolated HOME/XDG_CONFIG_HOME unless the
    /// caller overrides them via `extra_env`.
    fn run(&self, args: &[&str], extra_env: &[(&str, &Path)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_stor"));
        cmd.args(args)
            .env("XDG_CONFIG_HOME", &self.xdg)
            .env("HOME", &self.fakehome);
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        cmd.output().expect("run stor binary")
    }

    fn run_ok(&self, args: &[&str], extra_env: &[(&str, &Path)]) -> Output {
        let out = self.run(args, extra_env);
        assert!(
            out.status.success(),
            "stor {args:?} should succeed (exit {:?}): stdout={} stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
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

fn combined(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn version_output_and_exit_code() {
    let env = TestEnv::new();
    for flag in ["-V", "--version"] {
        let out = env.run(&[flag], &[]);
        assert_eq!(out.status.code(), Some(0), "{flag} must exit 0");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("stor version"),
            "{flag} output must contain 'stor version': {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

#[test]
fn help_output_and_exit_code() {
    let env = TestEnv::new();
    let out = env.run(&["--help"], &[]);
    assert_eq!(out.status.code(), Some(0), "--help must exit 0");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    for expected in ["--adopt", "--prune", "--no-folding", "--target"] {
        assert!(stdout.contains(expected), "--help must mention {expected}");
    }
}

#[test]
fn defaults_to_home_without_target_flag() {
    let env = TestEnv::new();
    let tmp_home = env.root.join("tmp_home");
    fs::create_dir_all(&tmp_home).unwrap();
    let module = env.module("mod");
    env.write(&module.join(".bashrc"), "bashrc\n");

    // No -t: the target must come from the HOME environment variable.
    let module_arg = module.to_str().unwrap().to_string();
    env.run_ok(&[&module_arg], &[("HOME", &tmp_home)]);

    let deployed = tmp_home.join(".bashrc");
    assert!(is_symlink(&deployed), "expected symlink at $HOME/.bashrc");
    assert_eq!(fs::read_link(&deployed).unwrap(), module.join(".bashrc"));
    assert_eq!(fs::read_to_string(&deployed).unwrap(), "bashrc\n");
    // The sandbox target (used via -t elsewhere) stays untouched here.
    assert!(!env.home.join(".bashrc").exists());
}

#[test]
fn global_xdg_config_ignore_and_no_folding() {
    let env = TestEnv::new();
    let module = env.module("mod");
    env.write(&module.join(".config/nvim/init.lua"), "init");
    env.write(&module.join(".config/top.txt"), "top");
    env.write(&module.join(".DS_Store"), "junk");
    env.write(&module.join("app.txt"), "app");
    // Global config only (no project stor.toml in the module).
    env.write(
        &env.xdg.join("stor/stor.toml"),
        "ignore = [\"**/.DS_Store\"]\nno_folding = [\".config/nvim\"]\n",
    );

    let args = env.target_args(&module);
    let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    env.run_ok(&arg_refs, &[]);

    assert!(
        !env.home.join(".DS_Store").exists(),
        "globally ignored file must not be deployed"
    );
    assert!(is_symlink(&env.home.join("app.txt")));
    // Global no_folding for .config/nvim unfolds both nvim and its parent.
    let config_dir = env.home.join(".config");
    assert!(!is_symlink(&config_dir), ".config must be a real directory");
    assert!(
        !is_symlink(&config_dir.join("nvim")),
        ".config/nvim must be a real directory"
    );
    assert!(is_symlink(&config_dir.join("nvim/init.lua")));
    assert!(is_symlink(&config_dir.join("top.txt")));
}

#[test]
fn exit_codes_success_and_failures() {
    let env = TestEnv::new();
    let module = env.module("mod");
    env.write(&module.join("x.txt"), "x");

    // Normal deployment exits 0.
    let args = env.target_args(&module);
    let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let out = env.run(&arg_refs, &[]);
    assert_eq!(out.status.code(), Some(0), "normal stow must exit 0");
    assert!(is_symlink(&env.home.join("x.txt")));

    // Mutually exclusive modes exit non-zero.
    for flags in [&["-D", "-R"][..], &["-D", "-P"][..], &["-R", "--prune"][..]] {
        let mut full: Vec<&str> = flags.to_vec();
        full.extend(arg_refs.iter().copied());
        let out = env.run(&full, &[]);
        assert!(
            !out.status.success(),
            "mutually exclusive flags {flags:?} must exit non-zero"
        );
        assert!(!combined(&out).contains("panicked"));
    }

    // An invalid ignore glob exits non-zero and deploys nothing.
    let module2 = env.module("mod2");
    env.write(&module2.join("y.txt"), "y");
    let args = [
        "-I".to_string(),
        "[unclosed".to_string(),
        "-t".to_string(),
        env.home.to_str().unwrap().to_string(),
        module2.to_str().unwrap().to_string(),
    ];
    let arg_refs2: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let out = env.run(&arg_refs2, &[]);
    assert!(!out.status.success(), "invalid glob must exit non-zero");
    assert!(!combined(&out).contains("panicked"));
    assert!(!env.home.join("y.txt").exists());
}

#[test]
fn invalid_module_or_target_is_skipped() {
    let env = TestEnv::new();
    let not_a_dir = env.root.join("notadir");
    env.write(&not_a_dir, "f");
    let home_as_module = env.module("some");
    env.write(&home_as_module.join("f.txt"), "f");

    let missing_target = env.root.join("missing_target");
    let out = env.run(
        &[
            "-t",
            missing_target.to_str().unwrap(),
            home_as_module.to_str().unwrap(),
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "missing target is skipped, not an error"
    );
    assert!(!combined(&out).contains("panicked"));

    let out = env.run(
        &[
            "-t",
            env.home.to_str().unwrap(),
            not_a_dir.to_str().unwrap(),
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "file-as-module is skipped, not an error"
    );
    assert!(!combined(&out).contains("panicked"));
}

#[test]
fn folds_and_symlink_targets_are_absolute_module_paths() {
    // A process-level sanity check that the deployed folded link points at
    // the module directory given on the command line (former shell-suite
    // stow-link scenario).
    let env = TestEnv::new();
    let module = env.module("mod");
    env.write(&module.join(".config/nvim/init.lua"), "init");
    let args = env.target_args(&module);
    let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    env.run_ok(&arg_refs, &[]);

    let link = env.home.join(".config");
    assert!(is_symlink(&link));
    assert_eq!(fs::read_link(&link).unwrap(), module.join(".config"));
}
