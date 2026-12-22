#![windows_subsystem = "windows"]
mod bundle;
mod commands;
mod identity;
mod lab;
mod model;
mod queue;
mod tailscale;
mod tray;
mod wire;
fn main() {
    commands::start()
}
