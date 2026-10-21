#![cfg_attr(windows, windows_subsystem = "windows")]

//! `live-counter serve 8095` runs a server instance; `live-counter` opens
//! the Windows client on `ws://127.0.0.1:8095`. With the same
//! `LIVE_COUNTER_KEY` (64 hex digits) for every instance, stop and restart
//! the server: the count survives, carried by the client sealed under that
//! key. Without it a restart starts over.

use std::time::Duration;

use live_counter::CounterApp;
use rustnative_core::{Application, Component, Platform, Size, Window};
use rustnative_host::HostPlatform;
use rustnative_server::auth::session::Sealer;
use rustnative_server::config::Secret;
use rustnative_sync::live::{LiveClient, LiveServer, RemoteView};

/// The 32-byte key `hex` spells, if it spells one.
fn key(hex: &str) -> Option<[u8; 32]> {
    let mut key = [0u8; 32];
    if hex.len() != 64 {
        return None;
    }
    for (byte, pair) in key.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(key)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args().skip(1);
    let runtime = tokio::runtime::Runtime::new()?;
    if arguments.next().as_deref() == Some("serve") {
        let port = arguments.next().unwrap_or_else(|| "8095".into());
        return runtime.block_on(async {
            let server = LiveServer::new(CounterApp, Duration::from_secs(30));
            if let Some(key) = std::env::var("LIVE_COUNTER_KEY").ok().as_deref().and_then(key) {
                server.seal_snapshots(Sealer::new(&Secret::new(key)), Duration::from_secs(3600));
            }
            let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{port}")).await?;
            server.serve(listener).await;
            Ok(())
        });
    }
    // The connection is kept up on the runtime's threads.
    let _inside = runtime.enter();
    let client = LiveClient::connect("ws://127.0.0.1:8095");
    let mut application =
        Application::new(RemoteView::new(client), Window::new("Live counter", Size::new(360, 240)));
    HostPlatform::new().run(&mut application)?;
    Ok(())
}
