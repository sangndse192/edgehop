//! Controller side of the connection: reconnects forever and forwards queued messages.

use anyhow::{Context, Result, bail};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use crate::controller::LinkInfo;
use crate::proto::{Msg, VERSION, coalesce};
use crate::secure::{self, HANDSHAKE_TIMEOUT, Key, SecureReader, SecureWriter};

const PING_EVERY: Duration = Duration::from_millis(250);
/// Without a reply for this long the link counts as lost and the Mac takes its input back.
const LOST_AFTER: Duration = Duration::from_secs(3);

pub fn connect(addr: &str) -> Result<TcpStream> {
    let target = addr.to_socket_addrs().with_context(|| format!("resolving {addr}"))?.next().context("no address")?;
    TcpStream::connect_timeout(&target, Duration::from_secs(5)).with_context(|| format!("connecting to {addr}"))
}

/// Connects, authenticates and exchanges hellos. Returns the agent's screen size.
pub fn dial(addr: &str, key: &Key) -> Result<(SecureWriter, SecureReader, u16, u16)> {
    let (mut w, mut r) = secure::connect(connect(addr)?, key)?;
    w.send(&[Msg::Hello { version: VERSION, width: 0, height: 0 }])?;
    let start = Instant::now();
    while start.elapsed() < HANDSHAKE_TIMEOUT {
        if let Some(msgs) = r.poll()? {
            return match msgs.first() {
                Some(&Msg::Hello { version: VERSION, width, height }) if width > 0 && height > 0 => {
                    Ok((w, r, width, height))
                }
                other => bail!("unexpected reply from agent: {other:?}"),
            };
        }
    }
    bail!("agent did not reply")
}

#[derive(Default)]
struct Shared {
    session: AtomicU64,
    /// Width in the high half, height in the low half.
    screen: AtomicU64,
}

pub struct Link {
    tx: Sender<Msg>,
    shared: Arc<Shared>,
}

impl Link {
    pub fn start(addr: String, key: Key) -> Link {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        std::thread::spawn(move || {
            let mut session = 0;
            let mut last_error = String::new();
            loop {
                session += 1;
                let e = run(&addr, &key, &rx, &s, session).unwrap_err();
                s.session.store(0, Ordering::SeqCst);
                let text = format!("{e:#}");
                if text != last_error {
                    eprintln!("link down: {text}; retrying");
                    last_error = text;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
        Link { tx, shared }
    }

    pub fn info(&self) -> LinkInfo {
        let screen = self.shared.screen.load(Ordering::SeqCst);
        LinkInfo {
            session: self.shared.session.load(Ordering::SeqCst),
            width: (screen >> 16) as u16,
            height: screen as u16,
        }
    }

    /// Queues messages without blocking.
    pub fn send(&self, msgs: Vec<Msg>) {
        for m in msgs {
            let _ = self.tx.send(m);
        }
    }
}

fn run(addr: &str, key: &Key, rx: &Receiver<Msg>, shared: &Shared, session: u64) -> Result<std::convert::Infallible> {
    let (mut w, mut r, width, height) = dial(addr, key)?;
    while rx.try_recv().is_ok() {} // Input queued for a previous connection is stale.
    shared.screen.store(((width as u64) << 16) | height as u64, Ordering::SeqCst);
    shared.session.store(session, Ordering::SeqCst);
    eprintln!("connected to {addr}, remote screen {width}x{height}");

    let epoch = Instant::now();
    let heard = Arc::new(AtomicU64::new(0));
    r.set_timeout(Duration::from_millis(500))?;
    let stream = w.stream().try_clone()?;
    let reader = {
        let heard = heard.clone();
        std::thread::spawn(move || {
            while let Ok(msgs) = r.poll() {
                if msgs.is_some() {
                    heard.store(epoch.elapsed().as_millis() as u64, Ordering::SeqCst);
                }
            }
            heard.store(u64::MAX, Ordering::SeqCst); // Closed.
        })
    };
    let result = pump(&mut w, rx, &heard, epoch);
    shared.session.store(0, Ordering::SeqCst);
    let _ = stream.shutdown(Shutdown::Both);
    let _ = reader.join();
    result
}

fn pump(
    w: &mut SecureWriter,
    rx: &Receiver<Msg>,
    heard: &AtomicU64,
    epoch: Instant,
) -> Result<std::convert::Infallible> {
    w.stream().set_write_timeout(Some(LOST_AFTER))?;
    let mut next_ping = Instant::now();
    loop {
        let mut batch = Vec::new();
        match rx.recv_timeout(next_ping.saturating_duration_since(Instant::now())) {
            Ok(m) => {
                batch.push(m);
                batch.extend(rx.try_iter());
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => bail!("controller stopped"),
        }
        let now = epoch.elapsed().as_millis() as u64;
        match heard.load(Ordering::SeqCst) {
            u64::MAX => bail!("agent closed the connection"),
            t if now.saturating_sub(t) > LOST_AFTER.as_millis() as u64 => bail!("agent stopped responding"),
            _ => {}
        }
        if Instant::now() >= next_ping {
            batch.push(Msg::Ping(now));
            next_ping = Instant::now() + PING_EVERY;
        }
        if !batch.is_empty() {
            w.send(&coalesce(batch))?;
        }
    }
}
