//! Validation shared by local profile storage and the independent SSH transport.
//! No filesystem, networking, configuration lookup or shell expansion.
#![forbid(unsafe_code)]

pub fn valid_alias(alias: &str) -> bool {
    alias.len() <= 255
        && alias
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

pub fn valid_component(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name.len() <= 255
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

pub fn valid_absolute(path: &str) -> bool {
    path.len() <= 4096
        && path
            .strip_prefix('/')
            .is_some_and(|p| p.split('/').all(valid_component))
}

pub fn valid_home(home: &str) -> bool {
    home.len() <= 4096 - "/sessions".len() && valid_absolute(home)
}

/// Direct targets are literal endpoints, never SSH aliases or option strings.
pub fn normalize_host(value: &str) -> Option<String> {
    if let Ok(ip) = value.parse::<std::net::IpAddr>() {
        return Some(ip.to_string());
    }
    if value.len() > 253 || value.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let valid = value.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    valid.then(|| value.to_ascii_lowercase())
}

pub fn valid_login(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 64
        && !user.starts_with('-')
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
