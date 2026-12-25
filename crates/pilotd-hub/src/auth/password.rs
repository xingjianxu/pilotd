use subtle::ConstantTimeEq;

const FIXED_WEB_PASSWORD: &[u8] = b"1";

pub fn verify_web_password(candidate: &str) -> bool {
    candidate.as_bytes().ct_eq(FIXED_WEB_PASSWORD).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_fixed_password_one() {
        assert!(verify_web_password("1"));
        assert!(!verify_web_password(""));
        assert!(!verify_web_password("12"));
        assert!(!verify_web_password(" 1"));
    }
}
