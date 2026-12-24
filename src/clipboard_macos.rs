//! Keeps the Mac clipboard in step with the remote one each time input changes machines.

use objc2::rc::autoreleasepool;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeTIFF,
};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString, NSURL};
use std::path::PathBuf;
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
    if types.contains(&unsafe { NSPasteboardTypeFileURL }.to_string()) {
        return match read_files(board) {
            Some(paths) => Found::Content(Content::Files(paths)),
            None => Found::Skip(Some("the copied files could not be located")),
        };
    }
    let (string, png, tiff) = unsafe { (NSPasteboardTypeString, NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
    let has = |t: &NSString| types.contains(&t.to_string());
    if !has(string) && !has(png) && !has(tiff) {
        return Found::Skip((!types.is_empty()).then_some("only text, images and files can be shared"));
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

fn read_files(board: &NSPasteboard) -> Option<Vec<PathBuf>> {
    let items = board.pasteboardItems()?;
    let urls = items.iter().filter_map(|i| i.stringForType(unsafe { NSPasteboardTypeFileURL }));
    // Finder identifies files by number, which has to be turned into a path.
    let path = |u: &NSString| Some(NSURL::URLWithString(u)?.filePathURL()?.path()?.to_string().into());
    let paths = urls.map(|u| path(&u)).collect::<Option<Vec<PathBuf>>>()?;
    (!paths.is_empty()).then_some(paths)
}

/// Replaces the clipboard and returns its new change count.
fn write(board: &NSPasteboard, content: &Content) -> Option<isize> {
    let change = board.clearContents();
    let ok = match content {
        Content::Text(t) => board.setString_forType(&NSString::from_str(t), unsafe { NSPasteboardTypeString }),
        Content::Png(p) => board.setData_forType(Some(&NSData::with_bytes(p)), unsafe { NSPasteboardTypePNG }),
        Content::Files(paths) => {
            let urls = paths.iter().map(|p| {
                let url = NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()));
                ProtocolObject::from_retained(url)
            });
            board.writeObjects(&NSArray::from_retained_slice(&urls.collect::<Vec<_>>()))
        }
    };
    ok.then_some(change)
}

struct Sync {
    addr: String,
    key: Key,
    /// Where files copied on the remote side are stored.
    inbox: PathBuf,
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
                Found::Content(c) => match c.prepare() {
                    Ok(c) => {
                        self.seen = Some(put(&self.addr, &self.key, &c)?);
                        eprintln!("clipboard sent: {}", c.describe());
                    }
                    Err(e) => eprintln!("clipboard not sent: {e:#}"),
                },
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
        let Fetched::New(content, hash) = fetch(&self.addr, &self.key, &seen, &self.inbox)? else { return Ok(()) };
        self.seen = Some(hash);
        if board.changeCount() != change {
            eprintln!("remote clipboard ignored: something was copied on the Mac meanwhile");
            return Ok(());
        }
        self.shared = write(board, &content);
        eprintln!("clipboard received: {}", content.prepare()?.describe());
        Ok(())
    }
}

/// Starts the worker. It has its own thread because the clipboard can wait for another app, the
/// network or the user.
pub fn start(addr: String, key: Key, inbox: PathBuf) -> Sender<Moved> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut sync = Sync { addr, key, inbox, shared: None, seen: None };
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
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("edgehop-pb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b #1.txt");
        std::fs::write(&file, "x").unwrap();
        let files = Content::Files(vec![file.clone(), dir.clone()]);
        assert_eq!(write(&board, &files), Some(board.changeCount()));
        assert_eq!(found(&board), Some(files));
        // The form Finder uses.
        let url = NSURL::fileURLWithPath(&NSString::from_str(file.to_str().unwrap()));
        let by_number = url.fileReferenceURL().unwrap().absoluteString().unwrap();
        assert!(by_number.to_string().contains("/.file/id="));
        board.clearContents();
        board.setString_forType(&by_number, unsafe { NSPasteboardTypeFileURL });
        assert_eq!(found(&board), Some(Content::Files(vec![file])));
        std::fs::remove_dir_all(dir).unwrap();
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
