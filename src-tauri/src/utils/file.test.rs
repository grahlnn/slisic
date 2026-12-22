#[cfg(unix)]
use super::file::{
    OWNER_ONLY_DIR_MODE, OWNER_ONLY_FILE_MODE, ensure_owner_only_dir,
    harden_existing_owner_only_dir, harden_existing_owner_only_file, write_owner_only_file,
};
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "slisic_file_perm_{label}_{}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time should be after unix epoch")
            .as_nanos(),
        seq
    ));
    std::fs::create_dir_all(&dir).expect("test root directory should be created");
    dir
}

#[cfg(unix)]
#[test]
fn ensure_owner_only_dir_creates_0700_and_tightens_existing_0755_dir() {
    let root = unique_temp_dir("dir");
    let app_data_dir = root.join("local-data");

    ensure_owner_only_dir(&app_data_dir).expect("owner-only dir should be created");
    let created_mode = std::fs::symlink_metadata(&app_data_dir)
        .expect("created dir metadata should be readable")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(created_mode, OWNER_ONLY_DIR_MODE);

    std::fs::set_permissions(&app_data_dir, std::fs::Permissions::from_mode(0o755))
        .expect("dir permissions should widen for upgrade test");
    ensure_owner_only_dir(&app_data_dir).expect("existing dir should be tightened");
    let tightened_mode = std::fs::symlink_metadata(&app_data_dir)
        .expect("tightened dir metadata should be readable")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(tightened_mode, OWNER_ONLY_DIR_MODE);

    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn ensure_owner_only_dir_rejects_symlinks() {
    let root = unique_temp_dir("dir-symlink");
    let target = root.join("target-dir");
    let link = root.join("link-dir");
    std::fs::create_dir_all(&target).expect("target dir should be created");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
        .expect("target dir permissions should be set");
    symlink(&target, &link).expect("symlink should be created");

    let error = ensure_owner_only_dir(&link).expect_err("symlink directory should be rejected");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    let target_mode = std::fs::symlink_metadata(&target)
        .expect("target dir metadata should be readable")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(target_mode, 0o755);

    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn write_owner_only_file_sets_0700_parent_and_0600_file_and_tightens_overwrite() {
    let root = unique_temp_dir("file");
    let credentials_dir = root.join("credentials");
    let secret_path = credentials_dir.join("youtube.cookies.txt");

    write_owner_only_file(&secret_path, "first-secret").expect("secret file should be written");
    assert_eq!(
        std::fs::symlink_metadata(&credentials_dir)
            .expect("parent dir metadata should be readable")
            .permissions()
            .mode()
            & 0o777,
        OWNER_ONLY_DIR_MODE
    );
    assert_eq!(
        std::fs::symlink_metadata(&secret_path)
            .expect("secret file metadata should be readable")
            .permissions()
            .mode()
            & 0o777,
        OWNER_ONLY_FILE_MODE
    );
    assert_eq!(
        std::fs::read_to_string(&secret_path).expect("secret file should be readable"),
        "first-secret"
    );

    std::fs::set_permissions(&credentials_dir, std::fs::Permissions::from_mode(0o755))
        .expect("parent dir should widen for overwrite test");
    std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o644))
        .expect("secret file should widen for overwrite test");

    write_owner_only_file(&secret_path, "second-secret")
        .expect("secret file overwrite should pass");
    assert_eq!(
        std::fs::symlink_metadata(&credentials_dir)
            .expect("parent dir metadata should be readable")
            .permissions()
            .mode()
            & 0o777,
        OWNER_ONLY_DIR_MODE
    );
    assert_eq!(
        std::fs::symlink_metadata(&secret_path)
            .expect("secret file metadata should be readable")
            .permissions()
            .mode()
            & 0o777,
        OWNER_ONLY_FILE_MODE
    );
    assert_eq!(
        std::fs::read_to_string(&secret_path).expect("overwritten secret file should be readable"),
        "second-secret"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn write_owner_only_file_rejects_symlink_target_without_modifying_it() {
    let root = unique_temp_dir("file-symlink");
    let outside_target = root.join("outside.txt");
    let credentials_dir = root.join("credentials");
    std::fs::create_dir_all(&credentials_dir).expect("credentials dir should be created");
    std::fs::write(&outside_target, "original").expect("outside target should be written");
    std::fs::set_permissions(&outside_target, std::fs::Permissions::from_mode(0o644))
        .expect("outside target mode should be set");

    let cookie_link = credentials_dir.join("youtube.cookies.txt");
    symlink(&outside_target, &cookie_link).expect("cookie symlink should be created");

    let error = write_owner_only_file(&cookie_link, "attacker-overwrite")
        .expect_err("writing through a symlink should be rejected");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        std::fs::read_to_string(&outside_target).expect("outside target should remain intact"),
        "original"
    );
    assert_eq!(
        std::fs::symlink_metadata(&outside_target)
            .expect("outside target metadata should be readable")
            .permissions()
            .mode()
            & 0o777,
        0o644
    );

    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn harden_existing_helpers_tighten_existing_paths_and_ignore_missing_paths() {
    let root = unique_temp_dir("harden-existing");
    let missing_dir = root.join("missing-dir");
    let missing_file = missing_dir.join("missing.txt");

    harden_existing_owner_only_dir(&missing_dir).expect("missing dir should be ignored");
    harden_existing_owner_only_file(&missing_file).expect("missing file should be ignored");

    let existing_dir = root.join("credentials");
    let existing_file = existing_dir.join("youtube.cookies.txt");
    std::fs::create_dir_all(&existing_dir).expect("existing dir should be created");
    std::fs::write(&existing_file, "cookies").expect("existing file should be created");
    std::fs::set_permissions(&existing_dir, std::fs::Permissions::from_mode(0o755))
        .expect("existing dir mode should be widened");
    std::fs::set_permissions(&existing_file, std::fs::Permissions::from_mode(0o644))
        .expect("existing file mode should be widened");

    harden_existing_owner_only_dir(&existing_dir).expect("existing dir should be hardened");
    harden_existing_owner_only_file(&existing_file).expect("existing file should be hardened");

    assert_eq!(
        std::fs::symlink_metadata(&existing_dir)
            .expect("hardened dir metadata should be readable")
            .permissions()
            .mode()
            & 0o777,
        OWNER_ONLY_DIR_MODE
    );
    assert_eq!(
        std::fs::symlink_metadata(&existing_file)
            .expect("hardened file metadata should be readable")
            .permissions()
            .mode()
            & 0o777,
        OWNER_ONLY_FILE_MODE
    );

    let _ = std::fs::remove_dir_all(root);
}
