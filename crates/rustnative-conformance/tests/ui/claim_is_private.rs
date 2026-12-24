// Review Focus 5 / Appendix-1 D3: only an `Application` issues the UI-thread
// proof (`Application::ui_thread`), so no other thread can mint one.
fn main() {
    let _proof = rustnative_core::UiThread::claim();
}
