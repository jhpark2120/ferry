#![windows_subsystem = "windows"]
mod bundle;
mod comfort;
mod commands;
mod identity;
mod lab;
mod model;
mod queue;
mod smart;
mod tailscale;
mod tray;
mod wire;
fn main() {
    commands::start()
}
