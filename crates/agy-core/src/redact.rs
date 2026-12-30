/// Redacts common credential patterns (JWTs, API keys) and user home path prefixes
/// before logging or displaying error/diagnostic text.
pub fn redact_sensitive(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let rest = &input[i..];

        // Redact `/home/<user>` or `/Users/<user>`
        if let Some(prefix) = ["/home/", "/Users/"].iter().find(|p| rest.starts_with(**p)) {
            out.push_str(prefix);
            out.push_str("<user>");
            i += prefix.len();
            while i < bytes.len()
                && !matches!(
                    bytes[i],
                    b'/' | b'\\' | b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\''
                )
            {
                i += 1;
            }
            continue;
        }

        // Redact JWTs (`eyJ...`) and common secret prefixes.
        if let Some(matched) = match_secret_prefix(rest) {
            out.push_str("[REDACTED]");
            i += matched;
            continue;
        }

        let ch = rest.chars().next().expect("non-empty slice");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn match_secret_prefix(rest: &str) -> Option<usize> {
    if rest.starts_with("eyJ") {
        let len = scan_token_chars(rest);
        if len >= 20 && rest[..len].contains('.') {
            return Some(len);
        }
    }
    for prefix in ["sk-", "pk-", "api_", "key_", "secret_"] {
        if rest.starts_with(prefix) {
            let len = scan_token_chars(rest);
            if len >= prefix.len() + 8 {
                return Some(len);
            }
        }
    }
    None
}

fn scan_token_chars(s: &str) -> usize {
    s.bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.'))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_keys_jwts_and_home_paths() {
        let sample = "path=/home/alice/.gemini err=sk-1234567890abcdef jwt=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig";
        let redacted = redact_sensitive(sample);
        assert!(!redacted.contains("alice"));
        assert!(!redacted.contains("sk-1234567890abcdef"));
        assert!(!redacted.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(redacted.contains("/home/<user>/.gemini"));
        assert!(redacted.contains("[REDACTED]"));
    }
}
