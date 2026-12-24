//! Shares copied text and images between the two machines.
//!
//! The Linux side serves its clipboard and the Mac side sends or fetches when input changes
//! machines. This uses its own port and process instead of the input connection. A large image must
//! not hold up pointer motion, and the clipboard belongs to the desktop session, which the
//! locked-down input agent cannot reach.

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::link::connect;
use crate::secure::{self, Key, SecureReader, SecureWriter};

pub const MAX_SIZE: usize = 32 << 20;
/// Opens every request, so a connection meant for the input agent is never taken for one.
const MAGIC: &[u8] = b"edgehop clipboard 2\n";
const CHUNK: usize = 32 << 10;
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PENDING: usize = 4;

// Requests.
const PUT: u8 = b'P';
const GET: u8 = b'G';
const PEEK: u8 = b'H';
// Replies.
const DONE: u8 = b'D';
const EMPTY: u8 = b'E';
const SAME: u8 = b'S';
const NEW: u8 = b'N';

/// Identifies clipboard contents, to tell whether they changed.
pub type Hash = [u8; 32];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Png(Vec<u8>),
}

impl Content {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Content::Text(t) => t.as_bytes(),
            Content::Png(p) => p,
        }
    }

    pub fn hash(&self) -> Hash {
        Sha256::digest(self.bytes()).into()
    }

    /// For logs, which must not show what was copied.
    pub fn describe(&self) -> String {
        let kind = if matches!(self, Content::Text(_)) { "text" } else { "image" };
        format!("{kind}, {} bytes", self.bytes().len())
    }

    fn header(&self) -> [u8; 5] {
        let [a, b, c, d] = (self.bytes().len() as u32).to_be_bytes();
        [matches!(self, Content::Png(_)) as u8, a, b, c, d]
    }
}

/// Whether to share the image when a program offers both. Browsers add the address of a copied
/// image as text, while office programs add a picture of copied text.
pub fn prefer_image(text: &str) -> bool {
    let text = text.trim();
    text.is_empty()
        || !text.contains(char::is_whitespace)
            && ["http://", "https://", "file://", "data:"].iter().any(|p| text.starts_with(p))
}

/// A clipboard on this machine.
pub trait Board: Send {
    /// `None` means there is nothing that can be shared.
    fn get(&self) -> Result<Option<Content>>;
    fn set(&self, content: &Content) -> Result<()>;
}

pub enum Fetched {
    Empty,
    Same,
    New(Content),
}

/// Sends contents and returns once they are on the other clipboard.
pub fn put(addr: &str, key: &Key, content: &Content) -> Result<()> {
    ensure!(content.bytes().len() <= MAX_SIZE, "larger than {} MB", MAX_SIZE >> 20);
    let (mut w, mut r) = secure::connect(connect(addr)?, key)?;
    w.send_bytes(&[MAGIC, &[PUT], &content.header()].concat())?;
    send_body(&mut w, content)?;
    let reply = next_frame(&mut r, deadline()).context("contents were not accepted")?;
    ensure!(reply == [DONE], "unexpected reply");
    Ok(())
}

/// Fetches the other clipboard unless it still holds the contents with hash `known`.
pub fn fetch(addr: &str, key: &Key, known: &Hash) -> Result<Fetched> {
    let (mut w, mut r) = secure::connect(connect(addr)?, key)?;
    w.send_bytes(&[MAGIC, &[GET], known].concat())?;
    let end = deadline();
    let reply = next_frame(&mut r, end).context("the clipboard could not be read")?;
    match reply.split_first() {
        Some((&EMPTY, [])) => Ok(Fetched::Empty),
        Some((&SAME, [])) => Ok(Fetched::Same),
        Some((&NEW, header)) => Ok(Fetched::New(receive_body(&mut r, header, end)?)),
        _ => bail!("unexpected reply"),
    }
}

/// Returns the hash of the other clipboard, or `None` if it has nothing to share.
pub fn peek(addr: &str, key: &Key) -> Result<Option<Hash>> {
    let (mut w, mut r) = secure::connect(connect(addr)?, key)?;
    w.send_bytes(&[MAGIC, &[PEEK]].concat())?;
    let reply = next_frame(&mut r, deadline()).context("the clipboard could not be read")?;
    match reply.split_first() {
        Some((&EMPTY, [])) => Ok(None),
        Some((&SAME, hash)) => Ok(Some(hash.try_into()?)),
        _ => bail!("unexpected reply"),
    }
}

/// Answers requests until the process exits.
pub fn serve(listener: TcpListener, key: Key, board: Box<dyn Board>) -> Result<()> {
    let board = Arc::new(Mutex::new(board));
    let pending = Arc::new(AtomicUsize::new(0));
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
        let (board, pending) = (board.clone(), pending.clone());
        std::thread::spawn(move || {
            let result = secure::accept(stream, &key).and_then(|(w, r)| answer(&board, w, r));
            pending.fetch_sub(1, Ordering::SeqCst);
            match result {
                Ok(Some(done)) => eprintln!("{done}"),
                Ok(None) => {}
                Err(e) => eprintln!("clipboard request failed: {e:#}"),
            }
        });
    }
    Ok(())
}

/// Handles one request. Returns what to log if contents were transferred.
fn answer(board: &Mutex<Box<dyn Board>>, mut w: SecureWriter, mut r: SecureReader) -> Result<Option<String>> {
    let end = deadline();
    let request = next_frame(&mut r, end)?;
    let (&op, args) =
        request.strip_prefix(MAGIC).and_then(|r| r.split_first()).context("not a clipboard request of this version")?;
    if op == PUT {
        let content = receive_body(&mut r, args, end)?;
        board.lock().unwrap().set(&content)?;
        w.send_bytes(&[DONE])?;
        return Ok(Some(format!("clipboard set: {}", content.describe())));
    }
    ensure!(op == GET || op == PEEK, "unknown request");
    let content = board.lock().unwrap().get()?;
    let Some(content) = content.filter(|c| c.bytes().len() <= MAX_SIZE) else {
        w.send_bytes(&[EMPTY])?;
        return Ok(None);
    };
    let hash = content.hash();
    if op == PEEK {
        w.send_bytes(&[&[SAME], &hash[..]].concat())?;
        return Ok(None);
    }
    if args == hash {
        w.send_bytes(&[SAME])?;
        return Ok(None);
    }
    w.send_bytes(&[&[NEW], &content.header()[..]].concat())?;
    send_body(&mut w, &content)?;
    Ok(Some(format!("clipboard fetched: {}", content.describe())))
}

fn deadline() -> Instant {
    Instant::now() + TRANSFER_TIMEOUT
}

fn send_body(w: &mut SecureWriter, content: &Content) -> Result<()> {
    content.bytes().chunks(CHUNK).try_for_each(|c| w.send_bytes(c))
}

fn receive_body(r: &mut SecureReader, header: &[u8], deadline: Instant) -> Result<Content> {
    let &[kind @ 0..=1, a, b, c, d] = header else { bail!("invalid header") };
    let size = u32::from_be_bytes([a, b, c, d]) as usize;
    ensure!(size <= MAX_SIZE, "contents too large");
    let mut data = Vec::with_capacity(size);
    while data.len() < size {
        data.extend(next_frame(r, deadline)?);
    }
    ensure!(data.len() == size, "wrong length");
    Ok(if kind == 1 {
        Content::Png(data)
    } else {
        Content::Text(String::from_utf8(data).context("text is not UTF-8")?)
    })
}

fn next_frame(r: &mut SecureReader, deadline: Instant) -> Result<Vec<u8>> {
    r.set_timeout(Duration::from_millis(500))?;
    while Instant::now() < deadline {
        if let Some(frame) = r.poll_bytes()? {
            return Ok(frame);
        }
    }
    bail!("timed out")
}

#[cfg(test)]
mod tests {
    use super::prefer_image;

    #[test]
    fn image_wins_only_over_its_own_address() {
        assert!(prefer_image("https://example.com/a.png"));
        assert!(prefer_image(" "));
        assert!(!prefer_image("A1\tB1"));
        assert!(!prefer_image("https://example.com is a site"));
    }
}
