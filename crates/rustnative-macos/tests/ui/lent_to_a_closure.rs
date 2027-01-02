use rustnative_macos::MacosPlatform;
use rustnative_core::Application;

fn returned(platform: &MacosPlatform, application: &mut Application) {
    let _guest = platform.with_external(application, |guest| guest);
}

fn kept(platform: &MacosPlatform, application: &mut Application) {
    let mut escaped = None;
    let _ran = platform.with_external(application, |guest| escaped = Some(guest));
}

fn embedded_and_returned(platform: &MacosPlatform, application: &mut Application) {
    let _root = platform.embed(application, |root| root);
}

fn embedded_and_kept(platform: &MacosPlatform, application: &mut Application) {
    let mut escaped = None;
    let _ran = platform.embed(application, |root| escaped = Some(root));
}

fn main() {}
