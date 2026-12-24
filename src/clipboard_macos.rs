//! Keeps the Mac clipboard in step with the remote one each time input changes machines.

use objc2::rc::autoreleasepool;
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeString,
    NSPasteboardTypeTIFF,
};
use objc2_foundation::{NSData, NSDictionary, NSString};
use std::sync::mpsc::{Sender, channel};

use crate::clipboard::{Content, Fetched, Hash, fetch, peek, prefer_image, put};
use crate::secure::Key;

/// Password managers and text expanders mark contents that other programs should leave alone:
/// http://nspasteboard.org
const PRIVATE_TYPES: [&str; 2] = ["org.nspasteboard.ConcealedType", "org.nspasteboard.TransientType"];

/// Where input just moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    ToRemote,
    ToMac,
}

enum Found {
    Content(Content),
    /// Nothing to send, with a reason worth logging.
    Skip(Option<&'static str>),
}

fn read(board: &NSPasteboard) -> Found {
    let types: Vec<String> = board.types().map(|t| t.iter().map(|t| t.to_string()).collect()).unwrap_or_default();
    if types.iter().any(|t| PRIVATE_TYPES.contains(&t.as_str())) {
        return Found::Skip(Some("the copied contents are marked as private"));
    }
    let (string, png, tiff) = unsafe { (NSPasteboardTypeString, NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
    let has = |t: &NSString| types.contains(&t.to_string());
    if !has(string) && !has(png) && !has(tiff) {
        return Found::Skip((!types.is_empty()).then_some("only text and images can be shared"));
    }
    // macOS may stop here and ask the user whether Edgehop may read the clipboard.
    let text = if has(string) { board.stringForType(string).map(|s| s.to_string()) } else { None };
    if (has(png) || has(tiff)) && text.as_deref().is_none_or(prefer_image) {
        let data = if has(png) {
            board.dataForType(png)
        } else {
            board.dataForType(tiff).and_then(|t| {
                let image = NSBitmapImageRep::imageRepWithData(&t)?;
                unsafe { image.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }
            })
        };
        if let Some(data) = data.filter(|d| d.length() > 0) {
            return Found::Content(Content::Png(data.to_vec()));
        }
    }
    match text {
        Some(t) if !t.is_empty() => Found::Content(Content::Text(t)),
        Some(_) => Found::Skip(None),
        None => Found::Skip(Some(
            "macOS refused access; allow Edgehop under System Settings > Privacy & Security > Paste from Other Apps",
        )),
    }
}

/// Replaces the clipboard and returns its new change count.
fn write(board: &NSPasteboard, content: &Content) -> Option<isize> {
    let change = board.clearContents();
    let ok = match content {
        Content::Text(t) => board.setString_forType(&NSString::from_str(t), unsafe { NSPasteboardTypeString }),
        Content::Png(p) => board.setData_forType(Some(&NSData::with_bytes(p)), unsafe { NSPasteboardTypePNG }),
    };
    ok.then_some(change)
}

struct Sync {
    addr: String,
    key: Key,
    /// Change count of the Mac contents the remote side already has or must not get.
    shared: Option<isize>,
    /// Remote contents last seen, so that only something newly copied there replaces the Mac
    /// clipboard. `None` until the remote side has been reached once.
    seen: Option<Hash>,
}

impl Sync {
    fn learn_remote(&mut self) -> anyhow::Result<()> {
        // No contents hash to zero, so anything copied later counts as new.
        self.seen = Some(peek(&self.addr, &self.key)?.unwrap_or_default());
        Ok(())
    }

    fn send(&mut self, board: &NSPasteboard) -> anyhow::Result<()> {
        let change = board.changeCount();
        if self.shared != Some(change) {
            match read(board) {
                Found::Content(c) => {
                    put(&self.addr, &self.key, &c)?;
                    self.seen = Some(c.hash());
                    eprintln!("clipboard sent: {}", c.describe());
                }
                Found::Skip(Some(why)) => eprintln!("clipboard not sent: {why}"),
                Found::Skip(None) => {}
            }
            self.shared = Some(change);
        }
        if self.seen.is_none() { self.learn_remote() } else { Ok(()) }
    }

    fn receive(&mut self, board: &NSPasteboard) -> anyhow::Result<()> {
        let Some(seen) = self.seen else { return self.learn_remote() };
        let change = board.changeCount();
        let Fetched::New(content) = fetch(&self.addr, &self.key, &seen)? else { return Ok(()) };
        self.seen = Some(content.hash());
        if board.changeCount() != change {
            eprintln!("remote clipboard ignored: something was copied on the Mac meanwhile");
            return Ok(());
        }
        self.shared = write(board, &content);
        eprintln!("clipboard received: {}", content.describe());
        Ok(())
    }
}

/// Starts the worker. It has its own thread because the clipboard can wait for another app, the
/// network or the user.
pub fn start(addr: String, key: Key) -> Sender<Moved> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut sync = Sync { addr, key, shared: None, seen: None };
        // Failure here is harmless: it is tried again at the next move.
        let _ = sync.learn_remote();
        while let Ok(moved) = rx.recv() {
            // After several quick moves only the latest matters.
            let moved = rx.try_iter().last().unwrap_or(moved);
            autoreleasepool(|_| {
                let board = NSPasteboard::generalPasteboard();
                let result = match moved {
                    Moved::ToRemote => sync.send(&board).map_err(|e| e.context("clipboard not sent")),
                    Moved::ToMac => sync.receive(&board).map_err(|e| e.context("clipboard not received")),
                };
                if let Err(e) = result {
                    eprintln!("{e:#}");
                }
            });
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSArray;

    fn found(board: &NSPasteboard) -> Option<Content> {
        match read(board) {
            Found::Content(c) => Some(c),
            Found::Skip(_) => None,
        }
    }

    fn release(board: &NSPasteboard) {
        let () = unsafe { objc2::msg_send![board, releaseGlobally] };
    }

    // Uses private pasteboards, never the user's clipboard.
    #[test]
    fn reads_back_what_it_writes_and_skips_private_contents() {
        let board = NSPasteboard::pasteboardWithUniqueName();
        for c in [Content::Text("tiếng Việt ✓".into()), Content::Png(b"\x89PNG data".to_vec())] {
            assert_eq!(write(&board, &c), Some(board.changeCount()));
            assert_eq!(found(&board), Some(c));
        }
        write(&board, &Content::Text("secret".into()));
        let concealed = NSString::from_str(PRIVATE_TYPES[0]);
        unsafe { board.addTypes_owner(&NSArray::from_slice(&[&*concealed]), None) };
        assert_eq!(found(&board), None);
        release(&board);
    }

    #[test]
    fn converts_tiff_to_png() {
        // A 1x1 grey little-endian TIFF: header, 8 tags, then one pixel.
        let mut t = b"II*\0\x08\0\0\0\x08\0".to_vec();
        for (tag, value) in [(256, 1), (257, 1), (258, 8), (259, 1), (262, 1), (273, 110), (278, 1), (279, 1)] {
            t.extend(u16::to_le_bytes(tag));
            t.extend([4, 0, 1, 0, 0, 0]);
            t.extend(u32::to_le_bytes(value));
        }
        t.extend([0, 0, 0, 0, 128]);
        assert_eq!(t.len(), 111);
        let board = NSPasteboard::pasteboardWithUniqueName();
        board.clearContents();
        assert!(board.setData_forType(Some(&NSData::with_bytes(&t)), unsafe { NSPasteboardTypeTIFF }));
        let Some(Content::Png(png)) = found(&board) else { panic!("no image") };
        assert!(png.starts_with(b"\x89PNG\r\n"));
        release(&board);
    }
}
