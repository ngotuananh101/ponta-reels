extern crate self as ponta_studio;

pub mod ai;
pub mod assets;
mod commands;
mod machine;
pub mod contracts;
pub mod db;
pub mod error;
pub mod events;
mod platform;
pub mod preview;
pub mod process;
pub mod projects;
pub mod render;
pub mod providers;
pub mod sidecars;
pub mod storage;
pub use error::{AppError, AppResult};

pub fn crate_ready() -> bool {
    true
}

pub fn run() {
    platform::configure_webkit();
    commands::run();
}

#[cfg(test)]
mod tests {
    #[test]
    fn crate_is_ready() {
        assert!(ponta_studio::crate_ready());
    }
}
