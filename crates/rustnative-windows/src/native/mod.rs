//! The native Win32 window backend: reconciles the platform-independent
//! Rust UI tree against real Win32 windows and controls, and runs the
//! message loop that drives it.

pub(crate) mod accelerator;
mod animation;
#[cfg(test)]
mod animation_integration;
mod app;
// Node visits are counted in debug builds only.
#[cfg(all(test, debug_assertions))]
mod budget_integration;
#[cfg(test)]
mod callback_integration;
#[cfg(test)]
mod capture;
#[cfg(test)]
mod com_integration;
mod commands;
#[cfg(test)]
mod components_integration;
mod container;
pub(crate) mod context;
#[cfg(test)]
mod controls_integration;
mod cursor;
#[cfg(test)]
mod data_integration;
mod delivered;
pub(crate) mod dpi;
#[cfg(test)]
mod dpi_integration;
mod ear;
pub(crate) mod embed;
#[cfg(test)]
mod far_content_integration;
#[cfg(test)]
mod focus_back_integration;
pub(crate) mod foreign;
pub(crate) mod graphics;
#[cfg(test)]
mod graphics_integration;
#[cfg(test)]
mod guarantees_integration;
#[cfg(test)]
pub(crate) mod harness;
#[cfg(test)]
mod held_integration;
pub(crate) mod host_content;
mod host_traits;
#[cfg(test)]
mod i18n_integration;
pub(crate) mod input;
#[cfg(test)]
mod input_integration;
mod inspect;
#[cfg(test)]
mod inspect_integration;
#[cfg(test)]
mod integration;
mod lifecycle;
#[cfg(test)]
mod long_text_integration;
mod measure;
mod memory_watch;
mod menu;
pub(crate) mod message_loop;
pub(crate) mod modal;
#[cfg(test)]
mod modal_integration;
#[cfg(test)]
mod mouse_driver;
#[cfg(test)]
mod navigation_integration;
#[cfg(test)]
mod open_list_integration;
mod ownership;
#[cfg(test)]
mod preview_integration;
#[cfg(test)]
mod queued_press_integration;
#[cfg(test)]
mod read_only_integration;
#[cfg(test)]
mod reentry_integration;
mod registry;
pub(crate) mod rendering;
#[cfg(test)]
mod responsiveness_integration;
#[cfg(test)]
mod resting_rows_integration;
#[cfg(test)]
mod resting_rows_steps;
mod runtime;
mod save_timer;
pub(crate) mod single_instance;
#[cfg(test)]
mod stages_integration;
#[cfg(test)]
mod style_integration;
pub(crate) mod surfaces;
#[cfg(test)]
mod surfaces_integration;
mod teardown;
#[cfg(test)]
mod test_sight;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod told_integration;
#[cfg(test)]
mod turns;
#[cfg(test)]
mod typed_integration;
pub(crate) mod uia;
#[cfg(test)]
mod uia_integration;
#[cfg(test)]
mod uia_kinds_integration;
#[cfg(test)]
mod uia_text_integration;
mod user_data;
pub(crate) mod util;
#[cfg(test)]
mod value_driver;
mod virtual_list;
#[cfg(test)]
mod virtual_list_integration;
pub(crate) mod win32;
#[cfg(test)]
mod window_events_integration;
pub(crate) mod window_handles;

pub(super) use app::{prepare, run_application};

use windows_sys::Win32::UI::WindowsAndMessaging::WM_APP;

pub(crate) const WINDOW_CLASS_NAME: &str = "NativeRustFrameworkWindow";
pub(crate) const CONTAINER_CLASS_NAME: &str = "NativeRustFrameworkContainer";
pub(crate) const WM_FRAMEWORK_SCHEDULE: u32 = WM_APP + 1;
/// `WM_FRAMEWORK_SCHEDULE`'s `wParam` when it carries the window's resume
/// (`runtime::resume_tasks`) rather than a wake: its pump reports the
/// resume run (`Runtime::resume`), so the next may be queued (R2).
pub(crate) const SCHEDULE_RESUME: usize = 1;
pub(crate) const WM_MOUSELEAVE: u32 = 0x02A3;
