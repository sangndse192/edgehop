//! Packs copied files into a tar stream and unpacks them into a folder of received files.

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, DirBuilder, File, Metadata};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tar::{Archive, Builder, EntryType, Header};
use unicode_normalization::UnicodeNormalization;

pub const MAX_TOTAL: u64 = 1 << 30;
const MAX_ENTRIES: usize = 50_000;
/// Received copies kept, so a paste still running from an earlier one is not cut off.
const KEEP: usize = 3;
const PREFIX: &str = "transfer-";

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Dir,
    File(u64),
    Link(PathBuf),
}

#[derive(Debug)]
struct Entry {
    path: PathBuf,
    /// Relative name in the archive.
    name: String,
    kind: Kind,
    mode: u32,
    mtime: u64,
}

/// Files and folders found below a set of copied paths.
#[derive(Debug, Default)]
pub struct Listing {
    entries: Vec<Entry>,
    pub total: u64,
}

impl Listing {
    pub fn scan(paths: &[PathBuf]) -> Result<Listing> {
        let mut list = Listing::default();
        let mut used = HashSet::new();
        for path in paths {
            let base = file_name(path)?;
            // Search results can hold several files of the same name.
            let name = (1..).map(|n| if n == 1 { base.clone() } else { format!("{n}-{base}") });
            let name = name.into_iter().find(|n| used.insert(n.clone())).context("no free name")?;
            // A link that was itself copied stands for its target.
            let meta = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
            list.add(path.clone(), name, &meta)?;
        }
        Ok(list)
    }

    fn add(&mut self, path: PathBuf, name: String, meta: &Metadata) -> Result<()> {
        let kind = if meta.is_dir() {
            Kind::Dir
        } else if meta.is_file() {
            Kind::File(meta.len())
        } else if meta.is_symlink() {
            Kind::Link(fs::read_link(&path)?)
        } else {
            return Ok(()); // Sockets, pipes and devices have no contents to copy.
        };
        if let Kind::File(size) = kind {
            self.total += size;
        }
        ensure!(self.total <= MAX_TOTAL, "the copied files are larger than {} GB", MAX_TOTAL >> 30);
        ensure!(self.entries.len() < MAX_ENTRIES, "more than {MAX_ENTRIES} files were copied");
        let children = if kind == Kind::Dir {
            let dir = fs::read_dir(&path).with_context(|| format!("reading {}", path.display()))?;
            let mut found = dir.map(|e| Ok(e?.path())).collect::<io::Result<Vec<_>>>()?;
            found.sort();
            found
        } else {
            vec![]
        };
        let mtime = meta.mtime().max(0) as u64;
        self.entries.push(Entry { path, name: name.clone(), kind, mode: meta.mode() & 0o777, mtime });
        for child in children {
            let meta = fs::symlink_metadata(&child).with_context(|| format!("reading {}", child.display()))?;
            self.add(child.clone(), format!("{name}/{}", file_name(&child)?), &meta)?;
        }
        Ok(())
    }

    /// Changes when a file is added, removed or modified. Stays the same after a transfer.
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        for e in &self.entries {
            // The time of a folder changes when it is unpacked, but its contents are listed anyway.
            let detail = match &e.kind {
                Kind::Dir => "dir".into(),
                Kind::File(size) => format!("file {size} {}", e.mtime),
                Kind::Link(to) => format!("link {}", to.display()),
            };
            hash.update(format!("{}\0{detail}\0", e.name));
        }
        hash.finalize().into()
    }

    pub fn pack(&self, out: impl Write) -> Result<()> {
        let mut tar = Builder::new(out);
        for e in &self.entries {
            let mut header = Header::new_gnu();
            header.set_mtime(e.mtime);
            header.set_mode(e.mode);
            let packed = match &e.kind {
                Kind::Dir => {
                    header.set_entry_type(EntryType::Directory);
                    header.set_mode(e.mode | 0o700); // Read-only folders could not be filled.
                    header.set_size(0);
                    tar.append_data(&mut header, &e.name, io::empty())
                }
                Kind::Link(to) => {
                    header.set_entry_type(EntryType::Symlink);
                    header.set_size(0);
                    // `append_link` rewrites short targets, for example "/" becomes "//".
                    if header.set_link_name_literal(to.as_os_str().as_bytes()).is_ok() {
                        tar.append_data(&mut header, &e.name, io::empty())
                    } else {
                        tar.append_link(&mut header, &e.name, to)
                    }
                }
                Kind::File(size) => File::open(&e.path).and_then(|f| {
                    header.set_size(*size);
                    // The file may change size meanwhile, but the archive must match its header.
                    let data = BufReader::with_capacity(256 << 10, f).chain(io::repeat(0)).take(*size);
                    tar.append_data(&mut header, &e.name, data)
                }),
            };
            packed.with_context(|| format!("sending {}", e.path.display()))?;
        }
        tar.into_inner()?.flush()?;
        Ok(())
    }
}

/// Names use composed Unicode. The Mac often stores accents as separate characters, which many
/// Linux programs show wrongly.
fn file_name(path: &Path) -> Result<String> {
    let name = path.file_name().with_context(|| format!("{} has no name", path.display()))?;
    Ok(name.to_string_lossy().nfc().collect())
}

/// Unpacks into a new folder inside `inbox` and returns the top-level paths.
pub fn unpack(input: impl Read, inbox: &Path) -> Result<Vec<PathBuf>> {
    DirBuilder::new().recursive(true).mode(0o700).create(inbox)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros();
    let dir = inbox.join(format!("{PREFIX}{now:020}"));
    DirBuilder::new().mode(0o700).create(&dir).with_context(|| format!("creating {}", dir.display()))?;
    match unpack_into(input, &dir) {
        Ok(paths) => {
            prune(inbox)?;
            Ok(paths)
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&dir);
            Err(e)
        }
    }
}

fn unpack_into(input: impl Read, dir: &Path) -> Result<Vec<PathBuf>> {
    // Headers and padding take at most 4 KB for each entry with an ordinary name.
    let limit = MAX_TOTAL + MAX_ENTRIES as u64 * 4096;
    let mut top = Vec::new();
    let mut archive = Archive::new(input.take(limit));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if !matches!(kind, EntryType::Regular | EntryType::Directory | EntryType::Symlink) {
            bail!("unexpected entry type {kind:?}");
        }
        let first = entry.path()?.components().next().map(|c| dir.join(c));
        // Refuses paths that would leave `dir`, also through links.
        ensure!(entry.unpack_in(dir)?, "unsafe path {}", entry.path()?.display());
        if let Some(first) = first.filter(|f| f != dir && !top.contains(f)) {
            top.push(first);
        }
    }
    ensure!(!top.is_empty(), "no files received");
    Ok(top)
}

/// Deletes all but the newest received copies.
fn prune(inbox: &Path) -> Result<()> {
    let names = fs::read_dir(inbox)?.map(|e| Ok(e?.path())).collect::<io::Result<Vec<_>>>()?;
    let ours = |p: &PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(PREFIX));
    let mut old: Vec<_> = names.into_iter().filter(ours).collect();
    old.sort();
    old.truncate(old.len().saturating_sub(KEEP));
    old.iter().try_for_each(|p| fs::remove_dir_all(p).with_context(|| format!("deleting {}", p.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("edgehop-{name}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pack(paths: &[PathBuf]) -> Vec<u8> {
        let mut out = Vec::new();
        Listing::scan(paths).unwrap().pack(&mut out).unwrap();
        out
    }

    #[test]
    fn files_and_folders_survive_a_transfer() {
        let t = Temp::new("files");
        let src = t.0.join("src");
        let folder = src.join("Thư mục");
        fs::create_dir_all(folder.join("empty")).unwrap();
        fs::create_dir_all(src.join("other")).unwrap();
        fs::write(folder.join("run.sh"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(folder.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(folder.join("x".repeat(200)), "long name").unwrap();
        symlink("run.sh", folder.join("link")).unwrap();
        symlink("/", folder.join("root")).unwrap();
        symlink("./y/".repeat(50), folder.join("root-long")).unwrap();
        // "ế" with its accents as separate characters.
        fs::write(src.join("bie\u{302}\u{301}n.txt"), "decomposed").unwrap();
        fs::write(src.join("a.txt"), "one").unwrap();
        fs::write(src.join("other/a.txt"), "two").unwrap();
        fs::set_permissions(folder.join("empty"), fs::Permissions::from_mode(0o500)).unwrap();

        let copied: Vec<_> =
            ["Thư mục", "bie\u{302}\u{301}n.txt", "a.txt", "other/a.txt"].iter().map(|n| src.join(n)).collect();
        let got = unpack(&pack(&copied)[..], &t.0.join("inbox")).unwrap();
        let names: Vec<_> = got.iter().map(|p| p.file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(names, ["Thư mục", "bi\u{1ebf}n.txt", "a.txt", "2-a.txt"]);
        assert_eq!(fs::read_to_string(&got[2]).unwrap(), "one");
        assert_eq!(fs::read_to_string(&got[3]).unwrap(), "two");
        assert_eq!(fs::metadata(got[0].join("run.sh")).unwrap().mode() & 0o777, 0o755);
        assert_eq!(fs::read_to_string(got[0].join("x".repeat(200))).unwrap(), "long name");
        assert_eq!(fs::read_link(got[0].join("root")).unwrap(), Path::new("/"));
        assert!(got[0].join("empty").is_dir());

        let sent = Listing::scan(&copied[..1]).unwrap().fingerprint();
        assert_eq!(Listing::scan(&got[..1]).unwrap().fingerprint(), sent);
        fs::write(got[0].join("run.sh"), "changed").unwrap();
        assert_ne!(Listing::scan(&got[..1]).unwrap().fingerprint(), sent);
    }

    #[test]
    fn keeps_only_recent_transfers_and_cleans_up_failures() {
        let t = Temp::new("prune");
        let file = t.0.join("f");
        fs::write(&file, "data").unwrap();
        let (tar, inbox) = (pack(&[file]), t.0.join("inbox"));
        fs::create_dir_all(inbox.join("not-ours")).unwrap();
        let count = || fs::read_dir(&inbox).unwrap().count();
        let mut last = vec![];
        for _ in 0..5 {
            last = unpack(&tar[..], &inbox).unwrap();
        }
        assert_eq!(count(), KEEP + 1);
        assert!(last[0].exists() && inbox.join("not-ours").exists());
        assert!(unpack(&tar[..515], &inbox).is_err());
        assert_eq!(count(), KEEP + 1);
    }

    #[test]
    fn refuses_archives_that_reach_outside() {
        let t = Temp::new("escape");
        let inbox = t.0.join("inbox");
        let build = |entries: &[(EntryType, &str, &str)]| {
            let mut tar = Builder::new(Vec::new());
            for (kind, name, link) in entries {
                let mut h = Header::new_gnu();
                h.set_entry_type(*kind);
                h.set_size(0);
                h.set_mode(0o644);
                // Written directly because the library refuses to create such names.
                h.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
                h.as_gnu_mut().unwrap().linkname[..link.len()].copy_from_slice(link.as_bytes());
                h.set_cksum();
                tar.append(&h, io::empty()).unwrap();
            }
            tar.into_inner().unwrap()
        };
        let outside = t.0.to_str().unwrap();
        assert!(outside.len() < 100);
        for bad in [
            build(&[(EntryType::Regular, "../../evil", "")]),
            build(&[(EntryType::Symlink, "d", outside), (EntryType::Regular, "d/evil", "")]),
            build(&[(EntryType::Link, "evil", "/etc/hosts")]),
            build(&[(EntryType::Fifo, "evil", "")]),
            build(&[]),
        ] {
            assert!(unpack(&bad[..], &inbox).is_err());
        }
        assert!(!t.0.join("evil").exists());
        assert_eq!(fs::read_dir(&inbox).unwrap().count(), 0);
    }
}
