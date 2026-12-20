//! Check the artifact topology without executing any target code.
use super::{Error, Result};

fn word<const N: usize>(b: &[u8], at: usize) -> Result<[u8; N]> {
    b.get(at..)
        .and_then(|s| s.get(..N))
        .and_then(|s| s.try_into().ok())
        .ok_or(Error::Invalid)
}
fn u16_at(b: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(word(b, at)?))
}
fn u64_at(b: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(word(b, at)?))
}

pub(super) fn check(b: &[u8]) -> Result<()> {
    if b.get(..7) != Some(b"\x7fELF\x02\x01\x01")
        || u16_at(b, 18)? != 62
        || !matches!(u16_at(b, 16)?, 2 | 3)
        || u16_at(b, 52)? != 64
        || u16_at(b, 54)? != 56
    {
        return Err(Error::Platform);
    }
    let entry = u64_at(b, 24)?;
    let table = u64_at(b, 32)?;
    let count = u16_at(b, 56)? as usize;
    if entry == 0 || table < 64 || table > b.len() as u64 || !(1..=128).contains(&count) {
        return Err(Error::Invalid);
    }
    let mut executable = false;
    for i in 0..count {
        let header = word::<56>(b, table as usize + i * 56)?;
        let kind = u32::from_le_bytes(word(&header, 0)?);
        let offset = u64_at(&header, 8)?;
        let addr = u64_at(&header, 16)?;
        let size = u64_at(&header, 32)?;
        let end = offset.checked_add(size).ok_or(Error::Invalid)?;
        if end > b.len() as u64 {
            return Err(Error::Invalid);
        }
        match kind {
            1 => {
                if size > u64_at(&header, 40)? {
                    return Err(Error::Invalid);
                }
                if header[4] & 1 != 0 && entry >= addr && entry - addr < size {
                    executable = true;
                }
            }
            2 => {
                let dynamic = &b[offset as usize..end as usize];
                let (entries, tail) = dynamic.as_chunks::<16>();
                if !tail.is_empty() || entries.iter().any(|rec| rec[..8] == 1u64.to_le_bytes()) {
                    return Err(Error::Platform);
                }
            }
            3 => return Err(Error::Platform),
            _ => {}
        }
    }
    if !executable {
        return Err(Error::Invalid);
    }
    Ok(())
}
