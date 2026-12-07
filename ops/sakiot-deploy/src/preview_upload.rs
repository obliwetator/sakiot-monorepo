//! A preview slot's build, made in CI and uploaded over SSH.
//!
//! A branch is untrusted code: its build scripts, proc-macros and package
//! installs must never run on the VPS, where the deploy user can read every
//! environment's secrets. So the preview workflow builds the web server and
//! the frontend on GitHub's runners and uploads them as one tar archive
//! (`preview-upload`), and `preview-ci` deploys that archive instead of
//! building. The archive is data: it is checked against the digest CI sent,
//! and only regular files and directories at the two expected places are
//! unpacked, into a fresh directory.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component as PathComponent, Path, PathBuf};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::fsx;
use crate::lock::DeployLock;

/// Larger than any real build (the web server is about 45 MB, the frontend a
/// few), small enough that a runaway upload cannot fill the disk.
pub const MAX_UPLOAD_BYTES: u64 = 512 * 1024 * 1024;
/// Far more than the frontend's files.
const MAX_ENTRIES: usize = 20_000;

/// Where a slot keeps its uploaded build.
pub struct Uploads {
    dir: PathBuf,
    /// Holds the slot's deploy lock, shared with its deploys.
    state_dir: PathBuf,
}

impl Uploads {
    pub fn of(config: &Config) -> Uploads {
        Uploads {
            dir: config.cache_dir.join("uploads"),
            state_dir: config.state_dir.clone(),
        }
    }

    fn archive(&self, sha: &str) -> PathBuf {
        self.dir.join(format!("{sha}.tar"))
    }

    /// Stores the archive `input` holds as the build of `sha`, if its SHA-256
    /// is `digest`. Any earlier upload of this slot is removed first.
    pub fn receive(&self, sha: &str, digest: &str, input: impl Read) -> Result<()> {
        self.receive_at_most(sha, digest, input, MAX_UPLOAD_BYTES)
    }

    fn receive_at_most(
        &self,
        sha: &str,
        digest: &str,
        input: impl Read,
        max_bytes: u64,
    ) -> Result<()> {
        crate::validate::validate_sha(sha)?;
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            bail!("invalid SHA-256 digest");
        }

        // Serialized with this slot's deploys, which read the uploads.
        fsx::ensure_dir_mode(&self.state_dir, 0o750)?;
        let _lock = DeployLock::acquire(&self.state_dir.join("deploy.lock"))?;

        if self.dir.exists() {
            fs::remove_dir_all(&self.dir)
                .with_context(|| format!("failed to clear {}", self.dir.display()))?;
        }
        fsx::ensure_dir_mode(&self.dir, 0o750)?;

        let mut temporary = tempfile::Builder::new()
            .prefix("upload.")
            .tempfile_in(&self.dir)
            .context("failed to create the upload file")?;
        let mut hasher = Sha256::new();
        let mut limited = input.take(max_bytes.saturating_add(1));
        let mut buffer = vec![0; 1 << 16];
        let mut total: u64 = 0;
        loop {
            let read = match limited.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("failed to read the upload"),
            };
            total += read as u64;
            if total > max_bytes {
                bail!("upload is larger than {max_bytes} bytes");
            }
            let chunk = &buffer[..read];
            hasher.update(chunk);
            temporary
                .write_all(chunk)
                .context("failed to write the upload")?;
        }
        let actual = format!("{:x}", hasher.finalize());
        if actual != digest {
            bail!("upload digest {actual} does not match {digest}");
        }
        temporary
            .as_file()
            .sync_all()
            .context("failed to flush the upload")?;
        temporary
            .persist(self.archive(sha))
            .context("failed to store the upload")?;
        crate::log(format!("received the build of {sha} ({total} bytes)"));
        Ok(())
    }

    /// Unpacks the uploaded build of `sha` into a fresh directory laid out as
    /// a promotion bundle: `web/web_server` and `frontend/dist/`. The
    /// directory is removed when the returned guard drops.
    pub fn unpack(&self, sha: &str) -> Result<Unpacked> {
        crate::validate::validate_sha(sha)?;
        let archive = self.archive(sha);
        let file = File::open(&archive).with_context(|| {
            format!(
                "no uploaded build of {sha} at {}; the preview workflow uploads it with `preview-upload` first",
                archive.display()
            )
        })?;
        let path = self.dir.join(format!("{sha}.unpacked"));
        if path.exists() {
            fs::remove_dir_all(&path)
                .with_context(|| format!("failed to clear {}", path.display()))?;
        }
        fs::create_dir(&path).with_context(|| format!("failed to create {}", path.display()))?;
        let bundle = Unpacked { path };
        unpack_into(file, bundle.path())?;

        if !bundle.path().join("web/web_server").is_file() {
            bail!("the uploaded build has no web/web_server");
        }
        if !bundle.path().join("frontend/dist/index.html").is_file() {
            bail!("the uploaded build has no frontend/dist/index.html");
        }
        normalize_modes(bundle.path())?;
        Ok(bundle)
    }
}

fn unpack_into(input: impl Read, dest: &Path) -> Result<()> {
    let mut archive = tar::Archive::new(input);
    archive.set_preserve_permissions(false);
    archive.set_preserve_mtime(false);
    archive.set_overwrite(false);
    let mut count = 0;
    for entry in archive
        .entries()
        .context("failed to read the uploaded archive")?
    {
        let mut entry = entry.context("failed to read the uploaded archive")?;
        count += 1;
        if count > MAX_ENTRIES {
            bail!("the uploaded archive has more than {MAX_ENTRIES} entries");
        }
        let path = entry
            .path()
            .context("unreadable path in the uploaded archive")?
            .into_owned();
        let kind = entry.header().entry_type();
        if !matches!(kind, tar::EntryType::Regular | tar::EntryType::Directory) {
            bail!(
                "the uploaded archive holds {} as {kind:?}; only files and directories are allowed",
                path.display()
            );
        }
        if !allowed(&path, kind == tar::EntryType::Directory) {
            bail!(
                "unexpected path in the uploaded archive: {}",
                path.display()
            );
        }
        if !entry
            .unpack_in(dest)
            .with_context(|| format!("failed to unpack {}", path.display()))?
        {
            bail!("refused to unpack {}", path.display());
        }
    }
    Ok(())
}

/// An unpacked build, removed when dropped.
#[derive(Debug)]
pub struct Unpacked {
    path: PathBuf,
}

impl Unpacked {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Unpacked {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Only `web/web_server` and what is under `frontend/dist/`, through plain
/// relative names.
fn allowed(path: &Path, directory: bool) -> bool {
    let mut names = Vec::new();
    for component in path.components() {
        match component {
            PathComponent::Normal(name) => match name.to_str() {
                Some(name) => names.push(name),
                None => return false,
            },
            PathComponent::CurDir if names.is_empty() => {}
            _ => return false,
        }
    }
    matches!(
        (names.as_slice(), directory),
        (["web"], true)
            | (["web", "web_server"], false)
            | (["frontend"], true)
            | (["frontend", "dist"], true)
            | (["frontend", "dist", _, ..], _)
    )
}

/// Directories 0755 and files 0644, whatever modes the archive gave them; the
/// web server is installed with its own mode.
fn normalize_modes(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))? {
        let path = entry?.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
            normalize_modes(&path)?;
        } else if metadata.is_file() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        } else {
            bail!("unexpected file type at {}", path.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uploads(root: &Path) -> Uploads {
        Uploads {
            dir: root.join("cache/uploads"),
            state_dir: root.join("state"),
        }
    }

    fn header(kind: tar::EntryType, size: u64, mode: u32) -> tar::Header {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(size);
        header.set_mode(mode);
        header
    }

    /// An archive with the given files and directories, in order. Names are
    /// written raw, so tests can use paths `tar::Builder` would refuse.
    fn archive(entries: &[(&str, Option<&[u8]>)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, content) in entries {
            let mut header = match content {
                Some(bytes) => header(tar::EntryType::Regular, bytes.len() as u64, 0o777),
                None => header(tar::EntryType::Directory, 0, 0o700),
            };
            header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_cksum();
            builder
                .append(&header, content.unwrap_or_default())
                .unwrap();
        }
        builder.into_inner().unwrap()
    }

    fn good_archive() -> Vec<u8> {
        archive(&[
            ("web/", None),
            ("web/web_server", Some(b"binary")),
            ("frontend/", None),
            ("frontend/dist/", None),
            ("frontend/dist/index.html", Some(b"<html>")),
            ("frontend/dist/assets/", None),
            ("frontend/dist/assets/app.js", Some(b"js")),
        ])
    }

    fn digest(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_received_build_unpacks_as_a_bundle() {
        let root = tempfile::tempdir().unwrap();
        let uploads = uploads(root.path());
        let bytes = good_archive();
        uploads
            .receive(SHA, &digest(&bytes), bytes.as_slice())
            .unwrap();

        let bundle = uploads.unpack(SHA).unwrap();
        let web = bundle.path().join("web/web_server");
        assert_eq!(fs::read(&web).unwrap(), b"binary");
        assert_eq!(
            fs::read(bundle.path().join("frontend/dist/assets/app.js")).unwrap(),
            b"js"
        );
        // The archive's 0777 files and 0700 directories are normalized.
        assert_eq!(
            fs::metadata(&web).unwrap().permissions().mode() & 0o777,
            0o644
        );
        let assets = bundle.path().join("frontend/dist/assets");
        assert_eq!(
            fs::metadata(assets).unwrap().permissions().mode() & 0o777,
            0o755
        );

        let unpacked = bundle.path().to_path_buf();
        drop(bundle);
        assert!(!unpacked.exists());
    }

    #[test]
    fn a_wrong_digest_stores_nothing() {
        let root = tempfile::tempdir().unwrap();
        let uploads = uploads(root.path());
        let bytes = good_archive();
        let error = uploads
            .receive(SHA, &"0".repeat(64), bytes.as_slice())
            .unwrap_err();
        assert!(error.to_string().contains("does not match"), "{error:#}");
        assert!(!uploads.archive(SHA).exists());
        assert!(uploads.unpack(SHA).is_err());
    }

    #[test]
    fn a_new_upload_replaces_the_last() {
        let root = tempfile::tempdir().unwrap();
        let uploads = uploads(root.path());
        let bytes = good_archive();
        uploads
            .receive(SHA, &digest(&bytes), bytes.as_slice())
            .unwrap();
        let other = "f".repeat(40);
        uploads
            .receive(&other, &digest(&bytes), bytes.as_slice())
            .unwrap();
        assert!(!uploads.archive(SHA).exists());
        assert!(uploads.archive(&other).exists());
    }

    #[test]
    fn bad_arguments_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let uploads = uploads(root.path());
        let bytes = good_archive();
        assert!(
            uploads
                .receive("main", &digest(&bytes), bytes.as_slice())
                .is_err()
        );
        assert!(uploads.receive(SHA, "abc", bytes.as_slice()).is_err());
        assert!(
            uploads
                .receive(SHA, &digest(&bytes).to_uppercase(), bytes.as_slice())
                .is_err()
        );
    }

    fn unpack_error(bytes: &[u8]) -> String {
        let root = tempfile::tempdir().unwrap();
        let uploads = uploads(root.path());
        uploads.receive(SHA, &digest(bytes), bytes).unwrap();
        format!("{:#}", uploads.unpack(SHA).unwrap_err())
    }

    #[test]
    fn paths_outside_the_bundle_are_refused() {
        for name in [
            "../escape",
            "web/../../escape",
            "/etc/passwd",
            "web/other",
            "frontend/src/main.ts",
            "frontend/dist/../../web/web_server",
            "README.md",
            // Right names, wrong kinds: these must be directories.
            "web",
            "frontend",
            "frontend/dist",
        ] {
            let bytes = archive(&[(name, Some(b"x"))]);
            let error = unpack_error(&bytes);
            assert!(error.contains("unexpected path"), "{name}: {error}");
        }
    }

    #[test]
    fn links_and_special_files_are_refused() {
        for kind in [
            tar::EntryType::Symlink,
            tar::EntryType::Link,
            tar::EntryType::Fifo,
            tar::EntryType::Char,
        ] {
            let mut builder = tar::Builder::new(Vec::new());
            let mut header = header(kind, 0, 0o644);
            header.set_path("frontend/dist/index.html").unwrap();
            header.set_link_name("../../outside").unwrap();
            header.set_cksum();
            builder.append(&header, io::empty()).unwrap();
            let error = unpack_error(&builder.into_inner().unwrap());
            assert!(
                error.contains("only files and directories"),
                "{kind:?}: {error}"
            );
        }
    }

    #[test]
    fn a_duplicate_entry_is_refused() {
        let bytes = archive(&[
            ("web/web_server", Some(b"one")),
            ("web/web_server", Some(b"two")),
            ("frontend/dist/index.html", Some(b"<html>")),
        ]);
        let error = unpack_error(&bytes);
        assert!(error.contains("failed to unpack web/web_server"), "{error}");
    }

    #[test]
    fn a_build_missing_a_part_is_refused() {
        let error = unpack_error(&archive(&[("web/web_server", Some(b"binary"))]));
        assert!(error.contains("frontend/dist/index.html"), "{error}");
        let error = unpack_error(&archive(&[("frontend/dist/index.html", Some(b"x"))]));
        assert!(error.contains("web/web_server"), "{error}");
    }

    #[test]
    fn an_oversized_upload_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let uploads = uploads(root.path());
        let error = uploads
            .receive_at_most(SHA, &"0".repeat(64), [0u8; 1025].as_slice(), 1024)
            .unwrap_err();
        assert!(error.to_string().contains("larger than"), "{error:#}");
    }
}
