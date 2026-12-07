use gsf_core::{Entry, Error, Vfs};
use russh_sftp::protocol::{Attrs, File, FileAttributes, Handle, Name, Status, StatusCode, Version};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::UNIX_EPOCH,
};

pub struct SftpSession {
    vfs: Arc<dyn Vfs>,
    dirs_done: HashSet<String>,
}

impl SftpSession {
    pub fn new(vfs: Arc<dyn Vfs>) -> Self {
        Self { vfs, dirs_done: HashSet::new() }
    }
}

fn status_of(e: Error) -> StatusCode {
    match e {
        Error::NotFound(_) => StatusCode::NoSuchFile,
        Error::PermissionDenied | Error::OutsideRoot => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn attrs_of(e: &Entry) -> FileAttributes {
    let mut a = FileAttributes::default();
    a.size = Some(e.size);
    a.permissions = Some(if e.is_dir { 0o040755 } else { 0o100644 });
    let secs = e
        .modified
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as u32);
    a.mtime = secs;
    a.atime = secs;
    a
}

/// Zamienia ścieżkę klienta na absolutną, znormalizowaną ("." -> "/", "a/../b" -> "/b").
fn normalize(path: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s),
        }
    }
    format!("/{}", stack.join("/"))
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".to_string(),
        language_tag: "en-US".to_string(),
    }
}

impl russh_sftp::server::Handler for SftpSession {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        Ok(Name { id, files: vec![File::dummy(normalize(&path))] })
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let p = normalize(&path);
        let st = self.vfs.stat(&p).await.map_err(status_of)?;
        if !st.is_dir {
            return Err(StatusCode::Failure);
        }
        self.dirs_done.remove(&p);
        Ok(Handle { id, handle: p })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        if self.dirs_done.contains(&handle) {
            return Err(StatusCode::Eof);
        }
        let entries = self.vfs.list(&handle).await.map_err(status_of)?;
        self.dirs_done.insert(handle);
        let files = entries
            .iter()
            .map(|e| File::new(e.name.clone(), attrs_of(e)))
            .collect();
        Ok(Name { id, files })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        self.dirs_done.remove(&handle);
        Ok(ok(id))
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let e = self.vfs.stat(&normalize(&path)).await.map_err(status_of)?;
        Ok(Attrs { id, attrs: attrs_of(&e) })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }
}