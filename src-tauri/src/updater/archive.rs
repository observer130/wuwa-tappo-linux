use super::REGION;
use flate2::read::GzDecoder;
use std::{
    collections::HashSet,
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Seek},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;

const UNPACKED: u64 = 512 * 1024 * 1024;
const BINARY: &str = concat!("bin/", env!("WUWA_BINARY"));

fn files() -> HashSet<String> {
    let mut files: HashSet<_> = [
        BINARY,
        "assets/icon.png",
        "README.md",
        "README.zh-CN.md",
        "LICENSE",
        "run.sh",
        "install.sh",
        "docs/architecture.md",
        "docs/troubleshooting.md",
        "docs/building.md",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    files.insert(format!("upstream-{}.json", REGION.name()));
    files
}
const DIRS: [&str; 3] = ["bin", "assets", "docs"];

fn trusted(path: &Path) -> io::Result<bool> {
    let meta = path.symlink_metadata()?;
    Ok(meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o022 == 0)
}

pub fn installation() -> Option<PathBuf> {
    if cfg!(debug_assertions) || unsafe { libc::geteuid() } == 0 {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let root = exe.parent()?.parent()?;
    if exe != root.join(BINARY) || !trusted(root).ok()? || !trusted(root.parent()?).ok()? {
        return None;
    }
    let script = fs::read_to_string(root.join("run.sh")).ok()?;
    script
        .lines()
        .any(|l| l == format!("REGION={}", REGION.name()))
        .then(|| root.to_owned())
}

// Refuse to displace unrelated files, links or mixed source/package trees.
fn validate(root: &Path) -> io::Result<()> {
    let mut expected = files();
    for dir in ["", "bin", "docs", "assets"] {
        let path = root.join(dir);
        if !trusted(&path)? {
            return Err(io::Error::other("Unsafe installation directory"));
        }
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let name = Path::new(dir).join(entry.file_name());
            let name = name.to_str().ok_or(io::ErrorKind::InvalidData)?;
            if dir.is_empty() && DIRS.contains(&name) {
                continue;
            }
            if !expected.remove(name) || !entry.file_type()?.is_file() {
                return Err(io::Error::other(
                    "Unexpected files in installation directory",
                ));
            }
        }
    }
    if !expected.is_empty() {
        return Err(io::Error::other("Incomplete package"));
    }
    Ok(())
}

fn extract(input: impl Read, root: &Path, version: &str) -> io::Result<()> {
    let top = format!("wuwa-tappo-linux-{}-{version}-x86_64", REGION.name());
    let mut expected = files();
    let mut directories: HashSet<_> = ["", "bin", "assets", "docs"].into_iter().collect();
    let mut archive = tar::Archive::new(GzDecoder::new(input).take(UNPACKED));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let raw = entry.path_bytes();
        let path = std::str::from_utf8(&raw).map_err(|_| io::ErrorKind::InvalidData)?;
        let name = path
            .strip_prefix(&top)
            .and_then(|s| s.strip_prefix('/'))
            .ok_or(io::ErrorKind::InvalidData)?;
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            let dir = name.strip_suffix('/').unwrap_or(name);
            if !directories.remove(dir) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if !dir.is_empty() {
                fs::create_dir(root.join(dir))?;
            }
        } else {
            if !kind.is_file() || !expected.remove(name) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut output = File::create_new(root.join(name))?;
            let executable = matches!(name, BINARY | "run.sh" | "install.sh");
            if io::copy(&mut entry, &mut output)? != entry.size() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            output.set_permissions(fs::Permissions::from_mode(if executable {
                0o755
            } else {
                0o644
            }))?;
            output.sync_all()?;
        }
    }
    if !expected.is_empty() || !directories.is_empty() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    validate(root)
}

fn verify(root: &Path, version: &str) -> Result<(), String> {
    // Only run the offline identity probe after verifying the signed digest.
    let out = Command::new(root.join(BINARY))
        .arg("--build-info")
        .current_dir(root)
        .output()
        .map_err(|_| "Cannot run new binary")?;
    let info = std::str::from_utf8(&out.stdout)
        .ok()
        .and_then(|s| s.trim().strip_prefix("WUWA_BUILD_V1"))
        .and_then(|s| s.strip_prefix('['))
        .and_then(|s| s.strip_suffix("]END_WUWA_BUILD"))
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .ok_or("Invalid package identity")?;
    if !out.status.success()
        || info["version"] != version
        || info["region"] != REGION.name()
        || info["binary"] != env!("WUWA_BINARY")
        || info["identifier"] != env!("WUWA_IDENTIFIER")
    {
        return Err("Incompatible package identity".into());
    }
    Ok(())
}

pub struct Staged {
    pub root: PathBuf,
    stage: TempDir,
}

impl Staged {
    pub fn prepare(mut file: File, version: &str) -> Result<Self, String> {
        let root = installation().ok_or("Not a writable release installation")?;
        validate(&root).map_err(|_| "Use a clean installation directory")?;
        let stage = tempfile::Builder::new()
            .prefix(".wuwa-update-")
            .tempdir_in(root.parent().unwrap())
            .map_err(|_| "Cannot create sibling directory")?;
        file.rewind().map_err(|_| "Cannot read update")?;
        extract(file, stage.path(), version)
            .map_err(|_| "Cannot extract package. Check disk space and package layout.")?;
        verify(stage.path(), version)?;
        Ok(Self { root, stage })
    }

    pub fn activate(self, launch: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
        validate(&self.root).map_err(|_| "Installation changed")?;
        let new = self.stage.keep(); // Never let TempDir delete an exchanged installation.
        if exchange(&self.root, &new).is_err() {
            let _ = fs::remove_dir_all(new);
            return Err("Atomic directory exchange unavailable".into());
        }
        if let Err(error) = launch(&self.root) {
            exchange(&self.root, &new)
                .map_err(|_| "Rollback failed. Recover the .wuwa-update- backup.")?;
            let _ = fs::remove_dir_all(new);
            return Err(error);
        }
        // Keep the original directory intact, including any local modifications.
        let backup = new.with_file_name(
            new.file_name()
                .unwrap()
                .to_string_lossy()
                .replace(".wuwa-update-", ".wuwa-backup-"),
        );
        let _ = rename(&new, &backup, libc::RENAME_NOREPLACE);
        Ok(())
    }
}
fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    rename(a, b, libc::RENAME_EXCHANGE)
}
fn rename(a: &Path, b: &Path, flags: u32) -> io::Result<()> {
    let a = CString::new(a.as_os_str().as_bytes())?;
    let b = CString::new(b.as_os_str().as_bytes())?;
    // SAFETY: both NUL-terminated absolute paths live through the syscall.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            flags,
        )
    } == 0
    {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(root: &Path, content: &str) {
        for dir in DIRS {
            fs::create_dir(root.join(dir)).unwrap();
        }
        for name in files() {
            fs::write(root.join(name), content).unwrap();
        }
        validate(root).unwrap();
    }

    #[test]
    fn atomic_activation_keeps_path_and_reverses_failed_start() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("installed");
        fs::create_dir(&root).unwrap();
        package(&root, "old");
        let staged = || {
            let stage = tempfile::Builder::new()
                .prefix(".wuwa-update-")
                .tempdir_in(parent.path())
                .unwrap();
            package(stage.path(), "new");
            Staged {
                root: root.clone(),
                stage,
            }
        };
        let read = |path: &Path| fs::read_to_string(path.join(BINARY)).unwrap();
        assert!(staged()
            .activate(|path| {
                assert_eq!(path, root);
                assert_eq!(read(path), "new");
                Err("startup failed".into())
            })
            .is_err());
        assert_eq!(read(&root), "old");
        staged()
            .activate(|path| {
                assert_eq!(read(path), "new");
                Ok(())
            })
            .unwrap();
        assert_eq!(read(&root), "new");
        let backup = fs::read_dir(parent.path())
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with(".wuwa-backup-"))
            .unwrap();
        assert_eq!(read(&backup.path()), "old");
        fs::write(root.join("my-data"), "private").unwrap();
        assert!(staged().activate(|_| panic!()).is_err());
        assert_eq!(read(&root), "new");
        assert!(root.join("my-data").exists());
    }

    #[test]
    fn archive_requires_exact_layout_and_regular_files() {
        let parent = tempfile::tempdir().unwrap();
        let top = format!("wuwa-tappo-linux-{}-1.0.0-1-x86_64", REGION.name());
        let root = parent.path().join(&top);
        fs::create_dir(&root).unwrap();
        package(&root, "test");
        let unpack = |version: &str| {
            let output = Command::new("tar")
                .current_dir(parent.path())
                .args(["-czf", "-", &top])
                .output()
                .unwrap();
            assert!(output.status.success());
            let dest = tempfile::tempdir().unwrap();
            extract(output.stdout.as_slice(), dest.path(), version)
        };
        unpack("1.0.0-1").unwrap();
        assert!(unpack("1.0.0-2").is_err());
        fs::remove_file(root.join(BINARY)).unwrap();
        assert!(unpack("1.0.0-1").is_err());
        std::os::unix::fs::symlink("/bin/true", root.join(BINARY)).unwrap();
        assert!(unpack("1.0.0-1").is_err());
        assert!(validate(&root).is_err());
    }
}
