//! An application is given to its platform, in one place and in others.
use rustnative_core::{Application, Platform as _, Window};
use rustnative_host::{AppIdentity, HostPlatform};

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let identity = AppIdentity::new("com.example.notes", "Notes");
    if rustnative_host::wants_terminal() {
        let mut platform = rustnative_host::terminal(&identity);
        let mut application = Application::new(root(), Window::default());
        platform.run(&mut application)?;
        return Ok(());
    }
    let mut application = Application::new(root(), Window::default());
    application.set_theme(theme()); // it is still set here
    HostPlatform::new().with_app_id("com.example.notes").run(&mut application)?;
    Ok(())
}

// It is lent the application, and only who made it can give it away.
pub fn start(application: &mut Application) {
    if let Err(error) = HostPlatform::new().run(application) {
        eprintln!("{error}");
    }
}

pub fn twice() -> Result<(), Box<dyn std::error::Error>> {
    let mut application = Application::new(root(), Window::default());
    HostPlatform::new().run(&mut application)?;
    println!("{}", application.windows().len());
    Ok(())
}

// Nothing of the framework's.
pub fn other(mut runner: crate::Runner, mut job: crate::Job) {
    runner.run(&mut job);
}
