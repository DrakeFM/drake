//! Message framing shared by every preview child's wire protocol (the video
//! session, the PDF session): each message is
//!
//! ```text
//! [u8 tag][u32 le length][length bytes payload]
//! ```
//!
//! Length-prefixed, not NUL-framed: payloads are raw pixels and may contain any
//! byte. Readers are streaming — they block for a full header, then a full
//! payload — so a partially-written message never decodes as a short one.
//!
//! The parent never trusts the child: a claimed length above [`MAX_MSG`] is
//! rejected before anything is allocated, so a misbehaving child can't make the
//! parent reserve gigabytes.

use std::io::{self, Read, Write};

/// Bounds child-controlled allocation while allowing large preview payloads.
pub const MAX_MSG: usize = 256 * 1024 * 1024;

fn frame_len(payload: &[u8]) -> io::Result<u32> {
    payload
        .len()
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "payload exceeds u32"))
}

fn checked_len(len_buf: [u8; 4]) -> io::Result<usize> {
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_MSG {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message length {len} exceeds the {MAX_MSG}-byte limit"),
        ));
    }
    Ok(len)
}

pub fn write_msg(w: &mut impl Write, tag: u8, payload: &[u8]) -> io::Result<()> {
    let len = frame_len(payload)?;
    w.write_all(&[tag])?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()
}

pub fn read_msg(r: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut tag = [0u8; 1];
    match r.read(&mut tag)? {
        0 => return Ok(None),
        1 => {}
        _ => unreachable!("read into a 1-byte buffer returns 0 or 1"),
    }
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let mut payload = vec![0u8; checked_len(len_buf)?];
    r.read_exact(&mut payload)?;
    Ok(Some((tag[0], payload)))
}

#[cfg(feature = "gui")]
pub async fn write_msg_async(
    w: &mut (impl tokio::io::AsyncWriteExt + Unpin),
    tag: u8,
    payload: &[u8],
) -> io::Result<()> {
    let len = frame_len(payload)?;
    w.write_all(&[tag]).await?;
    w.write_all(&len.to_le_bytes()).await?;
    w.write_all(payload).await?;
    w.flush().await
}

#[cfg(feature = "gui")]
pub async fn read_msg_async(
    r: &mut (impl tokio::io::AsyncReadExt + Unpin),
) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut tag = [0u8; 1];
    match r.read(&mut tag).await? {
        0 => return Ok(None),
        1 => {}
        _ => unreachable!("read into a 1-byte buffer returns 0 or 1"),
    }
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).await?;
    let mut payload = vec![0u8; checked_len(len_buf)?];
    r.read_exact(&mut payload).await?;
    Ok(Some((tag[0], payload)))
}

pub fn read_u64(payload: &[u8]) -> io::Result<u64> {
    payload
        .get(..8)
        .and_then(|b| b.try_into().ok())
        .map(u64::from_le_bytes)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "expected 8-byte u64 payload"))
}

pub fn read_u32_at(payload: &[u8], at: usize) -> io::Result<u32> {
    payload
        .get(at..at + 4)
        .and_then(|b| b.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "payload too short for u32"))
}

pub fn read_f64_at(payload: &[u8], at: usize) -> io::Result<f64> {
    payload
        .get(at..at + 8)
        .and_then(|b| b.try_into().ok())
        .map(f64::from_le_bytes)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "payload too short for f64"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_then_clean_eof() {
        let mut buf = Vec::new();
        write_msg(&mut buf, 7, b"abc\0def").unwrap();
        let mut cursor = &buf[..];
        assert_eq!(
            read_msg(&mut cursor).unwrap(),
            Some((7, b"abc\0def".to_vec()))
        );
        assert_eq!(read_msg(&mut cursor).unwrap(), None);
    }

    #[test]
    fn oversize_claimed_length_is_rejected_before_allocating() {
        let len = (u32::try_from(MAX_MSG).unwrap() + 1).to_le_bytes();
        let buf = [1u8, len[0], len[1], len[2], len[3]];
        let mut cursor = &buf[..];
        let err = read_msg(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn eof_mid_message_is_error() {
        let buf = [1u8, 8, 0, 0, 0, 1, 2, 3];
        let mut cursor = &buf[..];
        assert!(read_msg(&mut cursor).is_err());
    }
}
