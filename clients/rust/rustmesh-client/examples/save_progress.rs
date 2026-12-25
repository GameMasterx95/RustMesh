//! Saves progress as a guest: cargo run -p rustmesh-client --example save_progress -- URL PROJECT_ID
//! The guest method must be on in the project's Login tab.
use rustmesh_client::{RustMesh, new_device_id};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
struct Progress {
    level: u32,
    coins: u32,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(url), Some(project)) = (args.next(), args.next()) else {
        return Err("usage: save_progress URL PROJECT_ID".into());
    };
    let mesh = RustMesh::new(&url, &project)?;
    // A real game keeps this id on the device, to be the same player next time.
    let me = mesh.login_guest(&new_device_id()).await?;
    println!("playing as {}", me.player.id);

    mesh.set("progress", "slot1", &Progress { level: 3, coins: 120 }).await?;
    let saved = mesh.get::<Progress>("progress", "slot1").await?;
    println!("saved: {:?}", saved.map(|o| o.value));
    Ok(())
}
