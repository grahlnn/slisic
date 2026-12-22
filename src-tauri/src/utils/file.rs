use std::fs;
use std::io;
#[cfg(unix)]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

#[cfg(unix)]
pub const OWNER_ONLY_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
pub const OWNER_ONLY_FILE_MODE: u32 = 0o600;

#[cfg(unix)]
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[tauri::command]
#[specta::specta]
pub fn exists(path: String) -> Result<bool, String> {
    Ok(PathBuf::from(path).exists())
}

pub fn ensure_owner_only_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        reject_if_symlink(path, "directory")?;

        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(OWNER_ONLY_DIR_MODE);
        builder.create(path)?;

        let metadata = fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to use symlink directory: {}", path.display()),
            ));
        }
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("expected directory at {}", path.display()),
            ));
        }

        fs::set_permissions(path, fs::Permissions::from_mode(OWNER_ONLY_DIR_MODE))
    }

    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

pub fn write_owner_only_file(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_owner_only_dir(parent)?;
    }

    #[cfg(unix)]
    {
        reject_if_symlink_or_dir(path)?;

        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("secret");

        let (tmp_path, mut file) = create_owner_only_temp_file(parent, file_name)?;

        let write_result = (|| -> io::Result<()> {
            file.set_permissions(fs::Permissions::from_mode(OWNER_ONLY_FILE_MODE))?;
            file.write_all(contents.as_ref())?;
            file.flush()?;
            drop(file);

            reject_if_symlink_or_dir(path)?;
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if let Err(error) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(error);
        }

        Ok(())
    }

    #[cfg(not(unix))]
    {
        fs::write(path, contents)
    }
}

pub fn harden_existing_owner_only_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "refusing to change permissions on symlink directory: {}",
                            path.display()
                        ),
                    ));
                }
                if metadata.is_dir() {
                    fs::set_permissions(path, fs::Permissions::from_mode(OWNER_ONLY_DIR_MODE))?;
                }
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

pub fn harden_existing_owner_only_file(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "refusing to change permissions on symlink file: {}",
                            path.display()
                        ),
                    ));
                }
                if metadata.is_file() {
                    fs::set_permissions(path, fs::Permissions::from_mode(OWNER_ONLY_FILE_MODE))?;
                }
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(unix)]
fn reject_if_symlink(path: &Path, kind: &str) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing to use symlink {kind}: {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn reject_if_symlink_or_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to write secret file through symlink: {}",
                path.display()
            ),
        )),
        Ok(metadata) if metadata.is_dir() => Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            format!(
                "refusing to overwrite directory as secret file: {}",
                path.display()
            ),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn create_owner_only_temp_file(parent: &Path, file_name: &str) -> io::Result<(PathBuf, fs::File)> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();

    for _ in 0..32 {
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{nanos}.{seq}"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(OWNER_ONLY_FILE_MODE)
            .open(&tmp_path)
        {
            Ok(file) => return Ok((tmp_path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "failed to allocate unique temporary file for {} in {}",
            file_name,
            parent.display()
        ),
    ))
}
