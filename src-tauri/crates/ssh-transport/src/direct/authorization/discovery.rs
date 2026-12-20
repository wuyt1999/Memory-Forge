//! Read only the public evidence for a saved identity. Never call SSH.
use super::Material;
use crate::{
    known_hosts::{self, Failure},
    Error, Result,
};
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub struct Evidence {
    pub host: String,
    pub public: String,
    pub host_fingerprint: String,
    pub user_fingerprint: String,
}

fn public_file(path: &Path, limit: usize) -> Result<String> {
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|f| f.take((limit + 1) as u64).read_to_string(&mut text))
        .map_err(|_| Error::HostVerification)?;
    if text.len() > limit {
        return Err(Error::Limit);
    }
    Ok(text)
}

fn evidence_error(error: Failure) -> Error {
    match error {
        Failure::Revoked => Error::TrustRevoked,
        Failure::Unsupported => Error::TrustUnsupported,
        Failure::Conflict => Error::HostKeyChanged,
        Failure::Unknown => Error::HostUnknown,
        Failure::Limit => Error::Limit,
        Failure::Invalid => Error::HostVerification,
    }
}

pub fn discover(host: &str, port: u16, identity: &Path, known: &Path) -> Result<Evidence> {
    if identity
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pub"))
    {
        return Err(Error::Authentication);
    }
    let mut sidecar = identity.as_os_str().to_owned();
    sidecar.push(".pub");
    let path = PathBuf::from(sidecar);
    // Metadata-only handle. Reject same-file aliases before reading either public file.
    let private = Material::capture(identity).map_err(|_| Error::UnsafePath)?;
    let user = Material::external(&path).map_err(|_| Error::PublicMissing)?;
    let source = Material::external(known).map_err(|_| Error::HostUnknown)?;
    if private.1.same_file(&user.1) || private.1.same_file(&source.1) || user.1.same_file(&source.1)
    {
        return Err(Error::UnsafePath);
    }
    let matched = known_hosts::inspect(&public_file(known, known_hosts::MAX_BYTES)?, host, port)
        .map_err(evidence_error)?;
    let text = public_file(&path, 1024)?;
    let public = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    if public.chars().any(char::is_control) {
        return Err(Error::Authentication);
    }
    let key = public.splitn(3, ' ').take(2).collect::<Vec<_>>().join(" ");
    let digest = known_hosts::key_hash(&key).map_err(|_| Error::Authentication)?;
    if digest == matched.digest {
        return Err(Error::Authentication);
    }
    for file in [private, user, source] {
        file.check().map_err(|_| Error::UnsafePath)?;
    }
    Ok(Evidence {
        host: matched.public_key,
        public: public.to_owned(),
        host_fingerprint: matched.fingerprint,
        user_fingerprint: format!("SHA256:{}", STANDARD_NO_PAD.encode(digest)),
    })
}

// Agent identities come from the local OpenSSH client. Drop comments and
// unsupported algorithms; never send key material across the desktop IPC.
pub fn agent_keys(host: &str, port: u16, known: &Path, listing: &str) -> Result<Vec<Evidence>> {
    let source = Material::external(known).map_err(|_| Error::HostUnknown)?;
    let matched = known_hosts::inspect(&public_file(known, known_hosts::MAX_BYTES)?, host, port)
        .map_err(evidence_error)?;
    source.check().map_err(|_| Error::UnsafePath)?;
    let mut pairs = Vec::new();
    for (digest, public) in parse_agent(listing)? {
        if digest != matched.digest {
            pairs.push(Evidence {
                host: matched.public_key.clone(),
                host_fingerprint: matched.fingerprint.clone(),
                user_fingerprint: format!("SHA256:{}", STANDARD_NO_PAD.encode(digest)),
                public,
            });
        }
    }
    if pairs.is_empty() {
        return Err(Error::Authentication);
    }
    Ok(pairs)
}

fn parse_agent(listing: &str) -> Result<Vec<([u8; 32], String)>> {
    if listing.len() > 65536 {
        return Err(Error::Limit);
    }
    let mut keys = Vec::new();
    for line in listing.lines() {
        let key = line
            .split_ascii_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        if let Ok(hash) = known_hosts::key_hash(&key) {
            if !keys.iter().any(|(prior, _)| *prior == hash) {
                keys.push((hash, key));
            }
        }
    }
    if keys.is_empty() {
        return Err(Error::Authentication);
    }
    Ok(keys)
}

#[test]
fn agent_filters_duplicates_comments_and_unsupported_keys() {
    use base64::engine::general_purpose::STANDARD;
    let key = |byte| {
        let mut wire = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
        wire.extend([byte; 32]);
        format!("ssh-ed25519 {}", STANDARD.encode(wire))
    };
    let (a, b) = (key(1u8), key(2u8));
    assert!(parse_agent("").is_err());
    assert!(parse_agent("ssh-rsa bad").is_err());
    assert!(parse_agent(&"a".repeat(65537)).is_err());
    let keys = parse_agent(&format!("{a} name\r\n{a}\nssh-rsa abc\n{b} other")).unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(
        (keys[0].1.as_str(), keys[1].1.as_str()),
        (a.as_str(), b.as_str())
    );
}
