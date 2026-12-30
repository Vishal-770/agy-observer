/// Encodes a Connect server-streaming frame:
/// `[flags: 1 byte][length: u32 big-endian][payload]`.
pub fn encode_connect_frame(flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(flags);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Decodes one Connect frame from the front of `buf`.
/// Returns `Some((flags, payload, bytes_consumed))` if a complete frame is available.
pub fn decode_connect_frame(buf: &[u8]) -> Option<(u8, &[u8], usize)> {
    if buf.len() < 5 {
        return None;
    }
    let flags = buf[0];
    let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
    let total = 5usize.checked_add(len)?;
    if buf.len() < total {
        return None;
    }
    Some((flags, &buf[5..total], total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_frame_roundtrip() {
        let frame = encode_connect_frame(0x00, br#"{}"#);
        assert_eq!(frame, [0x00, 0x00, 0x00, 0x00, 0x02, b'{', b'}']);
        let (flags, payload, consumed) = decode_connect_frame(&frame).unwrap();
        assert_eq!(flags, 0x00);
        assert_eq!(payload, br#"{}"#);
        assert_eq!(consumed, 7);
        assert!(decode_connect_frame(&frame[..6]).is_none());
    }
}
