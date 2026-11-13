//! Wire protocol shared by the recorder (client) and the viewer (server).
//!
//! Every message is `[kind: u8][len: u32 LE][payload: len bytes]`.
//! The first message of a connection must be `Hello`.

use std::io::{self, Read, Write};

pub const DEFAULT_PORT: u16 = 7000;
/// Audio sent on the wire: signed 16-bit little endian, mono, this rate.
pub const AUDIO_RATE: u32 = 16_000;
/// Hard limit for one payload; protects the viewer from garbage / hostile peers.
pub const MAX_PAYLOAD: u32 = 4 * 1024 * 1024;

const MAGIC: &[u8; 4] = b"CDS1";

#[derive(Debug)]
pub enum Message {
    /// `saving`: the sender is also recording to a local file.
    Hello { saving: bool, name: String },
    /// A complete JPEG image.
    Video(Vec<u8>),
    /// PCM s16le mono at `AUDIO_RATE`.
    Audio(Vec<u8>),
}

pub fn write_message(w: &mut impl Write, msg: &Message) -> io::Result<()> {
    let (kind, payload): (u8, Vec<u8>) = match msg {
        Message::Hello { saving, name } => {
            let mut p = Vec::with_capacity(5 + name.len());
            p.extend_from_slice(MAGIC);
            p.push(*saving as u8);
            p.extend_from_slice(name.as_bytes());
            (0, p)
        }
        Message::Video(d) => (1, d.clone()),
        Message::Audio(d) => (2, d.clone()),
    };
    let mut buf = Vec::with_capacity(5 + payload.len());
    buf.push(kind);
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(&payload);
    w.write_all(&buf)
}

pub fn read_message(r: &mut impl Read) -> io::Result<Message> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]);
    if len > MAX_PAYLOAD {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "payload too large"));
    }
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload)?;
    match head[0] {
        0 => {
            if payload.len() < 5 || &payload[..4] != MAGIC {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "bad hello"));
            }
            Ok(Message::Hello {
                saving: payload[4] != 0,
                name: String::from_utf8_lossy(&payload[5..]).into_owned(),
            })
        }
        1 => Ok(Message::Video(payload)),
        2 => Ok(Message::Audio(payload)),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "unknown message kind")),
    }
}
