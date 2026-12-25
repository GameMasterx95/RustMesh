use rustmesh_sdk::prelude::*;

rustmesh_sdk::script!();

/// Games call this with `mesh.rpc("hello", { name: "Ana" })`.
#[rpc]
fn hello(_ctx: &Ctx, request: Hello) -> Result<Greeting> {
    log::info(format!("saying hello to {}", request.name));
    Ok(Greeting { text: format!("Hello, {}!", request.name) })
}

#[derive(Deserialize)]
struct Hello {
    name: String,
}

#[derive(Serialize)]
struct Greeting {
    text: String,
}

/// Every new player starts with 100 coins, which only the server can change.
#[hook]
fn after_login(ctx: &Ctx, event: &mut AfterLogin) -> Result<()> {
    if event.created {
        let me = ctx.player()?;
        storage::set(Owner::Player(&me.id), "server_wallet", "coins", &100)?;
    }
    Ok(())
}
