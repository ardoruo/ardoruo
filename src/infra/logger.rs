use tracing_subscriber::{EnvFilter, fmt};

#[allow(dead_code)]
pub fn init_logger() {
    fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_thread_ids(true)
        .with_target(true)
        .init();
}

#[allow(dead_code)]
pub fn init_logger_with_filter(filter: &str) {
    fmt()
        .with_env_filter(filter.to_string())
        .with_thread_ids(true)
        .with_target(true)
        .init();
}
