use std::env;
use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

use api::{load_config_file, serve_listener};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("rustgraph: {err}");
            ExitCode::from(1)
        }
    }
}

const USAGE: &str = "usage: rustgraph serve --config <file> --db <file>
       rustgraph hash-token   (reads the token on stdin, prints its blake3 hex for auth.token_blake3_hex)";

fn run() -> Result<(), String> {
    if env::args().nth(1).as_deref() == Some("hash-token") {
        return hash_token();
    }
    let args = parse_args()?;
    let config = load_config_file(&args.config).map_err(|err| err.to_string())?;
    let bind = config.bind.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(4)
        .enable_all()
        .build()
        .map_err(|err| err.to_string())?;
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(&bind)
            .await
            .map_err(|err| err.to_string())?;
        serve_listener(config, &args.db, listener, shutdown_signal())
        .await
        .map_err(|err| err.to_string())
    })
}

/// Read the token from stdin (not argv, so it stays out of shell history) and print
/// the blake3 hex digest. Surrounding whitespace and newlines are ignored.
fn hash_token() -> Result<(), String> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|err| err.to_string())?;
    let token = input.trim();
    if token.is_empty() {
        return Err("hash-token: no token on stdin".into());
    }
    println!("{}", blake3::hash(token.as_bytes()).to_hex());
    Ok(())
}

/// Ctrl-C, or SIGTERM from systemd, so shutdown checkpoints the WAL and closes the pool.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(term) => term,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

struct Args {
    config: PathBuf,
    db: PathBuf,
}

fn parse_args() -> Result<Args, String> {
    let mut args = env::args().skip(1);
    let command = args.next().ok_or(USAGE)?;
    if command != "serve" {
        return Err(USAGE.into());
    }
    let mut config = PathBuf::from("config/default.toml");
    let mut db = PathBuf::from("rustgraph.sqlite");
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--config" => {
                config = PathBuf::from(args.next().ok_or("missing value for --config")?);
            }
            "--db" => {
                db = PathBuf::from(args.next().ok_or("missing value for --db")?);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(Args { config, db })
}
