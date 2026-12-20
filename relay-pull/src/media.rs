//! R2 media keys as local files. A key only ever comes from an event's
//! `r2_keys`; it maps to the same relative path under the media root, after
//! validation, and never to anything outside it.
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

/// The relay's media limit.
pub const MAX_BYTES: u64 = 20 * 1024 * 1024;
const MAX_KEY: usize = 1024;

/// Reject keys that could escape the root or alias another path: empty keys
/// or segments, `.`/`..`, absolute keys, backslashes, NULs and control characters.
pub fn validate_key(key: &str) -> Result<()> {
    ensure!(
        !key.is_empty() && key.len() <= MAX_KEY,
        "media key must be 1-{MAX_KEY} bytes"
    );
    ensure!(!key.starts_with('/'), "media key must be relative");
    ensure!(
        !key.chars().any(|c| c == '\\' || c.is_control()),
        "media key has a backslash or control character"
    );
    for segment in key.split('/') {
        ensure!(
            !segment.is_empty() && segment != "." && segment != "..",
            "media key has an empty, `.` or `..` segment"
        );
    }
    Ok(())
}

/// `root/key` for a valid key. The result is lexically inside `root`.
pub fn relative_path(key: &str) -> Result<PathBuf> {
    validate_key(key)?;
    Ok(PathBuf::from(key))
}

/// `base/api/relay/media/<key>`: each segment percent-encoded on its own,
/// separating `/` kept literal.
pub fn url(base: &reqwest::Url, key: &str) -> Result<reqwest::Url> {
    validate_key(key)?;
    let mut url = base.clone();
    url.path_segments_mut()
        .ok()
        .context("relay URL cannot be a base")?
        .pop_if_empty()
        .extend(["api", "relay", "media"])
        .extend(key.split('/'));
    Ok(url)
}

/// Create the parent directories of `relative` under `root` and resolve them,
/// so a symlink planted inside the tree cannot redirect a write outside it.
pub fn prepare(root: &Path, relative: &Path) -> Result<PathBuf> {
    let destination = root.join(relative);
    let parent = destination.parent().context("media path has no parent")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("create media directory {}", parent.display()))?;
    let real_root = root.canonicalize()?;
    let real_parent = parent.canonicalize()?;
    ensure!(
        real_parent.starts_with(&real_root),
        "media path leaves the media root"
    );
    let file = real_parent.join(destination.file_name().context("media path has no name")?);
    if let Ok(metadata) = std::fs::symlink_metadata(&file) {
        ensure!(
            metadata.is_file(),
            "media path exists and is not a regular file"
        );
    }
    Ok(file)
}

/// Resolve a stored media path for serving; the same checks as for writing.
pub fn resolve(root: &Path, relative: &str) -> Result<PathBuf> {
    let destination = root.join(relative_path(relative)?);
    let real_root = root.canonicalize()?;
    let real = destination.canonicalize()?;
    ensure!(
        real.starts_with(&real_root),
        "media path leaves the media root"
    );
    ensure!(real.is_file(), "media path is not a regular file");
    Ok(real)
}

/// Size and SHA-256 (lowercase hex) of an existing file.
pub fn digest_file(path: &Path) -> Result<(u64, String)> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        hasher.update(&buffer[..read]);
    }
    Ok((size, hex(&hasher.finalize())))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A downloaded file's metadata, as recorded in the `media` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloaded {
    pub key: String,
    pub relay_event_id: i64,
    pub path: String,
    pub size: i64,
    pub sha256: String,
    pub content_type: String,
    pub etag: Option<String>,
}

/// A temporary file next to its destination, removed unless persisted, so a
/// failed or cancelled download leaves nothing behind.
pub struct Partial {
    path: PathBuf,
    persisted: bool,
}

impl Partial {
    pub fn create(destination: &Path, nonce: &str) -> Result<(Self, std::fs::File)> {
        let name = destination
            .file_name()
            .context("media path has no name")?
            .to_string_lossy();
        let path = destination.with_file_name(format!(".{name}.{nonce}.partial"));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("create {}", path.display()))?;
        Ok((
            Self {
                path,
                persisted: false,
            },
            file,
        ))
    }

    /// fsync the file, rename it over `destination`, then fsync the directory.
    pub fn persist(mut self, file: std::fs::File, destination: &Path) -> Result<()> {
        file.sync_all()?;
        drop(file);
        std::fs::rename(&self.path, destination)?;
        self.persisted = true;
        if let Some(parent) = destination.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if !self.persisted {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Check a declared length against the relay's limit.
pub fn check_length(declared: Option<u64>) -> Result<()> {
    if let Some(length) = declared
        && length > MAX_BYTES
    {
        bail!("media is {length} bytes, over the {MAX_BYTES}-byte limit");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_keys() {
        for key in [
            "",
            "/etc/passwd",
            "..",
            "../x",
            "a/../../x",
            "a/./b",
            ".",
            "a//b",
            "a/",
            "a\\b",
            "..\\x",
            "a\0b",
            "a\nb",
            &"k".repeat(1025),
        ] {
            assert!(validate_key(key).is_err(), "{key:?}");
        }
        for key in [
            "telegram/12345/AgADxyz.jpg",
            "x",
            "a b/c+d%2F.png",
            "...",
            ".hidden",
        ] {
            validate_key(key).unwrap();
        }
    }

    #[test]
    fn url_encodes_each_segment_and_keeps_slashes() {
        let base = reqwest::Url::parse("https://relay.example.com").unwrap();
        assert_eq!(
            url(&base, "telegram/12345/AgADxyz.jpg").unwrap().as_str(),
            "https://relay.example.com/api/relay/media/telegram/12345/AgADxyz.jpg"
        );
        assert_eq!(
            url(&base, "telegram/1/a b?c#d%e.jpg").unwrap().as_str(),
            "https://relay.example.com/api/relay/media/telegram/1/a%20b%3Fc%23d%25e.jpg"
        );
        let prefixed = reqwest::Url::parse("http://127.0.0.1:9/prefix/").unwrap();
        assert_eq!(
            url(&prefixed, "t/k").unwrap().as_str(),
            "http://127.0.0.1:9/prefix/api/relay/media/t/k"
        );
        assert!(url(&base, "../secret").is_err());
    }

    #[test]
    fn paths_stay_under_the_root_even_through_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        std::fs::create_dir(&root).unwrap();
        let path = prepare(&root, &relative_path("telegram/1/a.jpg").unwrap()).unwrap();
        assert!(path.starts_with(root.canonicalize().unwrap()));
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("evil")).unwrap();
        assert!(prepare(&root, &relative_path("evil/x.jpg").unwrap()).is_err());
        std::fs::write(outside.join("x.jpg"), b"secret").unwrap();
        assert!(resolve(&root, "evil/x.jpg").is_err());
        assert!(resolve(&root, "../outside/x.jpg").is_err());
        std::fs::write(&path, b"ok").unwrap();
        assert_eq!(resolve(&root, "telegram/1/a.jpg").unwrap(), path);
    }

    #[test]
    fn partial_files_vanish_unless_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("a.jpg");
        let (partial, _file) = Partial::create(&destination, "n1").unwrap();
        drop(partial);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let (partial, mut file) = Partial::create(&destination, "n2").unwrap();
        std::io::Write::write_all(&mut file, b"abc").unwrap();
        partial.persist(file, &destination).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(
            digest_file(&destination).unwrap(),
            (
                3,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into()
            )
        );
        assert!(check_length(Some(MAX_BYTES)).is_ok());
        assert!(check_length(Some(MAX_BYTES + 1)).is_err());
        assert!(check_length(None).is_ok());
    }
}
