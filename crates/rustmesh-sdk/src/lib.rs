//! Write the server side of a RustMesh game.
//!
//! ```ignore
//! use rustmesh_sdk::prelude::*;
//!
//! rustmesh_sdk::script!();
//!
//! #[rpc]
//! fn daily_reward(ctx: &Ctx, _: ()) -> Result<u32> {
//!     let me = ctx.player()?;
//!     let coins: u32 = storage::get(Owner::Player(&me.id), "server_wallet", "coins")?.unwrap_or(0);
//!     storage::set(Owner::Player(&me.id), "server_wallet", "coins", &(coins + 10))?;
//!     Ok(coins + 10)
//! }
//! ```
//!
//! Scripts run on the server inside a sandbox: they have no files or network, and reach the
//! game only through this crate. Each call starts with fresh memory, so keep what must last
//! in [`storage`]. A room keeps its memory for as long as it exists.
#[doc(hidden)]
pub mod bindings {
    wit_bindgen::generate!({
        world: "script",
        path: "wit",
        pub_export_macro: true,
        default_bindings_module: "rustmesh_sdk::__private::bindings",
    });
}
mod room;
pub mod storage;

pub use room::{Room, RoomCtx, RoomOptions, RoomPlayer, RoomUpdate};
pub use rustmesh_sdk_macros::{hook, room, rpc};

use bindings::rustmesh::script::host;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fmt;

pub mod prelude {
    pub use crate::{
        AfterLogin, BeforeRegister, BeforeSave, Ctx, Error, Result, Room, RoomCtx, RoomOptions,
        RoomPlayer, RoomUpdate, User, bail, hook, log, player, room, rpc,
        storage::{self, Owner},
    };
    pub use serde::{Deserialize, Serialize};
    pub use serde_json::{Value, json};
}

/// A refusal that reaches the game. `code` is for the program, `message` for people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: String,
    pub message: String,
}

impl Error {
    /// `code` should be short, such as `not_enough_coins`.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for Error {}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::new("invalid_value", e.to_string())
    }
}

impl From<host::Failure> for Error {
    fn from(e: host::Failure) -> Self {
        Self { code: e.code, message: e.message }
    }
}

impl From<Error> for host::Failure {
    fn from(e: Error) -> Self {
        Self { code: e.code, message: e.message }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Stops with an error: `bail!("not_enough_coins", "it costs {price}")`.
#[macro_export]
macro_rules! bail {
    ($code:expr, $($message:tt)+) => {
        return Err($crate::Error::new($code, format!($($message)+)))
    };
}

/// A player's account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub username: Option<String>,
    pub display_name: Option<String>,
    /// `None` for players without email and password.
    pub email: Option<String>,
}

/// Who is calling.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Ctx {
    player: Option<User>,
}

impl Ctx {
    /// The player who is calling. Fails if it was your own backend, with the private key.
    pub fn player(&self) -> Result<&User> {
        self.player
            .as_ref()
            .ok_or_else(|| Error::new("player_required", "only players can call this"))
    }

    /// True if it was your own backend, with the private key.
    pub fn is_backend(&self) -> bool {
        self.player.is_none()
    }

    /// For functions that games must not call.
    pub fn require_backend(&self) -> Result<()> {
        if self.is_backend() {
            Ok(())
        } else {
            Err(Error::new("backend_only", "games cannot call this"))
        }
    }
}

/// Before an account is created. Return an error to refuse it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeforeRegister {
    /// `email`, `google` or `guest`.
    pub method: String,
    pub email: Option<String>,
    /// Can be changed.
    pub username: Option<String>,
}

/// After signing in or registering. An error here is only logged.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AfterLogin {
    /// True the first time.
    pub created: bool,
    pub method: String,
}

/// Before a player saves data. Values can be changed; return an error to refuse them all.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeforeSave {
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Change {
    pub collection: String,
    pub key: String,
    /// `None` when the object is being deleted.
    pub value: Option<serde_json::Value>,
}

/// Looks up any player by id.
pub fn player(id: &str) -> Result<Option<User>> {
    Ok(host::player_get(id)?.map(|p| serde_json::from_str(&p)).transpose()?)
}

/// Messages for the console's Scripts tab and `rmesh logs`.
pub mod log {
    use super::host::{self, Level};

    pub fn debug(message: impl AsRef<str>) {
        host::log(Level::Debug, message.as_ref());
    }
    pub fn info(message: impl AsRef<str>) {
        host::log(Level::Info, message.as_ref());
    }
    pub fn warn(message: impl AsRef<str>) {
        host::log(Level::Warn, message.as_ref());
    }
    pub fn error(message: impl AsRef<str>) {
        host::log(Level::Error, message.as_ref());
    }
}

/// Turns the crate into a script. Write it once, anywhere at the top level.
#[macro_export]
macro_rules! script {
    () => {
        $crate::__private::bindings::export!(Script with_types_in $crate::__private::bindings);
        use $crate::__private::Script;
    };
}

#[doc(hidden)]
pub mod __private {
    pub use super::bindings;
    pub use inventory;

    use super::*;
    use bindings::{Guest, rustmesh::script::host::Failure};
    use room::Running;

    pub type Handler = fn(&Ctx, &str) -> Result<String>;

    pub struct Rpc {
        pub name: &'static str,
        pub run: Handler,
    }
    pub struct Hook {
        pub name: &'static str,
        pub run: Handler,
    }
    pub struct RoomKind {
        pub kind: &'static str,
        pub tick_rate: u16,
        pub create: fn(&RoomCtx, &RoomOptions) -> Result<Box<dyn Room>>,
    }
    inventory::collect!(Rpc);
    inventory::collect!(Hook);
    inventory::collect!(RoomKind);

    pub fn request<T: DeserializeOwned>(body: &str) -> Result<T> {
        serde_json::from_str(body).map_err(|e| Error::new("invalid_request", e.to_string()))
    }
    pub fn reply<T: Serialize>(value: &T) -> Result<String> {
        Ok(serde_json::to_string(value)?)
    }

    /// Panics end the call; this leaves their message in the log.
    fn prepare() {
        std::panic::set_hook(Box::new(|p| log::error(p.to_string())));
    }

    fn run(handler: Option<Handler>, caller: &str, body: &str) -> Result<String, Failure> {
        prepare();
        let handler =
            handler.ok_or_else(|| Error::new("not_found", "the script has no such function"))?;
        Ok(handler(&request(caller)?, body)?)
    }

    pub struct Script;

    impl Guest for Script {
        fn describe() -> String {
            let rooms: Vec<_> = inventory::iter::<RoomKind>()
                .map(|r| serde_json::json!({ "kind": r.kind, "tick_rate": r.tick_rate }))
                .collect();
            serde_json::json!({
                "functions": inventory::iter::<Rpc>().map(|r| r.name).collect::<Vec<_>>(),
                "hooks": inventory::iter::<Hook>().map(|h| h.name).collect::<Vec<_>>(),
                "rooms": rooms,
            })
            .to_string()
        }

        fn call(name: String, caller: String, body: String) -> Result<String, Failure> {
            run(inventory::iter::<Rpc>().find(|r| r.name == name).map(|r| r.run), &caller, &body)
        }

        fn hook(name: String, caller: String, body: String) -> Result<String, Failure> {
            run(inventory::iter::<Hook>().find(|h| h.name == name).map(|h| h.run), &caller, &body)
        }

        fn room_create(options: String) -> Result<(), Failure> {
            prepare();
            let options: RoomOptions = request(&options)?;
            let kind = inventory::iter::<RoomKind>()
                .find(|r| r.kind == options.kind)
                .ok_or_else(|| Error::new("not_found", "the script has no such kind of room"))?;
            Ok(Running::start(kind.create, options)?)
        }

        fn room_admit(user: String) -> Result<(), Failure> {
            let user: User = request(&user)?;
            Ok(Running::with(|ctx, room| room.on_admit(ctx, &user)).unwrap_or(Ok(()))?)
        }

        fn room_join(player: String) {
            Running::joined(&player);
        }

        fn room_player(player: String) {
            Running::changed(&player);
        }

        fn room_leave(slot: u16, reason: String) {
            Running::left(slot, &reason);
        }

        fn room_message(slot: u16, op: u16, data: Vec<u8>) {
            Running::with(|ctx, room| {
                if let Some(from) = ctx.player(slot) {
                    room.on_message(ctx, &from, op, &data);
                }
            });
        }

        fn room_tick(seconds: f32) {
            Running::with(|ctx, room| room.on_tick(ctx, seconds));
        }

        fn room_end() {
            Running::with(|ctx, room| room.on_end(ctx));
        }
    }
}
