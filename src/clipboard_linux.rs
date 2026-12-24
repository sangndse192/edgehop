//! The desktop clipboard, reached through X11. GNOME gives Wayland programs no way to use the
//! clipboard without a focused window, but it keeps the X11 clipboard in step with Wayland apps.

use anyhow::{Context, Result, ensure};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, percent_encode};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME};

use crate::clipboard::{Board, Content, MAX_SIZE, prefer_image};

const PNG: &str = "image/png";
const TEXT: &str = "UTF8_STRING";
const URI_LIST: &str = "text/uri-list";
/// What GNOME Files itself puts on the clipboard: an action, then one address per line.
const GNOME_FILES: &str = "x-special/gnome-copied-files";
/// Password managers offer this type next to a copied secret.
const SECRET: &str = "x-kde-passwordManagerHint";
const URI_SAFE: &AsciiSet = &NON_ALPHANUMERIC.remove(b'/').remove(b'-').remove(b'_').remove(b'.').remove(b'~');

pub struct Desktop;

/// xclip waits forever for a display or a clipboard owner that does not answer, so its time is limited.
fn xclip(args: &[&str]) -> Command {
    let mut cmd = Command::new("timeout");
    cmd.args(["10", "xclip", "-selection", "clipboard"]).args(args);
    cmd
}

/// Returns the clipboard converted to `target`, or `None` if it cannot be.
fn read(target: &str) -> Result<Option<Vec<u8>>> {
    let mut child = xclip(&["-out", "-target", target])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("starting xclip")?;
    let mut data = Vec::new();
    // One byte over the limit is enough for the caller to see that it is too large.
    child.stdout.take().context("no stdout")?.take(MAX_SIZE as u64 + 1).read_to_end(&mut data)?;
    let ok = child.wait()?.success() || data.len() > MAX_SIZE;
    Ok(ok.then_some(data))
}

fn write(target: &str, data: &[u8]) -> Result<()> {
    let mut child = xclip(&["-in", "-target", target])
        .stdin(Stdio::piped())
        // xclip stays in the background to serve the data and must not hold on to our output.
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("starting xclip")?;
    child.stdin.take().context("no stdin")?.write_all(data)?;
    let status = child.wait()?;
    ensure!(status.success(), "xclip failed ({status}); is a desktop session running?");
    Ok(())
}

impl Board for Desktop {
    fn get(&self) -> Result<Option<Content>> {
        let Some(targets) = read("TARGETS")? else { return Ok(None) };
        let targets = String::from_utf8_lossy(&targets);
        let has = |t: &str| targets.lines().any(|l| l == t);
        if has(SECRET) {
            return Ok(None);
        }
        if has(URI_LIST)
            && let Some(paths) = read(URI_LIST)?.and_then(|l| parse_uris(&String::from_utf8_lossy(&l)))
        {
            return Ok(Some(Content::Files(paths)));
        }
        let text = if has(TEXT) { read(TEXT)? } else { None };
        let text = text.and_then(|t| String::from_utf8(t).ok()).filter(|t| !t.is_empty());
        if has(PNG)
            && text.as_deref().is_none_or(prefer_image)
            && let Some(png) = read(PNG)?.filter(|p| !p.is_empty())
        {
            return Ok(Some(Content::Png(png)));
        }
        Ok(text.map(Content::Text))
    }

    fn set(&self, content: &Content) -> Result<()> {
        match content {
            Content::Text(t) => write(TEXT, t.as_bytes()),
            Content::Png(p) => write(PNG, p),
            Content::Files(paths) => offer(file_formats(paths)),
        }
    }
}

fn uri(path: &Path) -> String {
    format!("file://{}", percent_encode(path.as_os_str().as_bytes(), URI_SAFE))
}

/// Returns the paths if every address is an existing local file.
fn parse_uris(list: &str) -> Option<Vec<PathBuf>> {
    let lines = list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    let paths = lines
        .map(|l| {
            // A host name may come before the path.
            let rest = l.strip_prefix("file://")?;
            let path = percent_decode_str(&rest[rest.find('/')?..]).collect();
            Some(PathBuf::from(OsString::from_vec(path))).filter(|p| p.exists())
        })
        .collect::<Option<Vec<_>>>()?;
    (!paths.is_empty()).then_some(paths)
}

/// File managers, other apps and text fields each look for a different format.
fn file_formats(paths: &[PathBuf]) -> Vec<(&'static str, Vec<u8>)> {
    let uris: Vec<_> = paths.iter().map(|p| uri(p)).collect();
    let names: Vec<_> = paths.iter().map(|p| p.to_string_lossy()).collect();
    vec![
        (GNOME_FILES, format!("copy\n{}", uris.join("\n")).into()),
        (URI_LIST, uris.iter().map(|u| format!("{u}\r\n")).collect::<String>().into()),
        (TEXT, names.join("\n").into()),
    ]
}

/// Puts several formats of the same contents on the clipboard, which xclip cannot do, and serves
/// them from a thread until another program takes over.
fn offer(formats: Vec<(&'static str, Vec<u8>)>) -> Result<()> {
    let (conn, screen) = x11rb::connect(None).context("connecting to the desktop; is a session running?")?;
    let root = &conn.setup().roots[screen];
    let window = conn.generate_id()?;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        root.root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        COPY_FROM_PARENT,
        &CreateWindowAux::new(),
    )?;
    let atom = |name: &str| -> Result<Atom> { Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom) };
    let (clipboard, targets) = (atom("CLIPBOARD")?, atom("TARGETS")?);
    let formats = formats.into_iter().map(|(name, data)| Ok((atom(name)?, data))).collect::<Result<Vec<_>>>()?;
    conn.set_selection_owner(window, clipboard, CURRENT_TIME)?.check()?;
    let owner = conn.get_selection_owner(clipboard)?.reply()?.owner;
    ensure!(owner == window, "another program holds the clipboard");
    std::thread::spawn(move || {
        if let Err(e) = answer_requests(&conn, targets, &formats) {
            eprintln!("copied files are no longer on the clipboard: {e:#}");
        }
    });
    Ok(())
}

fn answer_requests(conn: &RustConnection, targets: Atom, formats: &[(Atom, Vec<u8>)]) -> Result<()> {
    loop {
        let r = match conn.wait_for_event()? {
            Event::SelectionClear(_) => return Ok(()),
            Event::SelectionRequest(r) => r,
            _ => continue,
        };
        // Old programs leave the property empty and expect the target's name to be used.
        let property = if r.property == x11rb::NONE { r.target } else { r.property };
        // Errors here concern only the program that asked, which may already be gone.
        let stored = if r.target == targets {
            let all: Vec<Atom> = std::iter::once(targets).chain(formats.iter().map(|f| f.0)).collect();
            conn.change_property32(PropMode::REPLACE, r.requestor, property, AtomEnum::ATOM, &all)?.check().is_ok()
        } else if let Some((_, data)) = formats.iter().find(|f| f.0 == r.target) {
            conn.change_property8(PropMode::REPLACE, r.requestor, property, r.target, data)?.check().is_ok()
        } else {
            false
        };
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: r.time,
            requestor: r.requestor,
            selection: r.selection,
            target: r.target,
            property: if stored { property } else { x11rb::NONE },
        };
        conn.send_event(false, r.requestor, EventMask::NO_EVENT, notify)?.ignore_error();
        conn.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_round_trip_and_foreign_ones_are_refused() {
        let dir = std::env::temp_dir().join(format!("edgehop uri-{}", std::process::id()));
        let file = dir.join("Báo cáo #1 100%.txt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&file, "").unwrap();
        let paths = vec![file, dir.clone()];
        let formats = file_formats(&paths);
        assert_eq!(parse_uris(std::str::from_utf8(&formats[1].1).unwrap()), Some(paths));
        let encoded = uri(&dir);
        assert!(!encoded.contains(' '));
        assert_eq!(parse_uris(&encoded.replace("file://", "file://host")), Some(vec![dir.clone()]));
        assert_eq!(parse_uris("https://example.com/a"), None);
        assert_eq!(parse_uris(&format!("{encoded}\nfile:///missing-{}", std::process::id())), None);
        assert_eq!(parse_uris(""), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
