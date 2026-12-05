#![forbid(unsafe_code)]

#[cfg(all(test, feature = "native-ui-tests"))]
extern crate gpui_kit as gpui;

mod app;
mod application;
pub mod host;
mod node_log;
mod theme;
#[allow(dead_code)]
mod theme_tokens;
pub mod ui;
mod update;
pub mod views;
pub mod widgets;

pub use application::run;
