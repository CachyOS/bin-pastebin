use std::{
    fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime},
};

use rocket::{tokio, Shutdown};

const DAY: Duration = Duration::from_secs(86_400);
const RETENTION: Duration = Duration::from_secs(30 * DAY.as_secs());

pub fn expired(modified: SystemTime) -> bool {
    modified.elapsed().unwrap_or_default() >= RETENTION
}

// The original IDs were six alphanumerics. Current IDs are seven hex digits.
fn paste_name(name: &str) -> bool {
    match name.len() {
        6 => name.bytes().all(|b| b.is_ascii_alphanumeric()),
        7 => name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        _ => false,
    }
}

fn remove_expired(path: &Path) -> io::Result<()> {
    // Both cleanup and repeat uploads can expire the same ID. Don't let
    // a stale metadata check delete a newly uploaded copy.
    static CHECK: Mutex<()> = Mutex::new(());
    let _guard = CHECK.lock().unwrap();
    let meta = match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    if meta.is_file() && expired(meta.modified()?) {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub fn save(path: &Path, content: &[u8]) -> io::Result<()> {
    // Identical content gets the same ID. Keep the original timestamp
    // unless the previous paste expired between cleanup runs.
    remove_expired(path)?;
    match fs::File::create_new(path) {
        Ok(mut file) => file.write_all(content),
        Err(e)
            if e.kind() == ErrorKind::AlreadyExists
                && path.symlink_metadata()?.is_file() =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn cleanup(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(paste_name) {
            continue;
        }
        if let Err(e) = remove_expired(&entry.path()) {
            warn!("Could not expire paste: {e}");
        }
    }
    Ok(())
}

async fn scan(dir: PathBuf) -> io::Result<()> {
    tokio::task::spawn_blocking(move || cleanup(&dir)).await?
}

pub async fn start(dir: PathBuf, shutdown: Shutdown) {
    scan(dir.clone())
        .await
        .expect("Cannot scan paste directory");
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.clone() => break,
                _ = tokio::time::sleep(DAY) => (),
            }
            if let Err(e) = scan(dir.clone()).await {
                error!("Paste cleanup failed: {e}");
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
        for (name, days) in [
            ("abc1234", 30),
            ("Az12bC", 31),
            ("deafbee", 29),
            ("other.log", 31),
        ] {
            let file = fs::File::create(dir.path().join(name))?;
            file.set_modified(now - DAY * days)?;
        }
        std::os::unix::fs::symlink("other.log", dir.path().join("abcdef0"))?;
        fs::create_dir(dir.path().join("abcdef1"))?;
        cleanup(dir.path())?;
        assert!(!dir.path().join("abc1234").exists());
        assert!(!dir.path().join("Az12bC").exists());
        assert!(dir.path().join("deafbee").exists());
        assert!(dir.path().join("other.log").exists());
        assert!(dir.path().join("abcdef0").is_symlink());
        assert!(dir.path().join("abcdef1").is_dir());
        Ok(())
    }

    #[test]
    fn duplicate_upload_only_replaces_an_expired_paste() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("abc1234");
        save(&path, b"log")?;
        fs::File::open(&path)?.set_modified(SystemTime::now() - DAY)?;
        let original = path.metadata()?.modified()?;
        save(&path, b"log")?;
        assert_eq!(path.metadata()?.modified()?, original);

        fs::File::open(&path)?.set_modified(SystemTime::now() - RETENTION)?;
        assert!(expired(path.metadata()?.modified()?));
        save(&path, b"log")?;
        assert!(!expired(path.metadata()?.modified()?));
        assert_eq!(fs::read(path)?, b"log");
        Ok(())
    }
}
