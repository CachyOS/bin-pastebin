use std::{
    fs::{self, File},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

use rocket::{
    tokio::{self, task::spawn_blocking},
    Shutdown,
};
use time::ext::NumericalStdDuration;

use crate::models::paste_id::PasteId;

const UPLOAD_PREFIX: &str = ".bin-upload-";

fn expired(modified: SystemTime) -> bool {
    modified.elapsed().unwrap_or_default() >= 30.std_days()
}

pub fn live_modified(path: &Path) -> io::Result<SystemTime> {
    let modified = path.metadata()?.modified()?;
    if expired(modified) {
        return Err(ErrorKind::NotFound.into());
    }
    Ok(modified)
}

fn managed_file(name: &str) -> bool {
    if name.len() == 7 {
        return name
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
    }

    // Legacy IDs and temporary upload suffixes are six alphanumerics.
    let suffix = name.strip_prefix(UPLOAD_PREFIX).unwrap_or(name);
    suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
}

// Lock the directory, since replacing a paste changes its inode. All
// writers and cleanup jobs take this lock only for the final name change.
fn lock_dir(dir: &Path) -> io::Result<File> {
    let lock = File::open(dir)?;
    lock.lock()?;
    Ok(lock)
}

pub async fn save(dir: PathBuf, content: Vec<u8>) -> io::Result<String> {
    spawn_blocking(move || {
        let id = PasteId::new(7, &content).to_string();
        let path = dir.join(&id);
        let mut upload = tempfile::Builder::new()
            .prefix(UPLOAD_PREFIX)
            .tempfile_in(&dir)?;
        upload.write_all(&content)?;
        drop(content);

        let _lock = lock_dir(&dir)?;
        let Err(e) = upload.persist_noclobber(&path) else {
            return Ok(id);
        };
        if e.error.kind() != ErrorKind::AlreadyExists {
            return Err(e.error);
        }

        // Reuse a live duplicate without extending its lifetime.
        let meta = path.symlink_metadata()?;
        if !meta.is_file() {
            return Err(e.error);
        }
        if expired(meta.modified()?) {
            e.file.persist(&path)?;
        }
        Ok(id)
    })
    .await?
}

fn remove_expired(dir: &Path, entry: &fs::DirEntry) -> io::Result<()> {
    let meta = entry.metadata()?;
    if !meta.is_file() || !expired(meta.modified()?) {
        return Ok(());
    }

    // An upload may have replaced this entry since the scan saw it.
    let _lock = lock_dir(dir)?;
    let path = entry.path();
    let current = path.symlink_metadata()?;
    if current.is_file() && expired(current.modified()?) {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn cleanup(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(managed_file) {
            continue;
        }
        if let Err(e) = remove_expired(dir, &entry) {
            if e.kind() != ErrorKind::NotFound {
                warn!("Could not expire paste: {e}");
            }
        }
    }
    Ok(())
}

pub async fn start(dir: PathBuf, shutdown: Shutdown) {
    let scan = move || cleanup(&dir);
    spawn_blocking(scan.clone())
        .await
        .expect("Cleanup task failed")
        .expect("Cannot scan paste directory");
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.clone() => break,
                _ = tokio::time::sleep(1.std_days()) => (),
            }
            match spawn_blocking(scan.clone()).await {
                Ok(Ok(())) => (),
                Ok(Err(e)) => error!("Paste cleanup failed: {e}"),
                Err(e) => error!("Cleanup task failed: {e}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_only_removes_expired_pastes() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let now = SystemTime::now();
        let files = [
            ("abc1234", 30, false),
            ("Az12bC", 31, false),
            ("ABC1234", 31, true),
            ("deafbee", 29, true),
            ("other.log", 31, true),
            (".bin-upload-aZb123", 31, false),
            (".bin-upload-abc1234", 31, true),
            (".bin-upload-notes.txt", 31, true),
        ];
        for (name, days, _) in files {
            let file = fs::File::create(dir.path().join(name))?;
            file.set_modified(now - days.std_days())?;
        }
        std::os::unix::fs::symlink("other.log", dir.path().join("abcdef0"))?;
        fs::create_dir(dir.path().join("abcdef1"))?;
        cleanup(dir.path())?;
        for (name, _, should_exist) in files {
            assert_eq!(dir.path().join(name).exists(), should_exist, "{name}");
        }
        assert!(dir.path().join("abcdef0").is_symlink());
        assert!(dir.path().join("abcdef1").is_dir());
        Ok(())
    }

    #[rocket::async_test]
    async fn duplicates_preserve_live_timestamps() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let upload = || save(dir.path().to_owned(), b"log".to_vec());
        let id = upload().await?;
        let path = dir.path().join(&id);
        File::open(&path)?.set_modified(SystemTime::now() - 1.std_days())?;
        let original = live_modified(&path)?;
        assert_eq!(upload().await?, id);
        assert_eq!(live_modified(&path)?, original);

        File::open(&path)?.set_modified(SystemTime::now() - 30.std_days())?;
        assert_eq!(
            live_modified(&path).unwrap_err().kind(),
            ErrorKind::NotFound
        );
        let scan_dir = dir.path().to_owned();
        let (one, two, scan) = tokio::join!(
            upload(),
            upload(),
            spawn_blocking(move || cleanup(&scan_dir))
        );
        scan??;
        assert_eq!(one?, id);
        assert_eq!(two?, id);
        live_modified(&path)?;
        assert_eq!(fs::read(path)?, b"log");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[rocket::async_test]
    async fn upload_does_not_replace_a_symlink() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(PasteId::new(7, b"log").to_string());
        std::os::unix::fs::symlink("missing", &path)?;
        assert!(save(dir.path().to_owned(), b"log".to_vec()).await.is_err());
        assert!(path.is_symlink());
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }
}
