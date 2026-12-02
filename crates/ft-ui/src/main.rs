//! Finance Tracker native Rust Wayland desktop application (`iced` + `tiny-skia`).

mod state;
mod views;
mod widgets;

use iced::{Font, Size, window};

use state::FinanceApp;

fn main() -> iced::Result {
    // §2.3 Mandatory RAM & thread-pool limits on 18-core Meteor Lake before initializing iced/tokio.
    // SAFETY: Called single-threaded at process startup before spawning any worker threads.
    unsafe {
        if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
            std::env::set_var("TOKIO_WORKER_THREADS", "2");
        }
        if std::env::var_os("RAYON_NUM_THREADS").is_none() {
            std::env::set_var("RAYON_NUM_THREADS", "2");
        }
        if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
            std::env::set_var("MALLOC_ARENA_MAX", "2");
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    iced::application(FinanceApp::title, FinanceApp::update, FinanceApp::view)
        .subscription(FinanceApp::subscription)
        .theme(FinanceApp::theme)
        .default_font(Font::with_name("DejaVu Sans"))
        .window(window::Settings {
            size: Size::new(1440.0, 900.0),
            min_size: Some(Size::new(1200.0, 800.0)),
            exit_on_close_request: false,
            ..Default::default()
        })
        .run_with(FinanceApp::new)
}
