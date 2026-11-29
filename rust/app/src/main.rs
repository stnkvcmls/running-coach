mod auth;
mod clock;
mod coach;
mod config;
mod crypto;
mod error;
mod fmt;
mod garmin;
mod push;
mod pyb64;
mod pyfloat;
mod pyquery;
mod routes;
mod scheduler;
mod startup;
mod state;
mod units;
mod user;

use axum::serve::ListenerExt;

/// Ctrl-C or SIGTERM: stop taking requests and finish the open ones.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("a SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() {
    clock::init();
    if let Err(message) = config::Settings::port_error() {
        eprintln!("{message}");
        std::process::exit(2);
    }
    let settings = config::Settings::from_env();
    // ADR-015: what the Python app does before it serves (security guard, schema, seeds), then nothing else is needed.
    if let Err(e) = startup::run(&settings).await {
        eprintln!("{}", e.message);
        std::process::exit(e.code);
    }
    if std::env::var_os("RC_STARTUP_ONLY").is_some() {
        return; // test hook (rust/tools/compare_schema.py): do the startup work, then exit
    }
    // Listen where `BIND_HOST` says (the security guard of `startup::run` has already looked at the same value).
    let (host, port) = (settings.bind_host.clone(), settings.port);
    let listener = match tokio::net::TcpListener::bind((host.as_str(), port)).await {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("Cannot listen on {host}:{port}: {e}");
            std::process::exit(1);
        }
    };
    let state = state::AppState::new(settings);
    let scheduler = scheduler::start(&state).await;
    let app = units::app(&state);
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    eprintln!("Listening on {host}:{port}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("serving");
    scheduler.shutdown();
    state.garmin.stop();
}
