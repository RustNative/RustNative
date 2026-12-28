#![cfg_attr(windows, windows_subsystem = "windows")]

use rustnative_core::{Application, Component, Platform, Window};
use rustnative_host::HostPlatform;
use span::{DESKTOP_WINDOW, Thermostat};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let application =
        Application::new(Thermostat::new(()), Window::new("Thermostat", DESKTOP_WINDOW));
    HostPlatform::new().run(application)?;
    Ok(())
}
