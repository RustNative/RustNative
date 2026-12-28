// Task 3.10 step 3: a platform keeps the application it runs. There is
// nothing left to ask, or to run again.
use rustnative_core::{Application, Platform, RunError};

fn run_twice<P: Platform>(
    platform: &mut P,
    application: Application,
) -> Result<(), RunError<P::Error>> {
    platform.run(application)?;
    let _ = application.window_ids();
    platform.run(application)
}

fn main() {}
