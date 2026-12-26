// Only local configuration accepts patterns. The wire protocol always names a
// single concrete service. Match the complete, escaped systemd name as ASCII.
pub(crate) fn valid(pattern: &str, allow_template: bool) -> bool {
    let mut name = pattern.replace(['*', '?'], "x");
    if pattern.ends_with('*') {
        name.push_str(".service");
    }
    super::service_name(&name, allow_template)
}

pub(crate) fn any(patterns: &[String], unit: &str) -> bool {
    patterns
        .iter()
        .any(|pattern| matches(pattern.as_bytes(), unit.as_bytes()))
}

fn matches(pattern: &[u8], unit: &[u8]) -> bool {
    // On mismatch extend only the most recent star, without recursion.
    let (mut p, mut u) = (0, 0);
    let mut star = None;
    while u < unit.len() {
        match pattern.get(p) {
            Some(b'*') => {
                p += 1;
                star = Some((p, u));
            }
            Some(byte) if *byte == b'?' || *byte == unit[u] => {
                p += 1;
                u += 1;
            }
            _ => {
                let Some((next, end)) = star.as_mut() else {
                    return false;
                };
                *end += 1;
                p = *next;
                u = *end;
            }
        }
    }
    pattern[p..].iter().all(|&byte| byte == b'*')
}
