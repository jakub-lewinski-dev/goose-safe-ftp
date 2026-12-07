mod local;
pub use local::LocalVfs;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{net::IpAddr, path::PathBuf, pin::Pin};
use tokio::io::{AsyncRead, AsyncSeek, AsyncWrite};

// ---------- Błędy ----------
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("ścieżka poza katalogiem głównym")]
    OutsideRoot,
    #[error("brak uprawnień (tryb tylko do odczytu?)")]
    PermissionDenied,
    #[error("nie znaleziono: {0}")]
    NotFound(String),
    #[error("anulowano")]
    Cancelled,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}
pub type Result<T> = std::result::Result<T, Error>;

// ---------- Konfiguracja i stan ----------
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerConfig {
    pub bind_addr: IpAddr,          // 0.0.0.0 gdy serwer działa w LAN
    pub port: u16,                  // domyślnie 2222
    pub root: PathBuf,              // udostępniony katalog
    pub read_only: bool,
    pub host_key_path: PathBuf,     // trwały klucz hosta
    pub authorized_keys: Vec<String>, // klucze publiczne klientów (OpenSSH)
    pub max_auth_attempts: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClientConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub private_key_path: PathBuf,
    pub pinned_host_fingerprint: Option<String>, // TOFU
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ServerStatus {
    Stopped,
    Running,
    Error(String),
}

// ---------- Zdarzenia ----------
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Event {
    StatusChanged(ServerStatus),
    ClientConnected { peer: String, key_fingerprint: String },
    ClientDisconnected { peer: String },
    FileDownloaded { peer: String, path: String, bytes: u64 },
    FileUploaded { peer: String, path: String, bytes: u64 },
    Progress { id: u64, bytes: u64, total: Option<u64> },
}

// ---------- Vfs ----------
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
}

pub trait ReadHandle: AsyncRead + AsyncSeek + Send + Unpin {}
impl<T: AsyncRead + AsyncSeek + Send + Unpin> ReadHandle for T {}
pub trait WriteHandle: AsyncWrite + AsyncSeek + Send + Unpin {}
impl<T: AsyncWrite + AsyncSeek + Send + Unpin> WriteHandle for T {}

/// Ścieżki są względne wobec rootu, w formacie "/a/b" (separator '/').
/// Implementacja odpowiada za ochronę przed wyjściem poza root.
#[async_trait]
pub trait Vfs: Send + Sync + 'static {
    async fn list(&self, path: &str) -> Result<Vec<Entry>>;
    async fn stat(&self, path: &str) -> Result<Entry>;
    async fn open_read(&self, path: &str) -> Result<Pin<Box<dyn ReadHandle>>>;
    async fn open_write(&self, path: &str, truncate: bool) -> Result<Pin<Box<dyn WriteHandle>>>;
    async fn mkdir(&self, path: &str) -> Result<()>;
    async fn remove(&self, path: &str) -> Result<()>;
    async fn rename(&self, from: &str, to: &str) -> Result<()>;
}