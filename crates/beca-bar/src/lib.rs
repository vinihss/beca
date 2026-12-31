//! Status bar implementation: layout, Hyprland geometry, widgets and rendering.

use anyhow::Result;
use std::process::Command;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

pub mod hyprland;
pub mod show;

pub use hyprland::clear_reserved_for_position;
pub use show::show;
