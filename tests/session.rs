//! Controller and agent talking over a real loopback connection.

use edgehop::agent::{Sink, serve};
use edgehop::link::{Link, dial};
use edgehop::proto::Msg;
use edgehop::secure::{Key, generate_key};
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<Msg>>>);

impl Sink for Recorder {
    fn emit(&mut self, msg: &Msg) -> anyhow::Result<()> {
        self.0.lock().unwrap().push(*msg);
        Ok(())
    }
}

impl Recorder {
    fn seen(&self) -> Vec<Msg> {
        self.0.lock().unwrap().clone()
    }
}

fn start() -> (String, Key, Recorder) {
    let key = generate_key().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let rec = Recorder::default();
    let sink = Box::new(rec.clone());
    std::thread::spawn(move || serve(listener, key, sink, Arc::new(|| (1920, 1080))));
    (addr, key, rec)
}

fn wait(what: &str, cond: impl Fn() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < Duration::from_secs(8), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

const A_DOWN: Msg = Msg::Key { code: 30, down: true };
const A_UP: Msg = Msg::Key { code: 30, down: false };

#[test]
fn delivers_input_and_releases_keys_on_disconnect() {
    let (addr, key, rec) = start();
    let (mut w, r, width, height) = dial(&addr, &key).unwrap();
    assert_eq!((width, height), (1920, 1080));
    let mv = Msg::MouseAbs { x: 5, y: 6 };
    w.send(&[mv, A_DOWN]).unwrap();
    wait("input", || rec.seen() == vec![mv, A_DOWN]);
    drop((w, r));
    wait("release", || rec.seen() == vec![mv, A_DOWN, A_UP]);
}

#[test]
fn wrong_key_is_refused_and_does_not_disturb_the_session() {
    let (addr, key, rec) = start();
    let (mut w, _r, ..) = dial(&addr, &key).unwrap();
    w.send(&[A_DOWN]).unwrap();
    assert!(dial(&addr, &generate_key().unwrap()).is_err());
    TcpStream::connect(&addr).unwrap().write_all(b"\x00\x05hello").unwrap();
    w.send(&[A_UP]).unwrap();
    wait("original session still works", || rec.seen() == vec![A_DOWN, A_UP]);
}

#[test]
fn newer_authenticated_connection_takes_over() {
    let (addr, key, rec) = start();
    let (mut old, _r1, ..) = dial(&addr, &key).unwrap();
    old.send(&[A_DOWN]).unwrap();
    wait("press", || rec.seen() == vec![A_DOWN]);
    let (mut new, _r2, ..) = dial(&addr, &key).unwrap();
    wait("takeover releases keys", || rec.seen() == vec![A_DOWN, A_UP]);
    let _ = old.send(&[Msg::Scroll { v: 1, h: 0 }]);
    let mv = Msg::MouseAbs { x: 1, y: 1 };
    new.send(&[mv]).unwrap();
    wait("new session works", || rec.seen() == vec![A_DOWN, A_UP, mv]);
}

#[test]
fn silent_network_releases_held_keys() {
    let (addr, key, rec) = start();
    let (mut w, _r, ..) = dial(&addr, &key).unwrap();
    w.send(&[A_DOWN]).unwrap();
    wait("press", || rec.seen() == vec![A_DOWN]);
    let t = Instant::now();
    wait("stall release", || rec.seen() == vec![A_DOWN, A_UP]);
    assert!(t.elapsed() < Duration::from_secs(3));
}

#[test]
fn out_of_range_codes_are_never_injected() {
    let (addr, key, rec) = start();
    let (mut w, _r, ..) = dial(&addr, &key).unwrap();
    w.send(&[Msg::Key { code: 600, down: true }]).unwrap();
    let (mut w, _r, ..) = dial(&addr, &key).unwrap();
    w.send(&[Msg::Button { code: 30, down: true }]).unwrap();
    let (mut w, _r, ..) = dial(&addr, &key).unwrap();
    w.send(&[A_DOWN]).unwrap();
    wait("only the valid key", || rec.seen() == vec![A_DOWN]);
}

#[test]
fn link_stays_up_while_idle_and_reports_loss() {
    let key = generate_key().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let link = Link::start(addr, key);
    let (s, _) = listener.accept().unwrap();
    // A minimal agent that answers the handshake, then goes silent without closing.
    let (mut w, r) = edgehop::secure::accept(s, &key).unwrap();
    w.send(&[Msg::Hello { version: 1, width: 800, height: 600 }]).unwrap();
    wait("connected", || link.info().session != 0);
    assert_eq!((link.info().width, link.info().height), (800, 600));
    let t = Instant::now();
    wait("silence is noticed", || link.info().session == 0);
    assert!((2..5).contains(&t.elapsed().as_secs()));
    drop((w, r));

    let (addr, key, rec) = start();
    let link = Link::start(addr, key);
    wait("connected", || link.info().session != 0);
    let session = link.info().session;
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(link.info().session, session, "idle link must not drop");
    link.send(vec![A_DOWN, A_UP]);
    wait("input after idling", || rec.seen() == vec![A_DOWN, A_UP]);
}
