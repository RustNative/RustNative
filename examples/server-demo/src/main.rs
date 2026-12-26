//! The notes server: `cargo run -p server-demo`, then sign in at
//! <http://127.0.0.1:8080/> as `ada` / `analytical engine`.

use std::path::Path;

use rustnative_server::config::key;
use rustnative_server::db::Db;
use rustnative_server::jobs::Jobs;
use server_demo::{IndexNote, app, database, settings};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (settings, sources) = settings(Path::new(env!("CARGO_MANIFEST_DIR")))?;
    let db = Db::open(&settings.database, 4)?;
    database(&db)?;
    let jobs = Jobs::new(db.clone())?.register::<IndexNote>();
    let key = key("NOTES_SECRET_KEY", Some(settings.secret_key.expose()))?;
    let application = app(&db, &jobs, *key.expose())?;
    println!("notes: configuration from {}", sources.join(", "));
    for line in application.report() {
        println!("notes: {line}");
    }
    let listener = tokio::net::TcpListener::bind(&settings.address).await?;
    println!("notes: listening on http://{}", listener.local_addr()?);
    let worker = tokio::spawn({
        let jobs = jobs.clone();
        async move { jobs.run(std::time::Duration::from_secs(1), std::future::pending()).await }
    });
    application
        .into_service()
        .serve(listener, async {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "if Ctrl-C cannot be listened for, the demo shuts down at once"
            )]
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    worker.abort();
    Ok(())
}
