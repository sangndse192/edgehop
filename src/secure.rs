//! Encrypted, mutually authenticated framing over TCP (Noise NNpsk0).
//!
//! Both ends prove they hold the shared key, and per-connection ephemeral keys mean a recorded
//! session cannot be replayed or decrypted later with the shared key alone.

use anyhow::{Context, Result, bail, ensure};
use snow::{Builder, HandshakeState, TransportState};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::proto::{Msg, decode_all, encode_all};

const PARAMS: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
const TAG_LEN: usize = 16;
const MAX_PLAINTEXT: usize = u16::MAX as usize - TAG_LEN;
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

pub type Key = [u8; 32];

pub fn generate_key() -> Result<Key> {
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|e| anyhow::anyhow!("system random source failed: {e}"))?;
    Ok(key)
}

/// Writes a new key readable only by its owner. Refuses to replace an existing key.
pub fn write_key(path: &Path, key: &Key) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating key {}", path.display()))?;
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    writeln!(f, "{hex}")?;
    Ok(())
}

pub fn read_key(path: &Path) -> Result<Key> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::metadata(path).with_context(|| format!("reading key {}", path.display()))?;
    if meta.permissions().mode() & 0o007 != 0 {
        bail!("key {} is accessible to other users; run: chmod 600 {0}", path.display());
    }
    parse_key(&fs::read_to_string(path)?).with_context(|| format!("invalid key {}", path.display()))
}

fn parse_key(text: &str) -> Result<Key> {
    let text = text.trim().as_bytes();
    if text.len() != 64 {
        bail!("expected 64 hexadecimal characters");
    }
    let mut key = [0u8; 32];
    for (out, pair) in key.iter_mut().zip(text.chunks(2)) {
        *out = u8::from_str_radix(std::str::from_utf8(pair)?, 16)?;
    }
    Ok(key)
}

fn write_frame(s: &mut TcpStream, body: &[u8]) -> Result<()> {
    let len = u16::try_from(body.len()).context("frame too large")?;
    let mut buf = Vec::with_capacity(2 + body.len());
    buf.extend(len.to_be_bytes());
    buf.extend(body);
    s.write_all(&buf)?;
    Ok(())
}

fn read_frame_blocking(s: &mut TcpStream) -> Result<Vec<u8>> {
    let mut len = [0u8; 2];
    s.read_exact(&mut len)?;
    let mut body = vec![0u8; u16::from_be_bytes(len) as usize];
    s.read_exact(&mut body)?;
    Ok(body)
}

pub struct SecureWriter {
    stream: TcpStream,
    noise: Arc<Mutex<TransportState>>,
}

pub struct SecureReader {
    stream: TcpStream,
    noise: Arc<Mutex<TransportState>>,
    buf: Vec<u8>,
}

fn configure(stream: &TcpStream) -> Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    Ok(())
}

fn finish(stream: TcpStream, hs: HandshakeState) -> Result<(SecureWriter, SecureReader)> {
    let noise = Arc::new(Mutex::new(hs.into_transport_mode()?));
    let reader = SecureReader { stream: stream.try_clone()?, noise: noise.clone(), buf: Vec::new() };
    Ok((SecureWriter { stream, noise }, reader))
}

pub fn connect(mut stream: TcpStream, key: &Key) -> Result<(SecureWriter, SecureReader)> {
    configure(&stream)?;
    let mut hs = Builder::new(PARAMS.parse()?).psk(0, key)?.build_initiator()?;
    let mut buf = [0u8; 1024];
    let n = hs.write_message(&[], &mut buf)?;
    write_frame(&mut stream, &buf[..n])?;
    let reply = read_frame_blocking(&mut stream).context("handshake refused (do the keys match?)")?;
    hs.read_message(&reply, &mut buf).context("agent failed authentication")?;
    finish(stream, hs)
}

pub fn accept(mut stream: TcpStream, key: &Key) -> Result<(SecureWriter, SecureReader)> {
    configure(&stream)?;
    let mut hs = Builder::new(PARAMS.parse()?).psk(0, key)?.build_responder()?;
    let mut buf = [0u8; 1024];
    let first = read_frame_blocking(&mut stream)?;
    if first.len() > buf.len() {
        bail!("oversized handshake");
    }
    hs.read_message(&first, &mut buf).context("controller failed authentication")?;
    let n = hs.write_message(&[], &mut buf)?;
    write_frame(&mut stream, &buf[..n])?;
    finish(stream, hs)
}

impl SecureWriter {
    /// Sends one frame of raw bytes.
    pub fn send_bytes(&mut self, plain: &[u8]) -> Result<()> {
        ensure!(plain.len() <= MAX_PLAINTEXT, "frame too large");
        let mut out = vec![0u8; plain.len() + TAG_LEN];
        let n = self.noise.lock().unwrap().write_message(plain, &mut out)?;
        write_frame(&mut self.stream, &out[..n])
    }

    pub fn send(&mut self, msgs: &[Msg]) -> Result<()> {
        let plain = encode_all(msgs);
        // A frame must hold whole messages, so an oversized batch is split by message count.
        if plain.len() > MAX_PLAINTEXT {
            let (a, b) = msgs.split_at(msgs.len() / 2);
            self.send(a)?;
            return self.send(b);
        }
        self.send_bytes(&plain)
    }

    pub fn stream(&self) -> &TcpStream {
        &self.stream
    }
}

impl SecureReader {
    pub fn set_timeout(&self, t: Duration) -> Result<()> {
        Ok(self.stream.set_read_timeout(Some(t))?)
    }

    /// Returns the next frame's messages, or `None` if the read timeout passed first.
    pub fn poll(&mut self) -> Result<Option<Vec<Msg>>> {
        self.poll_bytes()?.map(|plain| decode_all(&plain)).transpose()
    }

    /// Returns the next frame, or `None` if the read timeout passed first. Bytes of a partly
    /// received frame are kept, so a timeout never desynchronises the stream.
    pub fn poll_bytes(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            if let Some(len) = self.buf.first_chunk::<2>() {
                let end = 2 + u16::from_be_bytes(*len) as usize;
                if self.buf.len() >= end {
                    let mut plain = vec![0u8; end];
                    let n = self.noise.lock().unwrap().read_message(&self.buf[2..end], &mut plain)?;
                    self.buf.drain(..end);
                    plain.truncate(n);
                    return Ok(Some(plain));
                }
            }
            let mut chunk = [0u8; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => bail!("connection closed"),
                Ok(n) => self.buf.extend(&chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(None),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_file_round_trip_and_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("edgehop-key-{}", std::process::id()));
        let path = dir.join("key");
        let key = generate_key().unwrap();
        write_key(&path, &key).unwrap();
        assert_eq!(read_key(&path).unwrap(), key);
        assert!(write_key(&path, &key).is_err(), "must not overwrite an existing key");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_key(&path).is_err(), "must refuse a world-readable key");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_bad_keys() {
        assert!(parse_key("abcd").is_err());
        assert!(parse_key(&"zz".repeat(32)).is_err());
    }
}
