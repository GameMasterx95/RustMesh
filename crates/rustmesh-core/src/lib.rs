//! RustMesh domain logic. No HTTP here: the server crate maps these calls to routes.
pub mod admins;
pub mod audit;
pub mod error;
pub mod ids;
pub mod limiter;
pub mod methods;
pub mod password;
pub mod players;
pub mod projects;
pub mod scripts;
pub mod storage;
pub mod tokens;

pub use error::{Error, Result};
pub use ids::ProjectId;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");
