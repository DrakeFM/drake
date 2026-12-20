const HEADER: usize = std::mem::size_of::<u64>();

pub fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn unframe(input: &[u8]) -> Result<&[u8], String> {
    let (header, payload) = input
        .split_first_chunk::<HEADER>()
        .ok_or_else(|| "request cut short: no complete header".to_string())?;
    let announced = usize::try_from(u64::from_le_bytes(*header))
        .map_err(|_| "request length out of range".to_string())?;
    if payload.len() != announced {
        return Err(format!(
            "request cut short or overlong: {} of {announced} bytes",
            payload.len()
        ));
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_complete_frame_is_accepted() {
        let payload = b"pin\0/b/bookmarks\0\0/a\0/b\0";
        let framed = frame(payload);
        assert_eq!(unframe(&framed), Ok(&payload[..]));
        for cut in 0..framed.len() {
            assert!(
                unframe(&framed[..cut]).is_err(),
                "prefix of {cut} bytes accepted"
            );
        }
        let mut longer = framed.clone();
        longer.push(0);
        assert!(unframe(&longer).is_err());
    }

    #[test]
    fn an_empty_payload_frames() {
        assert_eq!(unframe(&frame(b"")), Ok(&b""[..]));
    }
}
