pub use gsf_core as core;
use gsf_core::{Error, Event, Result, ServerConfig, ServerStatus};
use russh::keys::{ssh_key, Algorithm, PrivateKey, PublicKey};
use russh::server::{Auth, Config, Handler, Server as _, Session};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

fn other<E: std::fmt::Display>(e: E) -> Error {
    Error::Other(e.to_string())
}

/// Wczytuje klucz hosta, a jeśli pliku nie ma, generuje go i zapisuje na stałe.
fn load_or_create_host_key(path: &std::path::Path) -> Result<PrivateKey> {
    if path.exists() {
        return PrivateKey::read_openssh_file(path).map_err(other);
    }
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).map_err(other)?;
    key.write_openssh_file(path, ssh_key::LineEnding::LF)
        .map_err(other)?;
    Ok(key)
}

pub fn host_fingerprint(key: &PrivateKey) -> String {
    key.public_key()
        .fingerprint(ssh_key::HashAlg::Sha256)
        .to_string()
}

#[derive(Clone)]
struct GsfServer {
    authorized: Arc<Vec<PublicKey>>,
    events: broadcast::Sender<Event>,
}

struct GsfHandler {
    peer: String,
    authorized: Arc<Vec<PublicKey>>,
    events: broadcast::Sender<Event>,
    authenticated: bool,
}

impl russh::server::Server for GsfServer {
    type Handler = GsfHandler;

    fn new_client(&mut self, addr: Option<SocketAddr>) -> GsfHandler {
        GsfHandler {
            peer: addr.map(|a| a.to_string()).unwrap_or_else(|| "?".into()),
            authorized: self.authorized.clone(),
            events: self.events.clone(),
            authenticated: false,
        }
    }
}

impl Handler for GsfHandler {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _user: &str,
        key: &PublicKey,
    ) -> std::result::Result<Auth, Self::Error> {
        // key_data() pomija komentarz, więc porównujemy sam klucz.
        if self.authorized.iter().any(|k| k.key_data() == key.key_data()) {
            self.authenticated = true;
            let _ = self.events.send(Event::ClientConnected {
                peer: self.peer.clone(),
                key_fingerprint: key.fingerprint(ssh_key::HashAlg::Sha256).to_string(),
            });
            Ok(Auth::Accept)
        } else {
            Ok(Auth::UnsupportedMethod)
        }
    }
}

impl Drop for GsfHandler {
    fn drop(&mut self) {
        if self.authenticated {
            let _ = self.events.send(Event::ClientDisconnected {
                peer: self.peer.clone(),
            });
        }
    }
}

/// Uruchamia serwer i działa, dopóki nie zostanie anulowany `cancel`.
pub async fn run(
    cfg: ServerConfig,
    events: broadcast::Sender<Event>,
    cancel: CancellationToken,
) -> Result<()> {
    let authorized: Vec<PublicKey> = cfg
        .authorized_keys
        .iter()
        .map(|s| PublicKey::from_openssh(s).map_err(other))
        .collect::<Result<_>>()?;
    if authorized.is_empty() {
        return Err(Error::Other("brak authorized_keys".into()));
    }

    let host_key = load_or_create_host_key(&cfg.host_key_path)?;

    let mut config = Config::default();
    config.keys.push(host_key);
    config.auth_rejection_time = Duration::from_secs(1);
    config.max_auth_attempts = cfg.max_auth_attempts as usize;
    let config = Arc::new(config);

    let mut server = GsfServer {
        authorized: Arc::new(authorized),
        events: events.clone(),
    };

    let _ = events.send(Event::StatusChanged(ServerStatus::Running));
    let addr = (cfg.bind_addr, cfg.port);
    let result = tokio::select! {
        r = server.run_on_address(config, addr) => r.map_err(Error::Io),
        _ = cancel.cancelled() => Ok(()),
    };
    let status = match &result {
        Ok(()) => ServerStatus::Stopped,
        Err(e) => ServerStatus::Error(e.to_string()),
    };
    let _ = events.send(Event::StatusChanged(status));
    result
}