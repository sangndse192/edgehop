use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use edgehop::proto::{ABS_MAX, Msg};
use edgehop::{agent, config, link, secure};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create the shared key
    Keygen {
        #[arg(long)]
        key: Option<PathBuf>,
    },
    /// Linux: receive input and replay it on this machine
    Agent {
        #[arg(long)]
        key: Option<PathBuf>,
        #[arg(long, default_value_t = format!("0.0.0.0:{}", config::DEFAULT_PORT))]
        listen: String,
        /// Print events, including typed keys, instead of injecting them
        #[arg(long)]
        dry_run: bool,
    },
    /// macOS: share this keyboard and mouse
    Control {
        #[arg(long)]
        key: Option<PathBuf>,
        #[arg(long)]
        config: Option<PathBuf>,
        /// Stop after this many seconds
        #[arg(long)]
        exit_after: Option<u64>,
    },
    /// Linux: share the clipboard; runs inside the desktop session
    Clipboard {
        #[arg(long)]
        key: Option<PathBuf>,
        #[arg(long, default_value_t = format!("0.0.0.0:{}", config::DEFAULT_PORT + 1))]
        listen: String,
    },
    /// Check the link: move the remote pointer in a circle and measure latency
    Check {
        #[arg(long)]
        key: Option<PathBuf>,
        /// Agent address, host:port
        agent: String,
        #[arg(long, default_value_t = 8)]
        seconds: u32,
    },
}

fn key_path(arg: Option<PathBuf>) -> Result<PathBuf> {
    arg.map_or_else(|| Ok(config::dir()?.join("key")), Ok)
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Keygen { key } => {
            let path = key_path(key)?;
            secure::write_key(&path, &secure::generate_key()?)?;
            println!("wrote {}", path.display());
            Ok(())
        }
        Cmd::Agent { key, listen, dry_run } => run_agent(secure::read_key(&key_path(key)?)?, &listen, dry_run),
        Cmd::Clipboard { key, listen } => run_clipboard(secure::read_key(&key_path(key)?)?, &listen),
        Cmd::Control { key, config, exit_after } => {
            let key = secure::read_key(&key_path(key)?)?;
            let path = config.map_or_else(|| Ok::<_, anyhow::Error>(config::dir()?.join("config.toml")), Ok)?;
            run_control(key, config::load(&path)?, exit_after)
        }
        Cmd::Check { key, agent, seconds } => check(&secure::read_key(&key_path(key)?)?, &agent, seconds),
    }
}

fn run_agent(key: secure::Key, listen: &str, dry_run: bool) -> Result<()> {
    #[cfg(target_os = "linux")]
    let screen: agent::ScreenSize = Arc::new(edgehop::inject_linux::screen_size);
    #[cfg(not(target_os = "linux"))]
    let screen: agent::ScreenSize = Arc::new(|| (1920, 1080));

    let sink: Box<dyn agent::Sink> = if dry_run {
        Box::new(agent::PrintSink)
    } else {
        #[cfg(target_os = "linux")]
        {
            Box::new(edgehop::inject_linux::UinputSink::new()?)
        }
        #[cfg(not(target_os = "linux"))]
        anyhow::bail!("injecting input works only on Linux; use --dry-run here")
    };
    agent::serve(bind(listen)?, key, sink, screen)
}

#[cfg(target_os = "linux")]
fn run_clipboard(key: secure::Key, listen: &str) -> Result<()> {
    edgehop::clipboard::serve(bind(listen)?, key, Box::new(edgehop::clipboard_linux::Desktop), config::inbox()?)
}

#[cfg(not(target_os = "linux"))]
fn run_clipboard(_: secure::Key, _: &str) -> Result<()> {
    anyhow::bail!("the clipboard service runs only on Linux; on the Mac, control shares the clipboard")
}

fn bind(listen: &str) -> Result<TcpListener> {
    let listener = TcpListener::bind(listen).with_context(|| format!("listening on {listen}"))?;
    eprintln!("listening on {listen}");
    Ok(listener)
}

#[cfg(target_os = "macos")]
fn run_control(key: secure::Key, cfg: config::Config, exit_after: Option<u64>) -> Result<()> {
    if let Some(s) = exit_after {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(s));
            eprintln!("time limit reached");
            std::process::exit(0);
        });
    }
    // Two controllers would keep taking the agent away from each other.
    let _lock = edgehop::instance::lock(&config::dir()?.join("control.lock"))?;
    edgehop::capture_macos::wait_for_permission();
    eprintln!("push the pointer against the {:?} edge, or press Ctrl+Option+Cmd+Space, to switch", cfg.side);
    let link = link::Link::start(cfg.agent.clone(), key);
    let clipboard = if cfg.clipboard {
        Some(edgehop::clipboard_macos::start(cfg.clipboard_addr()?, key, config::inbox()?))
    } else {
        None
    };
    edgehop::capture_macos::run(&cfg, link, clipboard)
}

#[cfg(not(target_os = "macos"))]
fn run_control(_: secure::Key, _: config::Config, _: Option<u64>) -> Result<()> {
    anyhow::bail!("control runs only on macOS")
}

/// Streams pointer motion the way a moving mouse does, without waiting for replies, so delays that
/// pile up behind a slow packet show in the result.
fn check(key: &secure::Key, addr: &str, seconds: u32) -> Result<()> {
    const HZ: u32 = 125;
    const LAP: u32 = 4 * HZ;
    let (mut w, mut r, width, height) = link::dial(addr, key)?;
    println!("authenticated; remote screen {width}x{height}; moving the pointer for {seconds} s");
    let total = seconds.max(1) * HZ;
    let start = Instant::now();
    let micros = move || start.elapsed().as_micros() as u64;
    let reader = std::thread::spawn(move || -> Result<Vec<u64>> {
        let mut delays = Vec::new();
        while delays.len() < total as usize {
            for m in r.poll()?.context("no reply from agent")? {
                if let Msg::Pong(sent) = m {
                    delays.push(micros().saturating_sub(sent));
                }
            }
        }
        Ok(delays)
    });
    for i in 0..total {
        std::thread::sleep((start + Duration::from_secs(1) * i / HZ).saturating_duration_since(Instant::now()));
        let a = i as f64 / LAP as f64 * std::f64::consts::TAU;
        let at = |v: f64| ((0.5 + v * 0.25) * ABS_MAX as f64) as u16;
        w.send(&[Msg::MouseAbs { x: at(a.cos()), y: at(a.sin()) }, Msg::Ping(micros())])?;
    }
    // A lone Shift tap exercises the keyboard without typing anything.
    w.send(&[Msg::Key { code: 42, down: true }, Msg::Key { code: 42, down: false }])?;
    let mut delays = reader.join().expect("reader thread panicked")?;
    // Consecutive slow replies are one visible hitch.
    let slow: Vec<bool> = delays.iter().map(|&d| d > 50_000).collect();
    let hitches = slow.iter().enumerate().filter(|&(i, &s)| s && (i == 0 || !slow[i - 1])).count();
    delays.sort();
    let ms = |q: f64| delays[((delays.len() - 1) as f64 * q) as usize] as f64 / 1000.0;
    println!(
        "round trip: median {:.1} ms, p95 {:.1} ms, p99 {:.1} ms, max {:.1} ms; hitches over 50 ms: {hitches}",
        ms(0.5),
        ms(0.95),
        ms(0.99),
        ms(1.0)
    );
    Ok(())
}
