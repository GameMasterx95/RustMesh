use clap::{Parser, Subcommand};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    error::Error,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command as Process, ExitCode},
    time::Duration,
};

const TARGET: &str = "wasm32-wasip2";
const REPOSITORY: &str = "https://github.com/GameMasterx95/RustMesh";

type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

#[derive(Parser)]
#[command(name = "rmesh", version, about = "Create, build and deploy RustMesh server scripts")]
struct Cli {
    /// Folder of the script
    #[arg(long, short = 'C', default_value = ".", global = true)]
    dir: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start a script in a new folder
    New { name: String },
    /// Compile the script without sending it
    Build,
    /// Compile the script and put it to use
    Deploy {
        /// What changed, shown next to the version
        #[arg(long, short)]
        note: Option<String>,
        /// Keep showing the log afterwards
        #[arg(long)]
        logs: bool,
    },
    /// Show the script's log
    Logs {
        /// Keep waiting for more
        #[arg(long, short)]
        follow: bool,
    },
    /// List the versions on the server
    Versions,
    /// Go back to the previous version, or to the one given
    Rollback { version: Option<i64> },
    /// Stop running the script. Deploy or roll back to turn it on again
    Off,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let dir = &cli.dir;
    match cli.command {
        Command::New { name } => new(dir, &name),
        Command::Build => {
            let file = build(dir)?;
            println!("{} ({} kB)", file.display(), fs::metadata(&file)?.len() / 1000);
            Ok(())
        }
        Command::Deploy { note, logs } => {
            // First, so that a missing key does not cost a compilation.
            let server = Server::open(dir)?;
            let wasm = fs::read(build(dir)?)?;
            let seen = if logs { server.last_log()? } else { 0 };
            let query: Vec<_> = note.iter().map(|n| ("note", n)).collect();
            let v = server.send(server.post("scripts").query(&query).body(wasm))?;
            println!("Version {} is running.", v["version"]);
            for (what, key) in [("Functions", "functions"), ("Hooks", "hooks"), ("Rooms", "rooms")]
            {
                let names: Vec<&str> = v["manifest"][key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|n| n.as_str().or(n["kind"].as_str()))
                    .collect();
                if !names.is_empty() {
                    println!("  {what}: {}", names.join(", "));
                }
            }
            if logs { server.logs(seen, true) } else { Ok(()) }
        }
        Command::Logs { follow } => Server::open(dir)?.logs(0, follow),
        Command::Versions => {
            for v in Server::open(dir)?.versions()? {
                let mark = if v["active"] == true { "*" } else { " " };
                let day =
                    v["created_at"].as_str().unwrap_or_default().get(..16).unwrap_or_default();
                let note = v["note"].as_str().unwrap_or_default();
                println!("{mark} {:>4}  {}  {note}", v["version"], day);
            }
            Ok(())
        }
        Command::Rollback { version } => {
            let server = Server::open(dir)?;
            let version = match version {
                Some(v) => v,
                None => previous(&server.versions()?)?,
            };
            server.activate(json!(version))?;
            println!("Version {version} is running.");
            Ok(())
        }
        Command::Off => {
            Server::open(dir)?.activate(Value::Null)?;
            println!("The script is off.");
            Ok(())
        }
    }
}

/// The version before the one in use, from a list that starts with the newest.
fn previous(versions: &[Value]) -> Result<i64> {
    let active = versions
        .iter()
        .position(|v| v["active"] == true)
        .ok_or("the script is off; say which version: rmesh rollback NUMBER")?;
    let before = versions.get(active + 1).and_then(|v| v["version"].as_i64());
    Ok(before.ok_or("there is no earlier version")?)
}

fn local_time(text: &Value, format: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(text.as_str().unwrap_or_default())
        .map(|t| t.with_timezone(&chrono::Local).format(format).to_string())
        .unwrap_or_default()
}

fn new(dir: &Path, name: &str) -> Result<()> {
    let ok = name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        return Err("use lowercase letters, digits and dashes, starting with a letter".into());
    }
    let root = dir.join(name);
    if root.exists() {
        return Err(format!("{} already exists", root.display()).into());
    }
    fs::create_dir_all(root.join("src"))?;
    // RUSTMESH_SDK points to a local copy, to work on the SDK itself.
    let sdk = match std::env::var("RUSTMESH_SDK") {
        Ok(path) => format!("{{ path = {path:?} }}"),
        Err(_) => format!("{{ git = \"{REPOSITORY}\" }}"),
    };
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
         [lib]\ncrate-type = [\"cdylib\"]\n\n\
         [dependencies]\nrustmesh-sdk = {sdk}\nserde = {{ version = \"1\", features = [\"derive\"] }}\n\n\
         [profile.release]\nopt-level = \"s\"\nlto = true\nstrip = true\n\n\
         # Keeps it apart from any other Rust project in the folders above.\n[workspace]\n"
    );
    fs::write(root.join("Cargo.toml"), manifest)?;
    fs::write(root.join("src/lib.rs"), include_str!("../template/src/lib.rs"))?;
    fs::write(root.join("rustmesh.toml"), include_str!("../template/rustmesh.toml"))?;
    fs::write(root.join(".gitignore"), include_str!("../template/gitignore"))?;
    println!(
        "Created {}.\n\n\
         1. Put your project's ID in rustmesh.toml.\n\
         2. Save its private key in a file called .rustmesh-key, or in RUSTMESH_KEY.\n\
         3. cd {name} && rmesh deploy",
        root.display()
    );
    Ok(())
}

/// Returns the compiled script.
fn build(dir: &Path) -> Result<PathBuf> {
    if !dir.join("Cargo.toml").exists() {
        return Err("no Cargo.toml here; create a script with `rmesh new NAME`".into());
    }
    if let Ok(o) = Process::new("rustup").args(["target", "list", "--installed"]).output()
        && o.status.success()
        && !String::from_utf8_lossy(&o.stdout).lines().any(|l| l == TARGET)
    {
        return Err(format!("run this once, then try again: rustup target add {TARGET}").into());
    }
    let out = Process::new("cargo")
        .args(["build", "--release", "--target", TARGET])
        .args(["--message-format", "json-render-diagnostics"])
        .current_dir(dir)
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run cargo, is Rust installed? {e}"))?;
    if !out.status.success() {
        return Err("the script did not compile".into());
    }
    // The last library built is the script; its dependencies come before.
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|m| m["reason"] == "compiler-artifact")
        .filter_map(|m| {
            let files = m["filenames"].as_array()?;
            files.iter().filter_map(Value::as_str).find(|f| f.ends_with(".wasm")).map(PathBuf::from)
        })
        .next_back()
        .ok_or_else(|| "Cargo.toml needs `crate-type = [\"cdylib\"]` under [lib]".into())
}

#[derive(Deserialize)]
struct Config {
    url: String,
    project: String,
}

struct Server {
    http: reqwest::blocking::Client,
    base: String,
    key: String,
}

impl Server {
    fn open(dir: &Path) -> Result<Self> {
        let path = dir.join("rustmesh.toml");
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let c: Config = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        if c.project.len() <= 4 {
            return Err("put your project's ID in rustmesh.toml".into());
        }
        let key = std::env::var("RUSTMESH_KEY")
            .or_else(|_| fs::read_to_string(dir.join(".rustmesh-key")))
            .map_err(|_| "save the project's private key in .rustmesh-key or in RUSTMESH_KEY")?;
        let http =
            reqwest::blocking::Client::builder().timeout(Duration::from_secs(120)).build()?;
        let base = format!("{}/v1/{}/server", c.url.trim_end_matches('/'), c.project);
        Ok(Self { http, base, key: key.trim().to_owned() })
    }

    fn post(&self, path: &str) -> reqwest::blocking::RequestBuilder {
        self.http.post(format!("{}/{path}", self.base))
    }

    fn get(&self, path: &str) -> Result<Value> {
        self.send(self.http.get(format!("{}/{path}", self.base)))
    }

    fn send(&self, request: reqwest::blocking::RequestBuilder) -> Result<Value> {
        let reply = request.bearer_auth(&self.key).send()?;
        let status = reply.status();
        let body: Value = serde_json::from_str(&reply.text()?).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        let message = body["error"]["message"].as_str().unwrap_or("unexpected reply");
        Err(format!("the server answered: {message} ({status})").into())
    }

    fn versions(&self) -> Result<Vec<Value>> {
        Ok(self.get("scripts")?["versions"].as_array().cloned().unwrap_or_default())
    }

    fn activate(&self, version: Value) -> Result<()> {
        let request = self.http.put(format!("{}/scripts/active", self.base));
        self.send(request.json(&json!({ "version": version }))).map(|_| ())
    }

    fn last_log(&self) -> Result<u64> {
        let v = self.get("scripts/logs")?;
        Ok(v["entries"].as_array().and_then(|e| e.last()?["seq"].as_u64()).unwrap_or(0))
    }

    fn logs(&self, mut after: u64, follow: bool) -> Result<()> {
        let mut out = std::io::stdout();
        loop {
            let v = self.get(&format!("scripts/logs?after={after}"))?;
            for e in v["entries"].as_array().into_iter().flatten() {
                after = e["seq"].as_u64().unwrap_or(after);
                let text = |k: &str| e[k].as_str().unwrap_or_default().to_owned();
                let time = local_time(&e["at"], "%H:%M:%S");
                // Control characters in a message could rewrite what the terminal shows.
                let message: String = text("message")
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
                    .collect();
                // Fails when piped into something like `head` that has seen enough.
                if writeln!(out, "{time} {:<5} {} {message}", text("level"), text("source"))
                    .is_err()
                {
                    return Ok(());
                }
            }
            if !follow {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_back_one_version() {
        let list = |active: i64| -> Vec<Value> {
            [3, 2, 1].map(|v| json!({ "version": v, "active": v == active })).to_vec()
        };
        assert_eq!(previous(&list(3)).unwrap(), 2);
        assert!(previous(&list(1)).is_err());
        assert!(previous(&list(9)).is_err());
    }
}
