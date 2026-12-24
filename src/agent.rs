//! Runs on the Linux machine: accepts one authenticated controller and replays its input.

use anyhow::{Result, bail};
use std::collections::BTreeSet;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::keymap::{BTN_LEFT, BUTTON_COUNT, MAX_KEY};
use crate::proto::{Msg, VERSION};
use crate::secure::{self, HANDSHAKE_TIMEOUT, Key};

/// The controller pings every 250 ms, so this much silence means the network has stalled.
/// Held keys are released to stop Linux auto-repeating them.
const STALL: Duration = Duration::from_millis(1000);
const DEAD: Duration = Duration::from_secs(6);
const MAX_PENDING: usize = 8;

/// Where decoded input goes: the kernel in production, a recorder in tests.
pub trait Sink: Send {
    fn emit(&mut self, msg: &Msg) -> Result<()>;
}

/// Prints events instead of injecting them.
pub struct PrintSink;

impl Sink for PrintSink {
    fn emit(&mut self, msg: &Msg) -> Result<()> {
        println!("{msg:?}");
        Ok(())
    }
}

/// Tracks what is held down so it can always be released.
struct Held {
    sink: Box<dyn Sink>,
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u16>,
}

impl Held {
    fn apply(&mut self, msg: &Msg) -> Result<()> {
        let (set, code, down) = match *msg {
            Msg::Key { code, down } => {
                if !(1..=MAX_KEY).contains(&code) {
                    bail!("key code {code} out of range");
                }
                (&mut self.keys, code, down)
            }
            Msg::Button { code, down } => {
                if !(BTN_LEFT..BTN_LEFT + BUTTON_COUNT).contains(&code) {
                    bail!("button code {code} out of range");
                }
                (&mut self.buttons, code, down)
            }
            Msg::MouseAbs { .. } | Msg::Scroll { .. } => return self.sink.emit(msg),
            Msg::ReleaseAll => return self.release_all(),
            Msg::Hello { .. } | Msg::Ping(_) | Msg::Pong(_) => return Ok(()),
        };
        let changed = if down { set.insert(code) } else { set.remove(&code) };
        if changed { self.sink.emit(msg) } else { Ok(()) }
    }

    fn release_all(&mut self) -> Result<()> {
        for code in std::mem::take(&mut self.keys) {
            self.sink.emit(&Msg::Key { code, down: false })?;
        }
        for code in std::mem::take(&mut self.buttons) {
            self.sink.emit(&Msg::Button { code, down: false })?;
        }
        Ok(())
    }
}

struct Hub {
    held: Held,
    session: u64,
    stream: Option<TcpStream>,
}

pub type ScreenSize = Arc<dyn Fn() -> (u16, u16) + Send + Sync>;

pub fn serve(listener: TcpListener, key: Key, sink: Box<dyn Sink>, screen: ScreenSize) -> Result<()> {
    let held = Held { sink, keys: BTreeSet::new(), buttons: BTreeSet::new() };
    let hub = Arc::new(Mutex::new(Hub { held, session: 0, stream: None }));
    let pending = Arc::new(AtomicUsize::new(0));
    let ids = Arc::new(AtomicU64::new(1));
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                eprintln!("accept failed: {e}");
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        if pending.fetch_add(1, Ordering::SeqCst) >= MAX_PENDING {
            pending.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let (hub, pending, ids, screen) = (hub.clone(), pending.clone(), ids.clone(), screen.clone());
        std::thread::spawn(move || {
            let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_else(|_| "unknown".into());
            let opened = open(stream, &key);
            pending.fetch_sub(1, Ordering::SeqCst);
            match opened {
                Err(e) => eprintln!("{peer}: rejected: {e:#}"),
                Ok((w, r)) => {
                    let id = ids.fetch_add(1, Ordering::SeqCst);
                    eprintln!("{peer}: controller connected");
                    let end = session(&hub, id, w, r, screen());
                    let mut hub = hub.lock().unwrap();
                    if hub.session == id {
                        hub.session = 0;
                        hub.stream = None;
                        if let Err(e) = hub.held.release_all() {
                            eprintln!("releasing keys failed: {e:#}");
                        }
                    }
                    eprintln!("{peer}: controller disconnected: {:#}", end.unwrap_err());
                }
            }
        });
    }
    Ok(())
}

/// Authenticates a connection. The controller must also send a valid encrypted `Hello`, which a
/// replayed handshake cannot produce, before it may replace the current session.
fn open(stream: TcpStream, key: &Key) -> Result<(secure::SecureWriter, secure::SecureReader)> {
    let (w, mut r) = secure::accept(stream, key)?;
    let start = Instant::now();
    while start.elapsed() < HANDSHAKE_TIMEOUT {
        if let Some(msgs) = r.poll()? {
            return match msgs.first() {
                Some(Msg::Hello { version: VERSION, .. }) => Ok((w, r)),
                Some(Msg::Hello { version, .. }) => bail!("controller speaks protocol {version}, expected {VERSION}"),
                _ => bail!("controller did not say hello"),
            };
        }
    }
    bail!("timed out waiting for hello")
}

/// Runs until the connection ends; always returns the reason as an error.
fn session(
    hub: &Mutex<Hub>,
    id: u64,
    mut w: secure::SecureWriter,
    mut r: secure::SecureReader,
    (width, height): (u16, u16),
) -> Result<std::convert::Infallible> {
    {
        let mut hub = hub.lock().unwrap();
        if let Some(old) = hub.stream.replace(w.stream().try_clone()?) {
            let _ = old.shutdown(Shutdown::Both);
        }
        hub.session = id;
        hub.held.release_all()?;
    }
    w.send(&[Msg::Hello { version: VERSION, width, height }])?;
    r.set_timeout(Duration::from_millis(200))?;
    let mut last = Instant::now();
    let mut stalled = false;
    loop {
        match r.poll()? {
            Some(msgs) => {
                last = Instant::now();
                stalled = false;
                let mut pongs = Vec::new();
                let mut hub = hub.lock().unwrap();
                if hub.session != id {
                    bail!("replaced by a newer connection");
                }
                for m in &msgs {
                    if let Msg::Ping(t) = m {
                        pongs.push(Msg::Pong(*t));
                    }
                    hub.held.apply(m)?;
                }
                drop(hub);
                if !pongs.is_empty() {
                    w.send(&pongs)?;
                }
            }
            None if last.elapsed() > DEAD => bail!("no data for {} seconds", DEAD.as_secs()),
            None if last.elapsed() > STALL && !stalled => {
                stalled = true;
                let mut hub = hub.lock().unwrap();
                if hub.session == id {
                    hub.held.release_all()?;
                }
            }
            None => {}
        }
    }
}
