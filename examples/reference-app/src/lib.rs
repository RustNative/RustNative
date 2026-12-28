//! The reference application's Android entry (the desktop one is
//! `main.rs`): the layout conformance suite's reference screen, as the
//! Android backend realizes it.

#[cfg(target_os = "android")]
mod android {
    use rustnative_conformance::reference::{ReferenceScreen, Variant};
    use rustnative_core::{Application, Component, Platform, Size, Window};

    fn main() -> Result<(), Box<dyn std::error::Error>> {
        let application = Application::new(
            ReferenceScreen::new(Variant { pseudo: false, right_to_left: false }),
            Window::new("Reference application", Size::new(480, 600)),
        );
        rustnative_host::HostPlatform::new().run(application)?;
        Ok(())
    }

    rustnative_host::export_main!(main);
}
