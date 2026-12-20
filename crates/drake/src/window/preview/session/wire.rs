use std::io::{self, Read, Write};

use super::frame::{read_msg, read_u64, write_msg};

pub const FRAME_HEADER: usize = 4 + 4 + 4 + 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Play,
    Pause,
    Seek(u64),
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Meta {
        duration_ms: u64,
    },
    Frame {
        w: u32,
        h: u32,
        stride: u32,
        pts_ms: u64,
        rgba: Vec<u8>,
    },
    Position {
        ms: u64,
    },
    Eos,
    Error(String),
}

const T_PLAY: u8 = 1;
const T_PAUSE: u8 = 2;
const T_SEEK: u8 = 3;
const T_STOP: u8 = 4;

const T_META: u8 = 10;
const T_FRAME: u8 = 11;
const T_POSITION: u8 = 12;
const T_EOS: u8 = 13;
const T_ERROR: u8 = 14;

impl Command {
    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        match self {
            Command::Play => write_msg(w, T_PLAY, &[]),
            Command::Pause => write_msg(w, T_PAUSE, &[]),
            Command::Seek(ms) => write_msg(w, T_SEEK, &ms.to_le_bytes()),
            Command::Stop => write_msg(w, T_STOP, &[]),
        }
    }

    pub fn read(r: &mut impl Read) -> io::Result<Option<Command>> {
        let Some((tag, payload)) = read_msg(r)? else {
            return Ok(None);
        };
        let cmd = match tag {
            T_PLAY => Command::Play,
            T_PAUSE => Command::Pause,
            T_SEEK => Command::Seek(read_u64(&payload)?),
            T_STOP => Command::Stop,
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unknown command tag {other}"),
                ))
            }
        };
        Ok(Some(cmd))
    }
}

impl Event {
    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        match self {
            Event::Meta { duration_ms } => write_msg(w, T_META, &duration_ms.to_le_bytes()),
            Event::Frame {
                w: fw,
                h,
                stride,
                pts_ms,
                rgba,
            } => {
                let mut buf = Vec::with_capacity(FRAME_HEADER + rgba.len());
                buf.extend_from_slice(&fw.to_le_bytes());
                buf.extend_from_slice(&h.to_le_bytes());
                buf.extend_from_slice(&stride.to_le_bytes());
                buf.extend_from_slice(&pts_ms.to_le_bytes());
                buf.extend_from_slice(rgba);
                write_msg(w, T_FRAME, &buf)
            }
            Event::Position { ms } => write_msg(w, T_POSITION, &ms.to_le_bytes()),
            Event::Eos => write_msg(w, T_EOS, &[]),
            Event::Error(msg) => write_msg(w, T_ERROR, msg.as_bytes()),
        }
    }

    pub fn read(r: &mut impl Read) -> io::Result<Option<Event>> {
        let Some((tag, payload)) = read_msg(r)? else {
            return Ok(None);
        };
        Event::decode(tag, &payload).map(Some)
    }

    fn decode(tag: u8, payload: &[u8]) -> io::Result<Event> {
        let ev = match tag {
            T_META => Event::Meta {
                duration_ms: read_u64(payload)?,
            },
            T_FRAME => decode_frame(payload)?,
            T_POSITION => Event::Position {
                ms: read_u64(payload)?,
            },
            T_EOS => Event::Eos,
            T_ERROR => Event::Error(String::from_utf8_lossy(payload).into_owned()),
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unknown event tag {other}"),
                ))
            }
        };
        Ok(ev)
    }
}

fn decode_frame(payload: &[u8]) -> io::Result<Event> {
    if payload.len() < FRAME_HEADER {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame payload shorter than header",
        ));
    }
    let w = u32::from_le_bytes(payload[0..4].try_into().unwrap());
    let h = u32::from_le_bytes(payload[4..8].try_into().unwrap());
    let stride = u32::from_le_bytes(payload[8..12].try_into().unwrap());
    let pts_ms = u64::from_le_bytes(payload[12..20].try_into().unwrap());
    let rgba = payload[FRAME_HEADER..].to_vec();
    Ok(Event::Frame {
        w,
        h,
        stride,
        pts_ms,
        rgba,
    })
}

#[cfg(feature = "gui")]
mod async_io {
    use super::super::frame::{read_msg_async, write_msg_async};
    use super::{io, Command, Event, T_PAUSE, T_PLAY, T_SEEK, T_STOP};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    impl Command {
        pub async fn write_async(&self, w: &mut (impl AsyncWriteExt + Unpin)) -> io::Result<()> {
            match self {
                Command::Play => write_msg_async(w, T_PLAY, &[]).await,
                Command::Pause => write_msg_async(w, T_PAUSE, &[]).await,
                Command::Seek(ms) => write_msg_async(w, T_SEEK, &ms.to_le_bytes()).await,
                Command::Stop => write_msg_async(w, T_STOP, &[]).await,
            }
        }
    }

    impl Event {
        pub async fn read_async(r: &mut (impl AsyncReadExt + Unpin)) -> io::Result<Option<Event>> {
            let Some((tag, payload)) = read_msg_async(r).await? else {
                return Ok(None);
            };
            Event::decode(tag, &payload).map(Some)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_roundtrips() {
        for cmd in [
            Command::Play,
            Command::Pause,
            Command::Seek(12_345),
            Command::Stop,
        ] {
            let mut buf = Vec::new();
            cmd.write(&mut buf).unwrap();
            let mut cursor = &buf[..];
            assert_eq!(Command::read(&mut cursor).unwrap(), Some(cmd));
            assert_eq!(Command::read(&mut cursor).unwrap(), None);
        }
    }

    #[test]
    fn event_roundtrips() {
        let events = vec![
            Event::Meta {
                duration_ms: 90_000,
            },
            Event::Position { ms: 4_200 },
            Event::Eos,
            Event::Error("decoder exploded".into()),
            Event::Frame {
                w: 2,
                h: 2,
                stride: 8,
                pts_ms: 33,
                rgba: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
            },
        ];
        let mut buf = Vec::new();
        for ev in &events {
            ev.write(&mut buf).unwrap();
        }
        let mut cursor = &buf[..];
        for ev in &events {
            assert_eq!(Event::read(&mut cursor).unwrap().as_ref(), Some(ev));
        }
        assert_eq!(Event::read(&mut cursor).unwrap(), None);
    }

    #[test]
    fn frame_payload_may_contain_nul() {
        let ev = Event::Frame {
            w: 1,
            h: 1,
            stride: 4,
            pts_ms: 0,
            rgba: vec![0, 0, 0, 0],
        };
        let mut buf = Vec::new();
        ev.write(&mut buf).unwrap();
        let mut cursor = &buf[..];
        assert_eq!(Event::read(&mut cursor).unwrap(), Some(ev));
    }

    #[test]
    fn unknown_tag_is_error() {
        let buf = [99u8, 0, 0, 0, 0];
        let mut cursor = &buf[..];
        assert!(Event::read(&mut cursor).is_err());
    }

    #[test]
    fn truncated_header_mid_message_is_error() {
        let buf = [T_POSITION, 8, 0, 0, 0, 1, 2, 3];
        let mut cursor = &buf[..];
        assert!(Event::read(&mut cursor).is_err());
    }
}
