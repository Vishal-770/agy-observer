use std::fmt;

/// Wrapper for sensitive tokens (e.g. CSRF secrets) that ALWAYS prints `[REDACTED]`
/// in `Debug` and `Display` so credentials can never leak into logs or error reports.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretToken(String);

impl SecretToken {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_display_redact_secret() {
        let tok = SecretToken::new("csrf-super-secret-xyz-123");
        let dbg = format!("{tok:?}");
        let disp = format!("{tok}");
        assert_eq!(dbg, "[REDACTED]");
        assert_eq!(disp, "[REDACTED]");
        assert!(!dbg.contains("csrf-super-secret"));
        assert_eq!(tok.expose(), "csrf-super-secret-xyz-123");
    }
}
