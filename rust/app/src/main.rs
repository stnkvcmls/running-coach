mod auth;
mod clock;
mod coach;
mod config;
mod crypto;
mod error;
mod fmt;
mod garmin;
mod original;
mod push;
mod pyb64;
mod pyfloat;
mod pyquery;
mod routes;
mod scheduler;
mod state;
mod units;
mod user;

use std::net::SocketAddr;

use axum::serve::ListenerExt;
use original::shutdown_signal;

#[tokio::main]
async fn main() {
    original::report_fallbacks();
    clock::init();
    let original = original::Original::start().await;
    let state = state::AppState::new(original.clone(), config::Settings::from_env());
    // After the original is up: it creates and migrates the database before it listens.
    let scheduler = scheduler::start(&state).await;
    let app = units::router(&state).with_state(state.clone());
    let port = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], port)))
        .await
        .expect("binding the port");
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("serving");
    scheduler.shutdown();
    original.stop();
    state.garmin.stop();
}
