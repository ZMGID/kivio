use kivio_link_server::{start_server, ServerConfig};

#[tokio::main]
async fn main() {
    let config = match ServerConfig::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("kivio-link-server configuration error: {err}");
            std::process::exit(1);
        }
    };

    let running = match start_server(config).await {
        Ok(srv) => srv,
        Err(err) => {
            eprintln!("kivio-link-server failed to start: {err}");
            std::process::exit(1);
        }
    };

    eprintln!(
        "kivio-link-server v{} listening on {} (issuer: {})",
        env!("CARGO_PKG_VERSION"),
        running.local_addr,
        running.state.config.public_url.relay_issuer
    );

    shutdown_signal().await;
    eprintln!("kivio-link-server shutting down...");
    running.shutdown().await;
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
