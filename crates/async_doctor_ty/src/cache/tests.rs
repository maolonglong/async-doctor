use super::*;

#[test]
fn cache_roundtrip_atomic_and_keyed() {
    let dir = std::env::temp_dir().join(format!("async-doctor-cache-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("async-doctor");

    let mut cache = PackageCache::new("demo", "1.0.0");
    cache.functions.insert(
        "demo.mod.fn".into(),
        CachedFunction {
            key: "demo.mod.fn".into(),
            qualname: "fn".into(),
            module: "demo.mod".into(),
            file: "site-packages/demo/mod.py".into(),
            name_start: 4,
            line: 1,
            is_async: false,
            is_generator: false,
            param_names: vec![],
            invokes_params: vec![],
            is_offload_wrapper: false,
            decorator_quals: vec![],
            offload_wrapper_quals: vec![],
            helpers: vec![],
            edges: vec![CachedEdge {
                callee: CachedCallee::External {
                    qualname: "time.sleep".into(),
                },
                is_offload_wrapper: false,
                kind: CallKind::Call,
                file: "site-packages/demo/mod.py".into(),
                line: 2,
                end_line: 2,
                text: "time.sleep(1)".into(),
                conditions: vec![ConditionTag::Unconditional, ConditionTag::AllPaths],
                occurrence: 0,
                positional_literals: vec![],
                keyword_literals: vec![],
                positional_callable_quals: vec![],
                positional_externals: vec![],
                positional_constructed_receivers: vec![],
                keyword_callable_quals: vec![],
                param_guards: vec![],
                is_awaited: false,
                callee_is_coroutine: None,
                is_eager_offload_arg: false,
                is_bound_call: false,
                constructed_receiver: None,
            }],
        },
    );
    save_package_cache(&root, &cache, "fpdeadbeef").unwrap();
    let loaded = load_package_cache(&root, "demo", "1.0.0", "fpdeadbeef").unwrap();
    assert_eq!(loaded.functions["demo.mod.fn"].key, "demo.mod.fn");
    assert_eq!(
        loaded.functions["demo.mod.fn"].file,
        "site-packages/demo/mod.py"
    );
    assert!(load_package_cache(&root, "demo", "1.0.0", "otherfp").is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stale_schema_cache_is_not_reused() {
    let dir = std::env::temp_dir().join(format!("async-doctor-cache-stale-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("async-doctor");

    let mut cache = PackageCache::new("demo", "1.0.0");
    assert_eq!(cache.schema_version, CACHE_SCHEMA_VERSION);
    assert!(cache.is_compatible());
    for stale in [3u32, 10, 21, 22, 23, 33] {
        cache.schema_version = stale;
        assert!(!cache.is_compatible());
    }

    cache.schema_version = CACHE_SCHEMA_VERSION;
    save_package_cache(&root, &cache, "fpstale").unwrap();
    let path = package_cache_path(&root, "demo", "1.0.0", "fpstale");
    for stale in [3u32, 10, 21, 22, 23, 33] {
        let mut spoofed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        spoofed["schema_version"] = serde_json::json!(stale);
        fs::write(&path, serde_json::to_string(&spoofed).unwrap()).unwrap();
        assert!(load_package_cache(&root, "demo", "1.0.0", "fpstale").is_none());
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stat_build_id_tracks_size_and_subsec_mtime() {
    use std::time::{Duration, UNIX_EPOCH};
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("fake-bin");
    fs::write(&bin, b"binary-v1").unwrap();
    let f = fs::OpenOptions::new().write(true).open(&bin).unwrap();
    f.set_modified(UNIX_EPOCH + Duration::new(1_700_000_000, 111_000_000))
        .unwrap();
    let id1 = compute_exe_build_id(&bin).unwrap();
    f.set_modified(UNIX_EPOCH + Duration::new(1_700_000_000, 222_000_000))
        .unwrap();
    let id2 = compute_exe_build_id(&bin).unwrap();
    assert_ne!(id1, id2, "sub-second mtime change must update build_id");
    fs::write(&bin, b"binary-v2-longer").unwrap();
    let id3 = compute_exe_build_id(&bin).unwrap();
    assert_ne!(id2, id3);
    assert!(build_id().starts_with("exe-"));
}

#[cfg(unix)]
#[test]
fn stat_build_id_matches_across_symlinked_parent_paths() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let real_dir = tmp.path().join("real");
    fs::create_dir_all(&real_dir).unwrap();
    let bin = real_dir.join("async-doctor");
    fs::write(&bin, b"binary").unwrap();

    let alias_dir = tmp.path().join("alias");
    symlink(&real_dir, &alias_dir).unwrap();
    let aliased_bin = alias_dir.join("async-doctor");

    assert_eq!(
        compute_exe_build_id(&bin).unwrap(),
        compute_exe_build_id(&aliased_bin).unwrap()
    );
}

#[test]
fn clean_cache_dir_handles_missing_populated_and_unsafe_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("async-doctor");

    let missing = clean_cache_dir(&root).unwrap();
    assert!(!missing.existed);
    assert_eq!(missing.files_removed, 0);
    assert_eq!(missing.bytes_removed, 0);

    let nested = root.join("v32/0.1.6/scan");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("a.json"), b"hello").unwrap();
    fs::write(nested.join("b.json"), b"world!").unwrap();

    let cleaned = clean_cache_dir(&root).unwrap();
    assert!(cleaned.existed);
    assert_eq!(cleaned.files_removed, 2);
    assert_eq!(cleaned.bytes_removed, 11);
    assert!(!root.exists());

    // Regular file at cache root must be rejected without deletion.
    fs::write(&root, b"not-a-dir").unwrap();
    let err = clean_cache_dir(&root).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(root.exists());
    fs::remove_file(&root).unwrap();
}

#[cfg(unix)]
#[test]
fn clean_cache_dir_refuses_symlink_root_and_does_not_follow_inner_symlinks() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let keep_file = outside.join("keep.txt");
    fs::write(&keep_file, b"precious").unwrap();

    // Symlink as cache root must be refused and target left intact.
    let link_root = tmp.path().join("async-doctor-link");
    symlink(&outside, &link_root).unwrap();
    let err = clean_cache_dir(&link_root).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(keep_file.exists());

    // Symlink inside a real cache directory must not delete target files.
    let real_root = tmp.path().join("async-doctor");
    fs::create_dir_all(&real_root).unwrap();
    fs::write(real_root.join("scan.json"), b"1234").unwrap();
    symlink(&outside, real_root.join("linked_dir")).unwrap();

    let stats = clean_cache_dir(&real_root).unwrap();
    assert!(stats.existed);
    assert_eq!(stats.files_removed, 2);
    assert_eq!(stats.bytes_removed, 4);
    assert!(!real_root.exists());
    assert!(
        keep_file.exists(),
        "symlink target outside cache must survive"
    );
}

#[test]
fn default_cache_root_respects_xdg_and_windows_localappdata() {
    let os = std::ffi::OsString::from;
    assert_eq!(
        resolve_default_cache_root(
            Some(os("/xdg")),
            Some(os("C:/Local")),
            Some(os("/home")),
            None,
            true
        ),
        PathBuf::from("/xdg").join("async-doctor")
    );
    assert_eq!(
        resolve_default_cache_root(
            None,
            Some(os("C:/Local")),
            None,
            Some(os("C:/Users/u")),
            true
        ),
        PathBuf::from("C:/Local").join("async-doctor").join("cache")
    );
    assert_eq!(
        resolve_default_cache_root(None, None, None, Some(os("C:/Users/u")), true),
        PathBuf::from("C:/Users/u")
            .join(".cache")
            .join("async-doctor")
    );
    assert_eq!(
        resolve_default_cache_root(None, Some(os("C:/Local")), Some(os("/home")), None, false),
        PathBuf::from("/home").join(".cache").join("async-doctor")
    );
}
