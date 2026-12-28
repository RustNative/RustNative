use rustnative_windows::WindowsPlatform;
use rustnative_core::Application;

fn returned(platform: &WindowsPlatform, application: &mut Application) {
    let _guest = platform.with_external(application, |guest| guest);
}

fn kept(platform: &WindowsPlatform, application: &mut Application) {
    let mut escaped = None;
    let _ran = platform.with_external(application, |guest| escaped = Some(guest));
}

fn embedded_and_returned(platform: &WindowsPlatform, application: &mut Application) {
    let _root = platform.embed(std::ptr::null_mut(), application, |root| root);
}

fn embedded_and_kept(platform: &WindowsPlatform, application: &mut Application) {
    let mut escaped = None;
    let _ran = platform.embed(std::ptr::null_mut(), application, |root| escaped = Some(root));
}

fn main() {}
