#![forbid(unsafe_code)]
use memory_forge_helper_package::{digest, fingerprint, Error, Package, Result, TARGET};
use std::{
    fs::{create_dir_all, File},
    io::{Read, Write},
    path::PathBuf,
};

fn checked(path: &std::path::Path, directory: bool) -> Result<std::fs::Metadata> {
    let meta = path.symlink_metadata()?;
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0 {
        return Err(Error::Unsafe);
    }
    if meta.is_symlink() || (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(Error::Unsafe);
    }
    Ok(meta)
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let version = args
        .next()
        .and_then(|v| v.into_string().ok())
        .ok_or(Error::Version)?;
    if args.next().is_some() {
        return Err(Error::Invalid);
    }
    let release = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../remote-helper/target")
        .join(TARGET)
        .join("release");
    checked(&release, true)?;
    let source = release.join("mf-helper");
    checked(&source, false)?;
    let package = Package::build(&version, File::open(source)?)?;
    let bytes = package.encode()?;
    let pin = digest(&bytes);
    let root = release.join("packages");
    create_dir_all(&root)?;
    checked(&root, true)?;
    let path = root.join(format!(
        "mf-helper-{}-{}.mfpack",
        package.manifest().version,
        fingerprint(&bytes)
    ));
    let mut tmp = tempfile::NamedTempFile::new_in(&root)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    match tmp.persist_noclobber(&path) {
        Ok(_) => {}
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(Error::Storage),
    }
    if checked(&path, false)?.len() != bytes.len() as u64 {
        return Err(Error::Integrity);
    }
    let mut stored = Vec::new();
    File::open(&path)?
        .take(bytes.len() as u64 + 1)
        .read_to_end(&mut stored)?;
    let verified = Package::verify(&stored, pin)?;
    println!(
        "{}",
        serde_json::to_string(verified.manifest()).map_err(|_| Error::Invalid)?
    );
    println!("Package SHA-256 {}", fingerprint(&bytes));
    println!("{}", path.canonicalize()?.display());
    Ok(())
}
