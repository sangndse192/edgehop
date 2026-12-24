//! Clipboard transfers over a real loopback connection.

use edgehop::clipboard::{self, Board, Content, Fetched, Hash, MAX_SIZE, peek, serve};
use edgehop::link::dial;
use edgehop::secure::{Key, generate_key};
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Memory(Arc<Mutex<Option<Content>>>);

impl Board for Memory {
    fn get(&self) -> anyhow::Result<Option<Content>> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn set(&self, content: &Content) -> anyhow::Result<()> {
        if content == &text("refuse") {
            anyhow::bail!("no desktop");
        }
        *self.0.lock().unwrap() = Some(content.clone());
        Ok(())
    }
}

fn start() -> (String, Key, Memory) {
    let key = generate_key().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let board = Memory::default();
    let served = Box::new(board.clone());
    std::thread::spawn(move || serve(listener, key, served, temp("served")));
    (addr, key, board)
}

fn temp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("edgehop-clip-{name}-{}", std::process::id()))
}

fn put(addr: &str, key: &Key, content: &Content) -> anyhow::Result<Hash> {
    clipboard::put(addr, key, &content.prepare()?)
}

fn fetch(addr: &str, key: &Key, known: &Hash) -> anyhow::Result<Fetched> {
    clipboard::fetch(addr, key, known, &temp("fetched"))
}

fn text(t: &str) -> Content {
    Content::Text(t.into())
}

#[test]
fn carries_text_and_images_both_ways() {
    let (addr, key, board) = start();
    let image = Content::Png((0..3_000_000u32).map(|i| (i ^ (i >> 8)) as u8).collect());
    let largest = Content::Png(vec![7; MAX_SIZE]);
    for c in [text("tiếng Việt ✓\n"), text(""), image, largest] {
        let hash = put(&addr, &key, &c).unwrap();
        assert!(board.get().unwrap().as_ref() == Some(&c));
        assert_eq!(peek(&addr, &key).unwrap(), Some(hash));
        assert!(matches!(fetch(&addr, &key, &hash).unwrap(), Fetched::Same));
        assert!(matches!(fetch(&addr, &key, &[0; 32]).unwrap(), Fetched::New(got, h) if got == c && h == hash));
    }
}

#[test]
fn carries_files_both_ways() {
    let (addr, key, board) = start();
    let src = temp("src");
    fs::create_dir_all(src.join("thư mục/con")).unwrap();
    let big: Vec<u8> = (0..5_000_000u32).map(|i| (i ^ (i >> 9)) as u8).collect();
    fs::write(src.join("thư mục/con/big.bin"), &big).unwrap();
    fs::write(src.join("empty.txt"), "").unwrap();
    let copied = Content::Files(vec![src.join("thư mục"), src.join("empty.txt")]);
    let check = |c: Option<Content>, place: &str| {
        let Some(Content::Files(paths)) = c else { panic!("no files") };
        assert!(paths.len() == 2 && paths.iter().all(|p| p.starts_with(temp(place))));
        assert!(fs::read(paths[0].join("con/big.bin")).unwrap() == big);
        assert_eq!(fs::read(&paths[1]).unwrap(), b"");
    };

    let hash = put(&addr, &key, &copied).unwrap();
    check(board.get().unwrap(), "served");
    assert!(matches!(fetch(&addr, &key, &hash).unwrap(), Fetched::Same), "sent files must not come back");

    *board.0.lock().unwrap() = Some(copied);
    let Fetched::New(got, _) = fetch(&addr, &key, &[0; 32]).unwrap() else { panic!("nothing new") };
    check(Some(got), "fetched");

    *board.0.lock().unwrap() = Some(Content::Files(vec![src.join("deleted")]));
    let error = fetch(&addr, &key, &[0; 32]).err().unwrap().to_string();
    assert!(error.contains("other machine"), "{error}");
    for dir in ["src", "served", "fetched"] {
        fs::remove_dir_all(temp(dir)).unwrap();
    }
}

#[test]
fn reports_an_empty_or_oversized_clipboard() {
    let (addr, key, board) = start();
    assert_eq!(peek(&addr, &key).unwrap(), None);
    assert!(matches!(fetch(&addr, &key, &[0; 32]).unwrap(), Fetched::Empty));
    *board.0.lock().unwrap() = Some(Content::Png(vec![0; MAX_SIZE + 1]));
    assert!(peek(&addr, &key).is_err());
    assert!(fetch(&addr, &key, &[0; 32]).is_err());
}

#[test]
fn refuses_oversized_contents_wrong_key_and_input_connections() {
    let (addr, key, board) = start();
    let wrong = generate_key().unwrap();
    assert!(put(&addr, &key, &Content::Png(vec![0; MAX_SIZE + 1])).is_err());
    assert!(put(&addr, &wrong, &text("x")).is_err());
    assert!(dial(&addr, &key).is_err());
    assert_eq!(board.get().unwrap(), None);
    board.set(&text("kept")).unwrap();
    assert!(fetch(&addr, &wrong, &[0; 32]).is_err());
    assert!(put(&addr, &key, &text("refuse")).is_err(), "a failed set must reach the sender");
}
