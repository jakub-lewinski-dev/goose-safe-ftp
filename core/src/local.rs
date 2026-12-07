use crate::{Entry, Error, ReadHandle, Result, Vfs, WriteHandle};
use async_trait::async_trait;
use std::{
    path::{Component, Path, PathBuf},
    pin::Pin,
};

fn map_io(e: std::io::Error, vpath: &str) -> Error {
    match e.kind() {
        std::io::ErrorKind::NotFound => Error::NotFound(vpath.to_string()),
        std::io::ErrorKind::PermissionDenied => Error::PermissionDenied,
        _ => Error::Io(e),
    }
}

fn to_entry(name: String, md: &std::fs::Metadata) -> Entry {
    Entry {
        name,
        is_dir: md.is_dir(),
        size: md.len(),
        modified: md.modified().ok(),
    }
}

pub struct LocalVfs {
    root: PathBuf, // zawsze po canonicalize()
    read_only: bool,
}

impl LocalVfs {
    pub fn new(root: impl AsRef<Path>, read_only: bool) -> Result<Self> {
        let root = std::fs::canonicalize(root)?;
        if !root.is_dir() {
            return Err(Error::Other("root nie jest katalogiem".into()));
        }
        Ok(Self { root, read_only })
    }

    /// Normalizacja tekstowa: ".." na rootcie zostaje w rootcie (jak chroot),
    /// a każdy segment musi być zwykłą nazwą (odrzuca np. "C:" na Windows).
    fn lexical(&self, vpath: &str) -> Result<PathBuf> {
        let mut stack: Vec<&str> = Vec::new();
        for seg in vpath.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    stack.pop();
                }
                s => {
                    let mut c = Path::new(s).components();
                    match (c.next(), c.next()) {
                        (Some(Component::Normal(_)), None) => stack.push(s),
                        _ => return Err(Error::OutsideRoot),
                    }
                }
            }
        }
        let mut p = self.root.clone();
        p.extend(stack);
        Ok(p)
    }

    /// Dla ścieżek, które muszą istnieć (podąża za symlinkami i sprawdza cel).
    async fn resolve_existing(&self, vpath: &str) -> Result<PathBuf> {
        let p = self.lexical(vpath)?;
        let c = tokio::fs::canonicalize(&p)
            .await
            .map_err(|e| map_io(e, vpath))?;
        if c.starts_with(&self.root) {
            Ok(c)
        } else {
            Err(Error::OutsideRoot)
        }
    }

    /// Dla ścieżek, które mogą nie istnieć (tworzenie, usuwanie, rename):
    /// sprawdzamy rodzica, a ostatni element NIE jest rozwijany (symlink
    /// można usunąć, ale nie da się przez niego wyjść).
    async fn resolve_nofollow(&self, vpath: &str) -> Result<PathBuf> {
        let p = self.lexical(vpath)?;
        if p == self.root {
            return Err(Error::PermissionDenied);
        }
        let name = p.file_name().ok_or(Error::OutsideRoot)?.to_owned();
        let parent = p.parent().ok_or(Error::OutsideRoot)?;
        let pc = tokio::fs::canonicalize(parent)
            .await
            .map_err(|e| map_io(e, vpath))?;
        if !pc.starts_with(&self.root) {
            return Err(Error::OutsideRoot);
        }
        Ok(pc.join(name))
    }

    fn check_writable(&self) -> Result<()> {
        if self.read_only {
            Err(Error::PermissionDenied)
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl Vfs for LocalVfs {
    async fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let p = self.resolve_existing(path).await?;
        let mut rd = tokio::fs::read_dir(&p).await.map_err(|e| map_io(e, path))?;
        let mut out = Vec::new();
        while let Some(e) = rd.next_entry().await? {
            let md = e.metadata().await?; // bez podążania za symlinkiem
            out.push(to_entry(e.file_name().to_string_lossy().into_owned(), &md));
        }
        Ok(out)
    }

    async fn stat(&self, path: &str) -> Result<Entry> {
        let p = self.resolve_existing(path).await?;
        let md = tokio::fs::metadata(&p).await.map_err(|e| map_io(e, path))?;
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".into());
        Ok(to_entry(name, &md))
    }

    async fn open_read(&self, path: &str) -> Result<Pin<Box<dyn ReadHandle>>> {
        let p = self.resolve_existing(path).await?;
        let f = tokio::fs::File::open(&p).await.map_err(|e| map_io(e, path))?;
        Ok(Box::pin(f))
    }

    async fn open_write(&self, path: &str, truncate: bool) -> Result<Pin<Box<dyn WriteHandle>>> {
        self.check_writable()?;
        let p = self.resolve_nofollow(path).await?;
        // Nie piszemy przez symlinki (prostsze i bezpieczniejsze).
        if let Ok(md) = tokio::fs::symlink_metadata(&p).await {
            if md.file_type().is_symlink() {
                return Err(Error::PermissionDenied);
            }
        }
        let f = tokio::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(truncate)
            .open(&p)
            .await
            .map_err(|e| map_io(e, path))?;
        Ok(Box::pin(f))
    }

    async fn mkdir(&self, path: &str) -> Result<()> {
        self.check_writable()?;
        let p = self.resolve_nofollow(path).await?;
        tokio::fs::create_dir(&p).await.map_err(|e| map_io(e, path))
    }

    async fn remove(&self, path: &str) -> Result<()> {
        self.check_writable()?;
        let p = self.resolve_nofollow(path).await?;
        let md = tokio::fs::symlink_metadata(&p)
            .await
            .map_err(|e| map_io(e, path))?;
        if md.is_dir() {
            tokio::fs::remove_dir(&p).await.map_err(|e| map_io(e, path))
        } else {
            tokio::fs::remove_file(&p).await.map_err(|e| map_io(e, path))
        }
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.check_writable()?;
        let a = self.resolve_nofollow(from).await?;
        let b = self.resolve_nofollow(to).await?;
        tokio::fs::rename(&a, &b).await.map_err(|e| map_io(e, from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn setup(read_only: bool) -> (tempfile::TempDir, LocalVfs) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let vfs = LocalVfs::new(dir.path(), read_only).unwrap();
        (dir, vfs)
    }

    #[tokio::test]
    async fn list_and_stat() {
        let (_d, vfs) = setup(false);
        let names: Vec<String> = vfs.list("/").await.unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"a.txt".to_string()) && names.contains(&"sub".to_string()));
        let st = vfs.stat("/a.txt").await.unwrap();
        assert_eq!(st.size, 5);
        assert!(!st.is_dir);
    }

    #[tokio::test]
    async fn dotdot_is_clamped_to_root() {
        let (_d, vfs) = setup(false);
        // "../../a.txt" zostaje w rootcie, więc trafia w /a.txt
        assert!(vfs.stat("/../../a.txt").await.is_ok());
        // a próba dotarcia do pliku systemowego daje po prostu NotFound w rootcie
        let r = vfs.open_read("/../../../../etc/passwd").await;
        assert!(matches!(r, Err(Error::NotFound(_))));
    }

    #[tokio::test]
    async fn write_read_roundtrip() {
        let (_d, vfs) = setup(false);
        let mut w = vfs.open_write("/new.txt", true).await.unwrap();
        w.write_all(b"data").await.unwrap();
        w.flush().await.unwrap();
        drop(w);
        let mut r = vfs.open_read("/new.txt").await.unwrap();
        let mut s = String::new();
        r.read_to_string(&mut s).await.unwrap();
        assert_eq!(s, "data");
    }

    #[tokio::test]
    async fn read_only_blocks_mutations() {
        let (_d, vfs) = setup(true);
        assert!(matches!(vfs.open_write("/x", true).await, Err(Error::PermissionDenied)));
        assert!(matches!(vfs.mkdir("/d").await, Err(Error::PermissionDenied)));
        assert!(matches!(vfs.remove("/a.txt").await, Err(Error::PermissionDenied)));
        assert!(matches!(vfs.rename("/a.txt", "/b.txt").await, Err(Error::PermissionDenied)));
        assert!(vfs.open_read("/a.txt").await.is_ok()); // odczyt nadal działa
    }

    #[tokio::test]
    async fn cannot_remove_root() {
        let (_d, vfs) = setup(false);
        assert!(matches!(vfs.remove("/").await, Err(Error::PermissionDenied)));
        assert!(matches!(vfs.remove("/sub/..").await, Err(Error::PermissionDenied)));
    }

    #[tokio::test]
    async fn mkdir_rename_remove() {
        let (_d, vfs) = setup(false);
        vfs.mkdir("/d").await.unwrap();
        vfs.rename("/a.txt", "/d/b.txt").await.unwrap();
        assert!(vfs.stat("/d/b.txt").await.is_ok());
        vfs.remove("/d/b.txt").await.unwrap();
        vfs.remove("/d").await.unwrap();
        assert!(matches!(vfs.stat("/d").await, Err(Error::NotFound(_))));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn rejects_drive_prefix() {
        let (_d, vfs) = setup(false);
        assert!(matches!(vfs.open_read("/C:/Windows/win.ini").await, Err(Error::OutsideRoot)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_escape_is_blocked() {
        let (d, vfs) = setup(false);
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "tajne").unwrap();
        std::os::unix::fs::symlink(outside.path(), d.path().join("link")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), d.path().join("file_link")).unwrap();

        assert!(matches!(vfs.list("/link").await, Err(Error::OutsideRoot)));
        assert!(matches!(vfs.open_read("/link/secret.txt").await, Err(Error::OutsideRoot)));
        assert!(matches!(vfs.open_read("/file_link").await, Err(Error::OutsideRoot)));
        assert!(matches!(vfs.open_write("/link/new.txt", true).await, Err(Error::OutsideRoot)));
        assert!(matches!(vfs.open_write("/file_link", true).await, Err(Error::PermissionDenied)));
    }
}