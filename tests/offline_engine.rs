use std::{net::TcpListener, path::Path, time::Duration};

use anyhow::{Context, Result};
use thematrix::{OfflineEngine, OfflineError, OfflineOptions};
use tokio::{net::TcpStream, time::{sleep, timeout}};

fn options(root: &Path, port: u16) -> OfflineOptions {
    OfflineOptions {
        data_dir: root.join("state"),
        downloads_dir: Some(root.join("downloads")),
        listen_port: port,
        relay_server_enabled: false,
    }
}

#[tokio::test]
async fn rejects_invalid_port_before_creating_identity() -> Result<()> {
    let root = tempfile::tempdir()?;
    let result = OfflineEngine::start(options(root.path(), 0)).await;
    assert!(matches!(result, Err(OfflineError::Start(_))));
    assert!(!root.path().join("state").exists());
    Ok(())
}

#[tokio::test]
async fn restart_reuses_identity_and_releases_listener_and_subscription() -> Result<()> {
    let root = tempfile::tempdir()?;
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    timeout(Duration::from_secs(60), async {
        let mut previous_id = None;
        for attempt in 0..2 {
            let engine = OfflineEngine::start(options(root.path(), port)).await?;
            let mut address = engine.subscribe_bootstrap_address();
            while TcpStream::connect(("127.0.0.1", port)).await.is_err() {
                sleep(Duration::from_millis(25)).await;
            }
            let status = engine.snapshot();
            assert!(!status.relay_server_enabled);
            assert!(status.active_room_id.is_none());
            if let Some(saved) = previous_id.replace(status.peer_id.clone()) {
                assert_eq!(saved, status.peer_id);
            }
            if attempt == 0 {
                drop(engine);
            } else {
                engine.shutdown().await?;
            }
            while address.changed().await.is_ok() {}
        }
        anyhow::Ok(())
    }).await.context("timed out during offline engine restart")?
}

#[tokio::test]
async fn cancelled_suspend_is_joined_before_resuming_same_identity() -> Result<()> {
    let root = tempfile::tempdir()?;
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    let mut lifecycle = thematrix::OfflineLifecycle::new(options(root.path(), port));
    timeout(Duration::from_secs(60), async {
        lifecycle.suspend().await?;
        let first = lifecycle.resume().await?;
        let stale = lifecycle.network().expect("first generation");
        assert!(stale.state().is_ok());
        assert_eq!(lifecycle.resume().await?.peer_id, first.peer_id);
        {
            let suspend = lifecycle.suspend();
            tokio::pin!(suspend);
            assert!(futures::poll!(suspend).is_pending());
        }
        assert_eq!(lifecycle.resume().await?.peer_id, first.peer_id);
        assert!(matches!(stale.state(), Err(thematrix::NetworkFailure::Stopped)));
        assert!(lifecycle.network().expect("new generation").state().is_ok());
        lifecycle.suspend().await?;
        lifecycle.suspend().await?;
        anyhow::Ok(())
    }).await.context("timed out during cancelled suspension recovery")?
}

#[tokio::test]
async fn mobile_rejects_occupied_tcp_and_quic_then_retries() -> Result<()> {
    use std::net::UdpSocket;
    let root = tempfile::tempdir()?;
    let tcp = TcpListener::bind(("0.0.0.0", 0))?;
    let port = tcp.local_addr()?.port();
    let udp = UdpSocket::bind(("0.0.0.0", port))?;
    let mut lifecycle = thematrix::OfflineLifecycle::mobile(
        thematrix::StoragePaths {
            data_dir: root.path().join("data"),
            downloads_dir: root.path().join("downloads"),
        },
        port,
    );

    timeout(Duration::from_secs(60), async {
        assert!(matches!(lifecycle.resume().await, Err(OfflineError::Start(_))));
        drop(tcp);
        assert!(matches!(lifecycle.resume().await, Err(OfflineError::Start(_))));
        drop(udp);
        let started = lifecycle.resume().await?;
        assert!(!started.relay_server_enabled);
        TcpStream::connect(("127.0.0.1", port)).await?;
        lifecycle.suspend().await?;
        assert_eq!(started.peer_id, lifecycle.resume().await?.peer_id);
        lifecycle.suspend().await?;
        anyhow::Ok(())
    }).await.context("mobile listener recovery timed out")?
}
