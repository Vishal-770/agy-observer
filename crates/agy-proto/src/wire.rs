use thiserror::Error;

/// Year 2000-01-01T00:00:00Z in seconds.
const MIN_PLAUSIBLE_EPOCH_SEC: u64 = 946_684_800;
/// Year 2100-01-01T00:00:00Z in seconds.
const MAX_PLAUSIBLE_EPOCH_SEC: u64 = 4_102_444_800;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProtoError {
    #[error("varint exceeded 10 bytes")]
    OverlongVarint,
    #[error("unexpected end of protobuf buffer")]
    UnexpectedEof,
    #[error("invalid wire type: {0}")]
    InvalidWireType(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireValue<'a> {
    Varint(u64),
    Fixed64(&'a [u8]),
    Bytes(&'a [u8]),
    Fixed32(&'a [u8]),
}

/// Decodes a base-128 protobuf varint (max 10 bytes / 64 bits).
pub fn decode_varint(buf: &[u8], pos: &mut usize) -> Result<u64, ProtoError> {
    let mut val: u64 = 0;
    let mut shift: u32 = 0;
    let mut count: u32 = 0;

    while *pos < buf.len() {
        let byte = buf[*pos];
        *pos += 1;
        count += 1;
        if count > 10 || shift >= 70 {
            return Err(ProtoError::OverlongVarint);
        }
        val |= u64::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
    }

    Err(ProtoError::UnexpectedEof)
}

/// Parses raw protobuf wire bytes into `(field_number, WireValue)` pairs.
/// On corrupt/overlong varint or unknown wire type, stops cleanly while keeping
/// all fields decoded so far (partial recovery).
pub fn parse_fields(buf: &[u8]) -> Vec<(u32, WireValue<'_>)> {
    let mut out = Vec::new();
    let mut pos = 0;
    let len = buf.len();

    while pos < len {
        let Ok(tag) = decode_varint(buf, &mut pos) else {
            break;
        };
        let wire_type = (tag & 0x7) as u8;
        let field_num = (tag >> 3) as u32;
        if field_num == 0 {
            break;
        }

        match wire_type {
            0 => match decode_varint(buf, &mut pos) {
                Ok(v) => out.push((field_num, WireValue::Varint(v))),
                Err(_) => break,
            },
            1 => {
                if pos + 8 > len {
                    break;
                }
                out.push((field_num, WireValue::Fixed64(&buf[pos..pos + 8])));
                pos += 8;
            }
            2 => {
                let Ok(sub_len) = decode_varint(buf, &mut pos) else {
                    break;
                };
                let Ok(sub_len_usize) = usize::try_from(sub_len) else {
                    break;
                };
                if pos.saturating_add(sub_len_usize) > len {
                    break;
                }
                out.push((field_num, WireValue::Bytes(&buf[pos..pos + sub_len_usize])));
                pos += sub_len_usize;
            }
            5 => {
                if pos + 4 > len {
                    break;
                }
                out.push((field_num, WireValue::Fixed32(&buf[pos..pos + 4])));
                pos += 4;
            }
            _ => break,
        }
    }

    out
}

/// Parses a `google.protobuf.Timestamp { 1: seconds, 2: nanos }` message into epoch ms.
/// Rejects timestamps outside `[2000-01-01, 2100-01-01]`.
pub fn parse_timestamp_ms(buf: &[u8]) -> Option<i64> {
    let mut seconds: Option<u64> = None;
    let mut nanos: u64 = 0;

    for (fnum, val) in parse_fields(buf) {
        match (fnum, val) {
            (1, WireValue::Varint(s)) => seconds = Some(s),
            (2, WireValue::Varint(n)) => nanos = n,
            _ => {}
        }
    }

    let sec = seconds?;
    if !(MIN_PLAUSIBLE_EPOCH_SEC..=MAX_PLAUSIBLE_EPOCH_SEC).contains(&sec) {
        return None;
    }
    let extra_ms = (nanos.min(999_999_999)) / 1_000_000;
    let ms = (sec as i64)
        .checked_mul(1000)?
        .checked_add(extra_ms as i64)?;
    Some(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    #[test]
    fn rejects_overlong_varint() {
        let mut bad = vec![0x80u8; 11];
        bad.push(0x01);
        let mut pos = 0;
        assert_eq!(
            decode_varint(&bad, &mut pos),
            Err(ProtoError::OverlongVarint)
        );
    }

    #[test]
    fn partial_recovery_preserves_clean_fields() {
        let mut buf = Vec::new();
        // field 2 = 42
        encode_varint(2 << 3, &mut buf);
        encode_varint(42, &mut buf);
        // field 3 = wire type 6 (invalid) -> stops cleanly
        encode_varint((3 << 3) | 6, &mut buf);
        // trailing garbage
        buf.extend_from_slice(&[0xff, 0xff]);

        let fields = parse_fields(&buf);
        assert_eq!(fields, vec![(2, WireValue::Varint(42))]);
    }

    #[test]
    fn parses_valid_and_rejects_implausible_timestamps() {
        let mut ts_ok = Vec::new();
        encode_varint(1 << 3, &mut ts_ok);
        encode_varint(1_767_225_600, &mut ts_ok); // 2026-01-01T00:00:00Z
        encode_varint(2 << 3, &mut ts_ok);
        encode_varint(500_000_000, &mut ts_ok);
        assert_eq!(parse_timestamp_ms(&ts_ok), Some(1_767_225_600_500));

        // Epoch 0 rejected
        let mut ts_zero = Vec::new();
        encode_varint(1 << 3, &mut ts_zero);
        encode_varint(0, &mut ts_zero);
        assert_eq!(parse_timestamp_ms(&ts_zero), None);
    }
}
