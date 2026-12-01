//! E2E tests for `async-doctor cache dir` and `async-doctor cache clean`.

use std::path::Path;
use std::process::Command;

fn bin_with_cache(xdg_cache: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_async-doctor"));
    cmd.env_remove("VIRTUAL_ENV").env_remove("CONDA_PREFIX");
    cmd.env("XDG_CACHE_HOME", xdg_cache);
    cmd
}

#[test]
fn cache_dir_and_clean_roundtrip_with_real_scan() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let xdg_cache = tmp.path().join("xdg-cache");
    let expected_root = xdg_cache.join("async-doctor");

    // `cache dir` prints resolved path even before the directory exists.
    let dir_out = bin_with_cache(&xdg_cache)
        .args(["cache", "dir"])
        .output()
        .expect("run cache dir");
    assert_eq!(dir_out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&dir_out.stdout).trim(),
        expected_root.display().to_string()
    );

    // `cache clean` on missing directory is a safe exit-0 no-op.
    let empty_clean = bin_with_cache(&xdg_cache)
        .args(["cache", "clean"])
        .output()
        .expect("run cache clean on missing dir");
    assert_eq!(empty_clean.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&empty_clean.stdout).contains("no cache found at"),
        "stdout: {}",
        String::from_utf8_lossy(&empty_clean.stdout)
    );

    // Run a directory scan to populate whole-scan cache.
    let proj = tmp.path().join("proj");
    std::fs::create_dir_all(&proj).expect("mkdir proj");
    std::fs::write(
        proj.join("app.py"),
        "import time\n\nasync def handler():\n    time.sleep(1)\n",
    )
    .expect("write app.py");

    let first_scan = bin_with_cache(&xdg_cache)
        .args(["--format", "json"])
        .arg(&proj)
        .output()
        .expect("first scan");
    assert_eq!(first_scan.status.code(), Some(1));
    assert!(
        expected_root.is_dir(),
        "scan should populate {}",
        expected_root.display()
    );

    // `cache clean` removes cached files and reports path + count + size.
    let clean = bin_with_cache(&xdg_cache)
        .args(["cache", "clean"])
        .output()
        .expect("run cache clean");
    assert_eq!(clean.status.code(), Some(0));
    let clean_stdout = String::from_utf8_lossy(&clean.stdout);
    assert!(
        clean_stdout.contains("cleared cache at")
            && clean_stdout.contains(&expected_root.display().to_string())
            && clean_stdout.contains("freed "),
        "unexpected stdout: {clean_stdout}"
    );
    assert!(!expected_root.exists(), "cache root should be deleted");

    // Subsequent scan still works cleanly and produces identical JSON.
    let second_scan = bin_with_cache(&xdg_cache)
        .args(["--format", "json"])
        .arg(&proj)
        .output()
        .expect("second scan");
    assert_eq!(second_scan.status.code(), Some(1));
    assert_eq!(first_scan.stdout, second_scan.stdout);
    assert!(expected_root.is_dir(), "scan should recreate cache");
}

#[cfg(unix)]
#[test]
fn cache_clean_refuses_symlink_cache_root_with_exit_2() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().expect("tempdir");
    let xdg_cache = tmp.path().join("xdg-cache");
    std::fs::create_dir_all(&xdg_cache).expect("mkdir xdg");
    let target = tmp.path().join("real-target");
    std::fs::create_dir_all(&target).expect("mkdir target");
    let sentinel = target.join("keep.txt");
    std::fs::write(&sentinel, b"do-not-delete").expect("write sentinel");

    symlink(&target, xdg_cache.join("async-doctor")).expect("symlink cache root");

    let out = bin_with_cache(&xdg_cache)
        .args(["cache", "clean"])
        .output()
        .expect("run cache clean on symlink");
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("symlink"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(sentinel.exists(), "symlink target must not be deleted");
}
