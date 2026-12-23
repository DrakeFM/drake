use std::io::{self, Read, Write};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn frame_len(payload: &[u8]) -> io::Result<u32> {
    payload
        .len()
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "payload exceeds u32"))
}

fn checked_payload(payload: Vec<u8>, len: usize) -> io::Result<Vec<u8>> {
    if payload.len() != len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("message cut short: {} of {len} bytes", payload.len()),
        ));
    }
    Ok(payload)
}

pub(crate) fn write_msg(w: &mut impl Write, tag: u8, payload: &[u8]) -> io::Result<()> {
    let len = frame_len(payload)?;
    w.write_all(&[tag])?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()
}

pub(crate) fn read_msg(r: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut tag = [0u8; 1];
    // `read_exact` below retries `EINTR` itself; the single tag read must too.
    let n = loop {
        match r.read(&mut tag) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            other => break other?,
        }
    };
    match n {
        0 => return Ok(None),
        1 => {}
        _ => unreachable!("read into a 1-byte buffer returns 0 or 1"),
    }
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf);
    let mut payload = Vec::new();
    r.take(u64::from(len)).read_to_end(&mut payload)?;
    Ok(Some((tag[0], checked_payload(payload, len as usize)?)))
}

pub(crate) async fn write_msg_async(
    w: &mut (impl AsyncWriteExt + Unpin),
    tag: u8,
    payload: &[u8],
) -> io::Result<()> {
    let len = frame_len(payload)?;
    w.write_all(&[tag]).await?;
    w.write_all(&len.to_le_bytes()).await?;
    w.write_all(payload).await?;
    w.flush().await
}

pub(crate) async fn read_msg_async(
    r: &mut (impl AsyncReadExt + Unpin),
) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut tag = [0u8; 1];
    match r.read(&mut tag).await? {
        0 => return Ok(None),
        1 => {}
        _ => unreachable!("read into a 1-byte buffer returns 0 or 1"),
    }
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).await?;
    let len = u32::from_le_bytes(len_buf);
    let mut payload = Vec::new();
    r.take(u64::from(len)).read_to_end(&mut payload).await?;
    Ok(Some((tag[0], checked_payload(payload, len as usize)?)))
}

/// Splits `[tag][u32 le length][payload]` frames off a byte stream fed in
/// arbitrary chunks. Feeding it from plain reads keeps a reader cancel-safe:
/// the bytes of a partly received frame stay here, so a pump can stop reading
/// at any point and hand them on as its tail.
#[derive(Debug, Default)]
pub(crate) struct FrameDecoder {
    buf: Vec<u8>,
}

impl FrameDecoder {
    pub(crate) fn with_tail(tail: Vec<u8>) -> Self {
        Self { buf: tail }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole frame, if one has arrived.
    pub(crate) fn next(&mut self) -> io::Result<Option<(u8, Vec<u8>)>> {
        let Some(header) = self.buf.get(..5) else {
            return Ok(None);
        };
        let tag = header[0];
        let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);
        let len = usize::try_from(len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame length overflows"))?;
        let end = len
            .checked_add(5)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "frame length overflows"))?;
        if self.buf.len() < end {
            return Ok(None);
        }
        let payload = self.buf[5..end].to_vec();
        self.buf.drain(..end);
        Ok(Some((tag, payload)))
    }

    /// Bytes of a frame not yet complete.
    pub(crate) fn tail(&self) -> &[u8] {
        &self.buf
    }

    /// End of stream: an error if it cut a frame short.
    pub(crate) fn finish(&self) -> io::Result<()> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("message cut short: {} bytes of a frame", self.buf.len()),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_decoder_resumes_from_any_split_and_hands_on_its_tail() {
        let mut stream = Vec::new();
        write_msg(&mut stream, 7, b"payload").unwrap();
        write_msg(&mut stream, 8, b"").unwrap();
        write_msg(&mut stream, 9, &[0xA5; 300]).unwrap();
        for split in 0..stream.len() {
            let mut first = FrameDecoder::default();
            first.push(&stream[..split]);
            let mut got = Vec::new();
            while let Some(frame) = first.next().unwrap() {
                got.push(frame);
            }
            // The tail resumes the decode in a fresh decoder, as a hand-over does.
            let mut second = FrameDecoder::with_tail(first.tail().to_vec());
            second.push(&stream[split..]);
            while let Some(frame) = second.next().unwrap() {
                got.push(frame);
            }
            second.finish().unwrap();
            assert_eq!(
                got,
                vec![
                    (7, b"payload".to_vec()),
                    (8, Vec::new()),
                    (9, vec![0xA5; 300])
                ],
                "split at {split}"
            );
        }
        let mut cut = FrameDecoder::default();
        cut.push(&stream[..3]);
        assert_eq!(cut.next().unwrap(), None);
        assert_eq!(
            cut.finish().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn interrupted_tag_read_is_retried() {
        struct InterruptOnce {
            interrupted: bool,
            inner: std::io::Cursor<Vec<u8>>,
        }
        impl Read for InterruptOnce {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                Read::read(&mut self.inner, buf)
            }
        }
        let mut bytes = Vec::new();
        write_msg(&mut bytes, 7, b"payload").unwrap();
        let mut r = InterruptOnce {
            interrupted: false,
            inner: std::io::Cursor::new(bytes),
        };
        assert_eq!(read_msg(&mut r).unwrap(), Some((7, b"payload".to_vec())));
    }

    const READ_LIMIT: usize = 1 << 20;

    struct BoundedReads<'a>(&'a [u8], usize);

    fn bounded(data: &[u8]) -> BoundedReads<'_> {
        BoundedReads(data, READ_LIMIT)
    }

    fn unbounded(data: &[u8]) -> BoundedReads<'_> {
        BoundedReads(data, usize::MAX)
    }

    impl Read for BoundedReads<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            assert!(
                buf.len() <= self.1,
                "reader handed a {}-byte buffer",
                buf.len()
            );
            Read::read(&mut self.0, buf)
        }
    }

    impl tokio::io::AsyncRead for BoundedReads<'_> {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            assert!(
                buf.remaining() <= self.1,
                "reader handed a {}-byte buffer",
                buf.remaining()
            );
            let n = Read::read(&mut self.0, buf.initialize_unfilled())?;
            buf.advance(n);
            std::task::Poll::Ready(Ok(()))
        }
    }

    fn header(tag: u8, len: u32) -> Vec<u8> {
        let mut out = vec![tag];
        out.extend_from_slice(&len.to_le_bytes());
        out
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn round_trip_and_clean_eof() {
        let mut buf = Vec::new();
        write_msg(&mut buf, 7, b"payload").unwrap();
        write_msg(&mut buf, 8, b"").unwrap();
        let mut r = bounded(&buf);
        assert_eq!(read_msg(&mut r).unwrap(), Some((7, b"payload".to_vec())));
        assert_eq!(read_msg(&mut r).unwrap(), Some((8, Vec::new())));
        assert_eq!(read_msg(&mut r).unwrap(), None);

        let mut r = bounded(&buf);
        assert_eq!(
            block_on(read_msg_async(&mut r)).unwrap(),
            Some((7, b"payload".to_vec()))
        );
        assert_eq!(
            block_on(read_msg_async(&mut r)).unwrap(),
            Some((8, Vec::new()))
        );
        assert_eq!(block_on(read_msg_async(&mut r)).unwrap(), None);
    }

    #[test]
    fn claimed_length_is_not_allocated_up_front() {
        let mut stream = header(1, u32::MAX);
        stream.extend_from_slice(b"short");
        let err = read_msg(&mut bounded(&stream)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        let err = block_on(read_msg_async(&mut bounded(&stream))).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn large_payload_round_trips() {
        let payload = vec![0xA5u8; 3 * READ_LIMIT + 17];
        let mut buf = Vec::new();
        write_msg(&mut buf, 2, &payload).unwrap();
        assert_eq!(
            read_msg(&mut unbounded(&buf)).unwrap(),
            Some((2, payload.clone()))
        );
        assert_eq!(
            block_on(read_msg_async(&mut unbounded(&buf))).unwrap(),
            Some((2, payload))
        );
    }

    #[test]
    fn truncated_header_is_an_error() {
        let stream = &header(1, 4)[..3];
        assert_eq!(
            read_msg(&mut bounded(stream)).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            block_on(read_msg_async(&mut bounded(stream)))
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
