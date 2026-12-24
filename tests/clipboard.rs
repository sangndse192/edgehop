//! Clipboard transfers over a real loopback connection.

use edgehop::clipboard::{Board, Content, Fetched, MAX_SIZE, fetch, peek, put, serve};
use edgehop::link::dial;
use edgehop::secure::{Key, generate_key};
use std::net::TcpListener;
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
    std::thread::spawn(move || serve(listener, key, served));
    (addr, key, board)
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
        put(&addr, &key, &c).unwrap();
        assert!(board.get().unwrap().as_ref() == Some(&c));
        assert_eq!(peek(&addr, &key).unwrap(), Some(c.hash()));
        assert!(matches!(fetch(&addr, &key, &c.hash()).unwrap(), Fetched::Same));
        assert!(matches!(fetch(&addr, &key, &[0; 32]).unwrap(), Fetched::New(got) if got == c));
    }
}

#[test]
fn reports_an_empty_or_oversized_clipboard_as_empty() {
    let (addr, key, board) = start();
    for contents in [None, Some(Content::Png(vec![0; MAX_SIZE + 1]))] {
        *board.0.lock().unwrap() = contents;
        assert_eq!(peek(&addr, &key).unwrap(), None);
        assert!(matches!(fetch(&addr, &key, &[0; 32]).unwrap(), Fetched::Empty));
    }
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
