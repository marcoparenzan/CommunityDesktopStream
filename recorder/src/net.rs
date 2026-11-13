//! Background TCP sender. Never blocks the capture threads: when the link is down or
//! slow, messages are dropped. Reconnects automatically.

use cds_proto::{write_message, Message};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Clone)]
pub struct Sender {
    tx: SyncSender<Message>,
}

impl Sender {
    pub fn send(&self, m: Message) {
        let _ = self.tx.try_send(m); // full queue => drop
    }
}

pub struct Net {
    pub sender: Sender,
    pub connected: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Net {
    pub fn start(endpoint: String, name: String, saving: bool) -> Net {
        let (tx, rx) = sync_channel::<Message>(64);
        let connected = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (c, s) = (connected.clone(), stop.clone());
        let handle = thread::spawn(move || run(endpoint, name, saving, rx, c, s));
        Net { sender: Sender { tx }, connected, stop, handle: Some(handle) }
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn connect(endpoint: &str) -> Option<TcpStream> {
    for addr in endpoint.to_socket_addrs().ok()? {
        if let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            let _ = s.set_nodelay(true);
            let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
            return Some(s);
        }
    }
    None
}

fn run(
    endpoint: String,
    name: String,
    saving: bool,
    rx: Receiver<Message>,
    connected: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    let mut conn: Option<TcpStream> = None;
    let mut next_try = std::time::Instant::now();
    while !stop.load(Ordering::SeqCst) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(msg) => {
                if conn.is_none() && std::time::Instant::now() >= next_try {
                    conn = connect(&endpoint).and_then(|mut s| {
                        write_message(&mut s, &Message::Hello { saving, name: name.clone() })
                            .ok()
                            .map(|_| s)
                    });
                    if conn.is_none() {
                        next_try = std::time::Instant::now() + Duration::from_secs(3);
                    }
                    connected.store(conn.is_some(), Ordering::SeqCst);
                }
                if let Some(s) = conn.as_mut() {
                    if write_message(s, &msg).is_err() {
                        conn = None;
                        connected.store(false, Ordering::SeqCst);
                        next_try = std::time::Instant::now() + Duration::from_secs(2);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    connected.store(false, Ordering::SeqCst);
}
