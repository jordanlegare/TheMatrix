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

    iced::application(app::App::default, app::update, app::view)
        .subscription(app::subscription)
        .title("TheMatrix — encrypted file distribution")
        .theme(|_: &app::App| iced::Theme::Dark)
        .window_size(iced::Size::new(1060.0, 820.0))
        .run()
}
