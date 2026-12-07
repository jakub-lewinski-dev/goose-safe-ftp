use gsf_core::{Event, ServerConfig};
use std::path::PathBuf;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() {
    let pubkey = std::fs::read_to_string(std::env::args().nth(1).expect("podaj plik .pub")).unwrap();
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1".parse().unwrap(),
        port: 2222,
        root: PathBuf::from("."),
        read_only: false,
        host_key_path: PathBuf::from("host_key"),
        authorized_keys: vec![pubkey],
        max_auth_attempts: 3,
    };
    let (tx, mut rx) = broadcast::channel::<Event>(64);
    tokio::spawn(async move {
        while let Ok(e) = rx.recv().await {
            println!("{e:?}");
        }
    });
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::signal::ctrl_c().await.ok();
        c2.cancel();
    });
    println!("{:?}", gsf_server::run(cfg, tx, cancel).await);
}