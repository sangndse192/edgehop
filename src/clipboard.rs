//! Shares copied text, images and files between the two machines.
//!
//! The Linux side serves its clipboard and the Mac side sends or fetches when input changes
//! machines. This uses its own port and process instead of the input connection. Large contents
//! must not hold up pointer motion, and the clipboard belongs to the desktop session, which the
//! locked-down input agent cannot reach.

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::io::{self, BufWriter, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::files::{self, Listing};
use crate::link::connect;
use crate::secure::{self, Key, SecureReader, SecureWriter};

/// Limit for text and images, which are held in memory.
pub const MAX_SIZE: usize = 32 << 20;
/// Opens every request, so a connection meant for the input agent is never taken for one.
const MAGIC: &[u8] = b"edgehop clipboard 3\n";
const CHUNK: usize = 32 << 10;
/// How long the other side may stay silent.
const SILENCE: Duration = Duration::from_secs(30);
const MAX_PENDING: usize = 4;

// Requests.
const PUT: u8 = b'P';
const GET: u8 = b'G';
const PEEK: u8 = b'H';
// Replies.
const FAILED: u8 = b'F';
const EMPTY: u8 = b'E';
const SAME: u8 = b'S';
const NEW: u8 = b'N';

/// Identifies clipboard contents, to tell whether they changed.
pub type Hash = [u8; 32];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Png(Vec<u8>),
    /// Files and folders on this machine.
    Files(Vec<PathBuf>),
}

/// Contents that were read and checked, ready to be sent.
pub struct Outgoing<'a> {
    pub hash: Hash,
    body: Body<'a>,
}

enum Body<'a> {
    Text(&'a [u8]),
    Png(&'a [u8]),
    Files(Listing, usize),
}

impl Content {
    /// Fails if the contents are too large or a file cannot be read.
    pub fn prepare(&self) -> Result<Outgoing<'_>> {
        let body = match self {
            Content::Text(t) => Body::Text(t.as_bytes()),
            Content::Png(p) => Body::Png(p),
            Content::Files(paths) => Body::Files(Listing::scan(paths)?, paths.len()),
        };
        let hash = match &body {
            Body::Text(b) | Body::Png(b) => {
                ensure!(b.len() <= MAX_SIZE, "the copied contents are larger than {} MB", MAX_SIZE >> 20);
                Sha256::digest(b).into()
            }
            Body::Files(list, _) => list.fingerprint(),
        };
        Ok(Outgoing { hash, body })
    }
}

impl Outgoing<'_> {
    /// For logs, which must not show what was copied.
    pub fn describe(&self) -> String {
        match &self.body {
            Body::Text(b) => format!("text, {} bytes", b.len()),
            Body::Png(b) => format!("image, {} bytes", b.len()),
            Body::Files(list, n) => format!("{n} files or folders, {} bytes", list.total),
        }
    }

    fn header(&self) -> [u8; 5] {
        let (kind, size) = match &self.body {
            Body::Text(b) => (0, b.len()),
            Body::Png(b) => (1, b.len()),
            Body::Files(..) => (2, 0), // Ends with an empty frame instead.
        };
        let [a, b, c, d] = (size as u32).to_be_bytes();
        [kind, a, b, c, d]
    }

    fn send(&self, w: &mut SecureWriter) -> Result<()> {
        // A busy wireless network can block for longer than the handshake may take.
        w.stream().set_write_timeout(Some(SILENCE))?;
        match &self.body {
            Body::Text(b) | Body::Png(b) => b.chunks(CHUNK).try_for_each(|c| w.send_bytes(c)),
            Body::Files(list, _) => {
                list.pack(BufWriter::with_capacity(CHUNK, FrameWriter(w)))?;
                w.send_bytes(&[])
            }
        }
    }
}

struct FrameWriter<'a>(&'a mut SecureWriter);

impl Write for FrameWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min(CHUNK);
        if n > 0 {
            self.0.send_bytes(&buf[..n]).map_err(io::Error::other)?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Reads frames up to and including an empty one.
struct FrameReader<'a> {
    r: &'a mut SecureReader,
    frame: Vec<u8>,
    used: usize,
    ended: bool,
}

impl Read for FrameReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.used == self.frame.len() && !self.ended {
            self.frame = next_frame(self.r).map_err(io::Error::other)?;
            self.used = 0;
            self.ended = self.frame.is_empty();
        }
        let n = buf.len().min(self.frame.len() - self.used);
        buf[..n].copy_from_slice(&self.frame[self.used..self.used + n]);
        self.used += n;
        Ok(n)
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
    New(Content, Hash),
}

/// Sends contents and returns the hash the other clipboard has once they are on it.
pub fn put(addr: &str, key: &Key, content: &Outgoing) -> Result<Hash> {
    let (mut w, mut r) = secure::connect(connect(addr)?, key)?;
    w.send_bytes(&[MAGIC, &[PUT], &content.header()].concat())?;
    let sent = content.send(&mut w);
    // If the other side gave up midway, its reply says why.
    let (status, hash) = match reply(&mut r) {
        Err(e) if sent.is_ok() || e.is::<Refused>() => return Err(e),
        Err(_) => return Err(sent.unwrap_err()),
        Ok(reply) => reply,
    };
    ensure!(status == SAME, "unexpected reply");
    Ok(hash.as_slice().try_into()?)
}

/// The other side reported an error.
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "other machine: {}", self.0)
    }
}
impl std::error::Error for Refused {}

/// Returns the status and arguments of a reply.
fn reply(r: &mut SecureReader) -> Result<(u8, Vec<u8>)> {
    let mut frame = next_frame(r)?;
    ensure!(!frame.is_empty(), "unexpected reply");
    let args = frame.split_off(1);
    if frame[0] == FAILED {
        return Err(Refused(String::from_utf8_lossy(&args).into_owned()).into());
    }
    Ok((frame[0], args))
}

/// Fetches the other clipboard unless it still holds the contents with hash `known`. Files are
/// stored in `inbox`.
pub fn fetch(addr: &str, key: &Key, known: &Hash, inbox: &Path) -> Result<Fetched> {
    let (mut w, mut r) = secure::connect(connect(addr)?, key)?;
    w.send_bytes(&[MAGIC, &[GET], known].concat())?;
    match reply(&mut r)? {
        (EMPTY, _) => Ok(Fetched::Empty),
        (SAME, _) => Ok(Fetched::Same),
        (NEW, args) => {
            let (hash, header) = args.split_first_chunk().context("unexpected reply")?;
            Ok(Fetched::New(receive_body(&mut r, header, inbox)?, *hash))
        }
        _ => bail!("unexpected reply"),
    }
}

/// Returns the hash of the other clipboard, or `None` if it has nothing to share.
pub fn peek(addr: &str, key: &Key) -> Result<Option<Hash>> {
    let (mut w, mut r) = secure::connect(connect(addr)?, key)?;
    w.send_bytes(&[MAGIC, &[PEEK]].concat())?;
    match reply(&mut r)? {
        (EMPTY, _) => Ok(None),
        (SAME, hash) => Ok(Some(hash.as_slice().try_into()?)),
        _ => bail!("unexpected reply"),
    }
}

/// Answers requests until the process exits. Received files are stored in `inbox`.
pub fn serve(listener: TcpListener, key: Key, board: Box<dyn Board>, inbox: PathBuf) -> Result<()> {
    let board = Arc::new(Mutex::new(board));
    let inbox: Arc<Path> = inbox.into();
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
        let (board, pending, inbox) = (board.clone(), pending.clone(), inbox.clone());
        std::thread::spawn(move || {
            let result = secure::accept(stream, &key).and_then(|(mut w, mut r)| {
                let result = answer(&board, &mut w, &mut r, &inbox);
                if let Err(e) = &result {
                    // The other side may be gone, and it is the error itself that matters.
                    let _ = w.send_bytes(&[&[FAILED], format!("{e:#}").as_bytes()].concat());
                }
                result
            });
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
fn answer(
    board: &Mutex<Box<dyn Board>>,
    w: &mut SecureWriter,
    r: &mut SecureReader,
    inbox: &Path,
) -> Result<Option<String>> {
    let request = next_frame(r)?;
    let (&op, args) =
        request.strip_prefix(MAGIC).and_then(|r| r.split_first()).context("not a clipboard request of this version")?;
    if op == PUT {
        let content = receive_body(r, args, inbox)?;
        board.lock().unwrap().set(&content)?;
        let content = content.prepare()?;
        w.send_bytes(&[&[SAME], &content.hash[..]].concat())?;
        return Ok(Some(format!("clipboard set: {}", content.describe())));
    }
    ensure!(op == GET || op == PEEK, "unknown request");
    let content = board.lock().unwrap().get()?;
    let Some(content) = content else {
        w.send_bytes(&[EMPTY])?;
        return Ok(None);
    };
    let content = content.prepare()?;
    if op == PEEK || args == content.hash {
        w.send_bytes(&[&[SAME], &content.hash[..]].concat())?;
        return Ok(None);
    }
    w.send_bytes(&[&[NEW], &content.hash[..], &content.header()].concat())?;
    content.send(w)?;
    Ok(Some(format!("clipboard fetched: {}", content.describe())))
}

fn receive_body(r: &mut SecureReader, header: &[u8], inbox: &Path) -> Result<Content> {
    let &[kind @ 0..=2, a, b, c, d] = header else { bail!("invalid header") };
    if kind == 2 {
        let mut input = FrameReader { r, frame: vec![], used: 0, ended: false };
        let paths = files::unpack(&mut input, inbox)?;
        // The archive ends before the padding that may follow it.
        io::copy(&mut input, &mut io::sink())?;
        return Ok(Content::Files(paths));
    }
    let size = u32::from_be_bytes([a, b, c, d]) as usize;
    ensure!(size <= MAX_SIZE, "contents too large");
    let mut data = Vec::with_capacity(size);
    while data.len() < size {
        data.extend(next_frame(r)?);
    }
    ensure!(data.len() == size, "wrong length");
    Ok(if kind == 1 {
        Content::Png(data)
    } else {
        Content::Text(String::from_utf8(data).context("text is not UTF-8")?)
    })
}

fn next_frame(r: &mut SecureReader) -> Result<Vec<u8>> {
    let start = Instant::now();
    r.set_timeout(Duration::from_millis(500))?;
    while start.elapsed() < SILENCE {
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
