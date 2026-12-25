//! Links between RustMesh servers.
//!
//! One server is the **main**: it has the accounts and data, and decides where rooms go. The
//! others are **nodes**: they run rooms. The main calls the nodes over QUIC, and nodes use the
//! same connection to ask for data. Each side is known by its certificate's fingerprint,
//! exchanged once when linking, so no domain or certificate authority is involved.
pub mod balance;
pub mod identity;
pub mod local;
pub mod matchmaker;
pub mod messages;
pub mod net;

pub use identity::{Fingerprint, Identity, NodeKey};
pub use local::{Local, Role};
pub use net::{Link, Net};
