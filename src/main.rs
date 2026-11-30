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

    iced::application("TheMatrix — encrypted file distribution", app::update, app::view)
        .theme(|_| iced::Theme::Dark)
        .window_size(iced::Size::new(1060.0, 820.0))
        .run()
}
