//! Random tokens and constant-time comparison (webhook authentication).

/// Shortest token accepted (characters).
pub const MIN_TOKEN: usize = 16;

/// 32 lower-case hex characters (128 bits) from the system's random source.
pub fn random_token() -> String {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).expect("system random source");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Equal without an early exit (the length is not secret).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Why a token cannot be used (English).
pub fn token_issue(t: &str) -> Option<&'static str> {
    if t.chars().count() < MIN_TOKEN {
        Some("the webhook token needs at least 16 characters")
    } else if !t.chars().all(|c| c.is_ascii_graphic()) {
        Some("the webhook token may only contain printable ASCII without spaces")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tokens() {
        let a = super::random_token();
        assert_eq!(a.len(), 32);
        assert_ne!(a, super::random_token());
        assert!(super::token_issue(&a).is_none());
        assert!(super::token_issue("short").is_some());
        assert!(super::token_issue("has a space in it!!").is_some());
        assert!(super::ct_eq(b"abc", b"abc") && !super::ct_eq(b"abc", b"abd") && !super::ct_eq(b"a", b"ab"));
    }
}
