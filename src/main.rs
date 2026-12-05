#![recursion_limit = "512"]

mod app;
mod crypto;
mod download_store;
mod dht;
mod discovery;
mod matrix;
pub mod peer_manager;
mod provider_store;
mod resume_store;
mod transfer;

use tracing_subscriber::EnvFilter;

fn main() -> iced::Result {
    // Matrix SDK logs some recoverable missing-resource responses at ERROR
    // before its helpers convert them into normal absence (for example, a
    // missing account-data event). Keep those low-level implementation details
    // out of the default console while retaining application-level errors.
    // Setting RUST_LOG explicitly opts into the requested SDK diagnostics.
    let log_filter = std::env::var_os("RUST_LOG").map_or_else(
        || {
            EnvFilter::new(
                "info,matrix_sdk::http_client=off,matrix_sdk::latest_events::room_latest_events=off",
            )
        },
        |_| EnvFilter::from_default_env(),
    );

    let _ = tracing_subscriber::fmt()
        .with_env_filter(log_filter)
        .try_init();

    iced::daemon(app::App::new, app::update, app::view)
        .subscription(app::subscription)
        .title(app::title)
        .theme(app::theme)
        .run()
}
