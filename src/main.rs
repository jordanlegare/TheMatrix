#![recursion_limit = "512"]

mod app;
mod crypto;
mod dht;
mod matrix;
mod transfer;

use tracing_subscriber::EnvFilter;

fn main() -> iced::Result {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .try_init();

    iced::daemon(app::App::new, app::update, app::view)
        .subscription(app::subscription)
        .title(app::title)
        .theme(app::theme)
        .run()
}
