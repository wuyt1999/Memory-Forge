//! Bounded, literal known_hosts subset shared by the desktop and worker.
//! The webview receives only a fingerprint and count, never trust authority.
use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
    Engine,
};
use memory_forge_ssh_profile::normalize_host;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const MAX_BYTES: usize = 1024 * 1024;
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Failure {
    Unknown,
    Conflict,
    Revoked,
    Unsupported,
    Invalid,
    Limit,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct Match {
    pub fingerprint: String,
    pub count: usize,
    #[serde(skip)]
    pub digest: [u8; 32],
    #[serde(skip)]
    pub public_key: String,
}

pub fn key_hash(text: &str) -> Result<[u8; 32], Failure> {
    let encoded = text
        .strip_prefix("ssh-ed25519 ")
        .ok_or(Failure::Unsupported)?;
    if encoded.len() != 68 {
        return Err(Failure::Invalid);
    }
    let bytes = STANDARD.decode(encoded).map_err(|_| Failure::Invalid)?;
    let key = bytes
        .strip_prefix(b"\0\0\0\x0bssh-ed25519\0\0\0\x20")
        .ok_or(Failure::Invalid)?;
    if key.len() != 32 || key.iter().all(|&b| b == 0) {
        return Err(Failure::Invalid);
    }
    Ok(Sha256::digest(bytes).into())
}

fn literal(token: &str, host: &str, port: u16) -> Result<bool, Failure> {
    if token.contains(['|', '*', '?', '!']) {
        return Err(Failure::Unsupported);
    }
    let (name, p) = if let Some(s) = token.strip_prefix('[') {
        let (name, number) = s.split_once("]:").ok_or(Failure::Invalid)?;
        let p = number.parse::<u16>().map_err(|_| Failure::Invalid)?;
        if p == 0 || number != p.to_string() {
            return Err(Failure::Invalid);
        }
        // OpenSSH uses a bare host at the default port. Never promote a
        // bracketed :22 entry into a positive match.
        if p == 22 {
            return Err(Failure::Unsupported);
        }
        (name, p)
    } else {
        (token, 22)
    };
    let canonical = normalize_host(name).ok_or(Failure::Unsupported)?;
    Ok(p == port && canonical == host)
}

pub fn inspect(text: &str, host: &str, port: u16) -> Result<Match, Failure> {
    if text.len() > MAX_BYTES {
        return Err(Failure::Limit);
    }
    let host = normalize_host(host)
        .filter(|_| port != 0)
        .ok_or(Failure::Invalid)?;
    let mut matched = None;
    let mut public_key = String::new();
    let mut count = 0;
    let mut revoked = HashSet::new();
    let mut conflict = false;
    let mut unsupported = false;
    for (index, line) in text.lines().enumerate() {
        if index >= 8192 || line.len() > 16384 {
            return Err(Failure::Limit);
        }
        if line.chars().any(|c| c.is_control() && c != '\t') {
            return Err(Failure::Invalid);
        }
        let mut fields = line.split_ascii_whitespace();
        let Some(first) = fields.next() else { continue };
        if first.starts_with('#') {
            continue;
        }
        let (marker, names) = match first {
            "@revoked" | "@cert-authority" => (first, fields.next().ok_or(Failure::Invalid)?),
            s if s.starts_with('@') => return Err(Failure::Unsupported),
            _ => ("", first),
        };
        let mut applies = false;
        for name in names.split(',') {
            if marker == "@revoked" && name == "*" {
                continue;
            }
            applies |= literal(name, &host, port)?;
        }
        let alg = fields.next().ok_or(Failure::Invalid)?;
        let body = fields.next().ok_or(Failure::Invalid)?;
        if alg != "ssh-ed25519" || marker == "@cert-authority" {
            unsupported |= applies;
            continue;
        }
        if !applies && marker != "@revoked" {
            continue;
        }
        let digest = key_hash(&format!("{alg} {body}"))?;
        if marker == "@revoked" {
            if applies {
                return Err(Failure::Revoked);
            }
            revoked.insert(digest);
        } else {
            conflict |= matched.is_some_and(|old| old != digest);
            matched = Some(digest);
            public_key = format!("{alg} {body}");
            count += 1;
        }
    }
    if conflict {
        return Err(Failure::Conflict);
    }
    if unsupported {
        return Err(Failure::Unsupported);
    }
    let digest = matched.ok_or(Failure::Unknown)?;
    if revoked.contains(&digest) {
        return Err(Failure::Revoked);
    }
    Ok(Match {
        fingerprint: format!("SHA256:{}", STANDARD_NO_PAD.encode(digest)),
        count,
        digest,
        public_key,
    })
}
