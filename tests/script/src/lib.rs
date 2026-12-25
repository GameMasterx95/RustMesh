//! Exercises everything a script can do, and what it must not be able to do.
use rustmesh_sdk::prelude::*;
use std::sync::atomic::{AtomicU32, Ordering};

rustmesh_sdk::script!();

#[rpc]
fn echo(_: &Ctx, body: Value) -> Result<Value> {
    log::info(format!("echo {body}"));
    Ok(body)
}

#[rpc]
fn who(ctx: &Ctx, _: Value) -> Result<User> {
    ctx.player().cloned()
}

#[rpc]
fn backend_only(ctx: &Ctx, _: Value) -> Result<&'static str> {
    ctx.require_backend()?;
    Ok("yes")
}

#[derive(Deserialize)]
struct Buy {
    price: u32,
}

#[rpc]
fn buy(ctx: &Ctx, request: Buy) -> Result<u32> {
    let me = ctx.player()?;
    storage::update(Owner::Player(&me.id), "wallet", "coins", |coins: &mut u32| {
        if *coins < request.price {
            bail!("not_enough_coins", "it costs {}", request.price);
        }
        *coins -= request.price;
        Ok(())
    })
}

#[rpc]
fn find(_: &Ctx, id: String) -> Result<Value> {
    let page = storage::list::<Value>(&storage::Filter { owner: Some("*"), ..Default::default() })?;
    let coins = storage::get::<u32>(Owner::Player(&id), "wallet", "coins")?;
    Ok(json!({ "player": player(&id)?, "coins": coins, "objects": page.objects.len() }))
}

/// Each call must start from zero.
#[rpc]
fn remember(_: &Ctx, _: Value) -> Result<u32> {
    static CALLS: AtomicU32 = AtomicU32::new(0);
    Ok(CALLS.fetch_add(1, Ordering::Relaxed))
}

#[rpc]
fn spin(_: &Ctx, _: Value) -> Result<()> {
    loop {
        std::hint::black_box(0);
    }
}

#[rpc]
fn hog(_: &Ctx, _: Value) -> Result<usize> {
    let mut all = Vec::new();
    loop {
        all.push(vec![1u8; 1 << 20]);
        std::hint::black_box(&all);
    }
}

#[rpc]
fn dig(_: &Ctx, n: u64) -> Result<u64> {
    fn down(n: u64) -> u64 {
        std::hint::black_box(if n == 0 { 0 } else { 1 + down(n - 1) })
    }
    Ok(down(n))
}

#[rpc]
fn crash(_: &Ctx, _: Value) -> Result<()> {
    panic!("secret detail");
}

#[rpc]
fn shout(_: &Ctx, size: usize) -> Result<String> {
    Ok("a".repeat(size))
}

#[rpc]
fn odd_code(_: &Ctx, _: Value) -> Result<()> {
    bail!("<script>\"", "odd")
}

/// Everything here must come back empty-handed.
#[rpc]
fn escape(_: &Ctx, _: Value) -> Result<Value> {
    let files: Vec<_> = ["/etc/passwd", "/data/signing.key", "/proc/self/environ", "."]
        .iter()
        .filter(|p| std::fs::read(p).is_ok() || std::fs::read_dir(p).is_ok())
        .collect();
    let net = std::net::TcpStream::connect("127.0.0.1:55432").is_ok();
    let write = std::fs::write("/tmp/escaped", "x").is_ok();
    Ok(json!({ "files": files, "net": net, "write": write,
               "env": std::env::vars().count(), "args": std::env::args().count() }))
}

#[hook]
fn before_register(_: &Ctx, event: &mut BeforeRegister) -> Result<()> {
    if event.email.as_deref().is_some_and(|e| e.ends_with("@banned.example")) {
        bail!("domain_banned", "that domain is not welcome");
    }
    event.username = event.username.take().map(|u| u.to_uppercase());
    Ok(())
}

#[hook]
fn after_login(ctx: &Ctx, event: &mut AfterLogin) -> Result<()> {
    if event.created {
        storage::set(Owner::Player(&ctx.player()?.id), "wallet", "coins", &100)?;
    }
    Ok(())
}

#[hook]
fn before_save(_: &Ctx, event: &mut BeforeSave) -> Result<()> {
    for change in &mut event.changes {
        match (change.collection.as_str(), &mut change.value) {
            ("forbidden", _) => bail!("not_here", "nothing is saved here"),
            ("scores", Some(v)) => *v = json!(v.as_u64().unwrap_or(0).min(1000)),
            _ => {}
        }
    }
    Ok(())
}

/// Counts what happens and answers messages.
struct Arena {
    ticks: u32,
    joined: u32,
}

#[room("arena", tick_rate = 20)]
impl Room for Arena {
    fn create(ctx: &RoomCtx, options: &RoomOptions) -> Result<Self> {
        if options.params["level"] == 99 {
            bail!("no_such_level", "there is no level 99");
        }
        ctx.set_state(
            &json!({ "level": options.params["level"], "by": options.creator.username }),
        )?;
        Ok(Self { ticks: 0, joined: 0 })
    }

    fn on_admit(&mut self, _: &RoomCtx, user: &User) -> Result<()> {
        if user.username.as_deref() == Some("GRUMPY") {
            bail!("too_grumpy", "come back happier");
        }
        Ok(())
    }

    fn on_join(&mut self, ctx: &RoomCtx, player: &RoomPlayer) {
        self.joined += 1;
        ctx.send(player.slot, 1, &json!({ "welcome": player.name, "number": self.joined }));
    }

    fn on_leave(&mut self, ctx: &RoomCtx, player: &RoomPlayer, reason: &str) {
        ctx.broadcast(2, &json!({ "gone": player.slot, "reason": reason }));
    }

    fn on_connection(&mut self, ctx: &RoomCtx, player: &RoomPlayer) {
        ctx.broadcast(3, &player.connected);
    }

    fn on_message(&mut self, ctx: &RoomCtx, from: &RoomPlayer, op: u16, data: &[u8]) {
        match op {
            10 => ctx.broadcast(10, &json!({ "from": from.slot, "bytes": data.len() })),
            11 => ctx.send(from.slot, 11, &self.ticks),
            12 => loop {
                std::hint::black_box(0);
            },
            13 => panic!("room crash"),
            14 => ctx.kick(from.slot),
            15 => ctx.close(),
            _ => {}
        }
    }

    fn on_tick(&mut self, _: &RoomCtx, seconds: f32) {
        assert!(seconds < 5.0);
        self.ticks += 1;
    }

    fn on_end(&mut self, _: &RoomCtx) {
        let _ = storage::set(Owner::Project, "results", "last", &json!({ "joined": self.joined }));
        log::info("the end");
    }
}
