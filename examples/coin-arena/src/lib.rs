//! The server side of a game where players race for coins. They say where they want to go;
//! the server moves them and decides who gets each coin, so a modified game gains nothing.
use rustmesh_sdk::prelude::*;
use std::collections::BTreeMap;

rustmesh_sdk::script!();

const WIDTH: f32 = 800.0;
const HEIGHT: f32 = 500.0;
const SPEED: f32 = 260.0;
const REACH: f32 = 28.0;
const COINS: usize = 6;

// Message numbers, the same as in the page.
const DIRECTION: u16 = 1;
const WORLD: u16 = 2;
const RESULT: u16 = 3;

fn wallet<T>(player: &str, change: impl Fn(&mut u32) -> Result<T>) -> Result<u32> {
    // Players can never write in collections that start with "server_".
    storage::update(Owner::Player(player), "server_wallet", "coins", |c| change(c).map(|_| ()))
}

#[hook]
fn after_login(ctx: &Ctx, event: &mut AfterLogin) -> Result<()> {
    if event.created {
        wallet(&ctx.player()?.id, |coins| {
            *coins = 10;
            Ok(())
        })?;
    }
    Ok(())
}

#[derive(Serialize)]
struct Profile {
    coins: u32,
    color: String,
}

const COLORS: [(&str, u32); 4] =
    [("#06d6a0", 0), ("#4cc9f0", 20), ("#c77dff", 40), ("#ffd166", 80)];

#[rpc]
fn profile(ctx: &Ctx, _: ()) -> Result<Profile> {
    let owner = Owner::Player(&ctx.player()?.id);
    Ok(Profile {
        coins: storage::get(owner, "server_wallet", "coins")?.unwrap_or(0),
        color: storage::get(owner, "server_looks", "color")?.unwrap_or(COLORS[0].0.into()),
    })
}

#[rpc]
fn buy_color(ctx: &Ctx, color: String) -> Result<Profile> {
    let me = ctx.player()?;
    let Some((_, price)) = COLORS.iter().find(|(c, _)| *c == color) else {
        bail!("unknown_color", "that color is not for sale");
    };
    // The price is decided here: the game only says what it wants.
    let coins = wallet(&me.id, |coins| {
        if *coins < *price {
            bail!("not_enough_coins", "it costs {price} coins");
        }
        *coins -= price;
        Ok(())
    })?;
    storage::set(Owner::Player(&me.id), "server_looks", "color", &color)?;
    log::info(format!("{} bought {color}", me.id));
    Ok(Profile { coins, color })
}

struct Racer {
    account: String,
    name: String,
    color: String,
    x: f32,
    y: f32,
    /// Where the player is pushing, never longer than 1.
    push: (f32, f32),
    coins: u32,
}

struct Race {
    racers: BTreeMap<u16, Racer>,
    coins: Vec<(f32, f32)>,
    left: f32,
    random: u32,
}

impl Race {
    /// Small and good enough for placing coins.
    fn random(&mut self, below: f32) -> f32 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 17;
        self.random ^= self.random << 5;
        (self.random % 10_000) as f32 / 10_000.0 * below
    }

    fn drop_coin(&mut self) {
        let coin = (30.0 + self.random(WIDTH - 60.0), 30.0 + self.random(HEIGHT - 60.0));
        self.coins.push(coin);
    }

    fn pay(racer: &Racer) {
        if racer.coins > 0
            && let Err(e) = wallet(&racer.account, |c| {
                *c += racer.coins;
                Ok(())
            })
        {
            log::error(format!("{} is owed {} coins: {e}", racer.account, racer.coins));
        }
    }
}

#[room("race", tick_rate = 20)]
impl Room for Race {
    fn create(_ctx: &RoomCtx, options: &RoomOptions) -> Result<Self> {
        // Whatever the game asks for stays within reason.
        let seconds = options.params["seconds"].as_f64().unwrap_or(60.0).clamp(10.0, 300.0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let seed = now.map_or(1, |d| d.subsec_nanos()) | 1;
        let mut race =
            Self { racers: BTreeMap::new(), coins: Vec::new(), left: seconds as f32, random: seed };
        for _ in 0..COINS {
            race.drop_coin();
        }
        log::info(format!("race of {seconds} s by {}", options.creator.id));
        Ok(race)
    }

    fn on_join(&mut self, _ctx: &RoomCtx, player: &RoomPlayer) {
        let owner = Owner::Player(&player.id);
        let color = storage::get(owner, "server_looks", "color").ok().flatten();
        let racer = Racer {
            account: player.id.clone(),
            name: player.name.clone().unwrap_or("Guest".into()),
            color: color.unwrap_or(COLORS[0].0.into()),
            x: 40.0 + self.random(WIDTH - 80.0),
            y: 40.0 + self.random(HEIGHT - 80.0),
            push: (0.0, 0.0),
            coins: 0,
        };
        self.racers.insert(player.slot, racer);
    }

    fn on_leave(&mut self, _ctx: &RoomCtx, player: &RoomPlayer, _reason: &str) {
        if let Some(racer) = self.racers.remove(&player.slot) {
            Self::pay(&racer);
        }
    }

    fn on_connection(&mut self, _ctx: &RoomCtx, player: &RoomPlayer) {
        if let Some(racer) = self.racers.get_mut(&player.slot) {
            racer.push = (0.0, 0.0);
        }
    }

    fn on_message(&mut self, _ctx: &RoomCtx, from: &RoomPlayer, op: u16, data: &[u8]) {
        let (Some(racer), DIRECTION, Some((x, y))) =
            (self.racers.get_mut(&from.slot), op, data.split_first_chunk::<4>())
        else {
            return;
        };
        let Some(y) = y.first_chunk::<4>() else { return };
        let (x, y) = (f32::from_le_bytes(*x), f32::from_le_bytes(*y));
        let length = x.hypot(y);
        // Someone could send a thousand, to go a thousand times faster, or not a number.
        racer.push = match length {
            l if !l.is_finite() => (0.0, 0.0),
            l if l > 1.0 => (x / l, y / l),
            _ => (x, y),
        };
    }

    fn on_tick(&mut self, ctx: &RoomCtx, seconds: f32) {
        self.left -= seconds;
        let mut taken = 0;
        for racer in self.racers.values_mut() {
            racer.x = (racer.x + racer.push.0 * SPEED * seconds).clamp(16.0, WIDTH - 16.0);
            racer.y = (racer.y + racer.push.1 * SPEED * seconds).clamp(16.0, HEIGHT - 16.0);
            let before = self.coins.len();
            self.coins.retain(|(x, y)| (x - racer.x).hypot(y - racer.y) > REACH);
            racer.coins += (before - self.coins.len()) as u32;
            taken += before - self.coins.len();
        }
        for _ in 0..taken {
            self.drop_coin();
        }
        let racers: Vec<_> = self
            .racers
            .iter()
            .map(|(slot, r)| {
                json!({ "slot": slot, "name": r.name, "color": r.color, "coins": r.coins,
                        "x": r.x.round(), "y": r.y.round() })
            })
            .collect();
        if self.left > 0.0 {
            ctx.broadcast(
                WORLD,
                &json!({ "left": self.left.ceil(), "coins": self.coins, "racers": racers }),
            );
        } else {
            ctx.broadcast(RESULT, &racers);
            // Everyone leaves, and on_leave pays them.
            ctx.close();
        }
    }
}
