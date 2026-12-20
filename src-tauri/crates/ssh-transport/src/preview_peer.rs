//! Closed, in-memory SFTP v3 sample for the desktop rehearsal. No filesystem or sockets.
use std::io::{self, Read, Write};

const HOME: &str = "/preview";

const FILE: &str = "offline.jsonl";
const DATA: &[u8] =
    br#"{"payload":{"type":"session_meta","id":"offline-preview","cwd":"/preview/sample"}}
{"payload":{"type":"user_message","message":"Offline sample - no SSH connection"}}
"#;

fn number(out: &mut Vec<u8>, v: u32) {
    out.extend(v.to_be_bytes());
}
fn field(out: &mut Vec<u8>, v: &[u8]) {
    number(out, v.len() as u32);
    out.extend(v);
}
fn attrs(out: &mut Vec<u8>, file: bool) {
    number(out, 13);
    out.extend((if file { DATA.len() as u64 } else { 0 }).to_be_bytes());
    number(out, if file { 0o100444 } else { 0o40555 });
    number(out, 1700000000);
    number(out, 1700000000);
}
fn name(out: &mut Vec<u8>, path: &str, file: bool) {
    number(out, 1);
    field(out, path.as_bytes());
    field(out, b"");
    attrs(out, file);
}
fn status(out: &mut Vec<u8>, code: u32) {
    out[0] = 101;
    number(out, code);
    field(out, b"");
    field(out, b"");
}

fn reply(packet: &[u8], listed: &mut bool, root: &str) -> Option<Vec<u8>> {
    let mut out = packet.get(..5)?.to_vec();
    if packet[0] == 1 {
        return Some(vec![2, 0, 0, 0, 3]);
    }
    let len = u32::from_be_bytes(packet.get(5..9)?.try_into().ok()?) as usize;
    let arg = std::str::from_utf8(packet.get(9..9 + len)?).ok()?;
    let file = arg == format!("{root}/{FILE}");
    let dir = arg == root
        || root
            .strip_prefix(arg)
            .is_some_and(|tail| tail.starts_with('/'));
    match packet[0] {
        16 if dir || file || arg == "." => {
            out[0] = 104;
            name(&mut out, if arg == "." { HOME } else { arg }, file);
        }
        7 if file || dir => {
            out[0] = 105;
            attrs(&mut out, file);
        }
        8 if arg == "f" => {
            out[0] = 105;
            attrs(&mut out, true);
        }
        11 if arg == root => {
            *listed = false;
            out[0] = 102;
            field(&mut out, b"d");
        }
        12 if arg == "d" && !*listed => {
            *listed = true;
            out[0] = 104;
            name(&mut out, FILE, true);
        }
        12 if arg == "d" => status(&mut out, 1),
        3 if file && packet.get(9 + len..13 + len)? == 1u32.to_be_bytes() => {
            out[0] = 102;
            field(&mut out, b"f");
        }
        5 if arg == "f" => {
            let start =
                usize::try_from(u64::from_be_bytes(packet.get(10..18)?.try_into().ok()?)).ok()?;
            let n = u32::from_be_bytes(packet.get(18..22)?.try_into().ok()?) as usize;
            if start >= DATA.len() {
                status(&mut out, 1);
            } else {
                out[0] = 103;
                field(
                    &mut out,
                    &DATA[start..start.saturating_add(n).min(DATA.len())],
                );
            }
        }
        4 if matches!(arg, "d" | "f") => status(&mut out, 0),
        _ => status(&mut out, 3),
    }
    Some(out)
}

pub fn serve() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let home = std::env::var("MF_SAMPLE_HOME").unwrap_or_default();
    if !memory_forge_ssh_profile::valid_home(&home) {
        return Ok(());
    }
    let root = format!("{home}/sessions");
    let mut listed = false;
    let mut size = [0; 4];
    while input.read_exact(&mut size).is_ok() {
        let n = u32::from_be_bytes(size) as usize;
        if !(5..=8192).contains(&n) {
            break;
        }
        let mut buf = vec![0; n];
        input.read_exact(&mut buf)?;
        let Some(out) = reply(&buf, &mut listed, &root) else {
            break;
        };
        output.write_all(&(out.len() as u32).to_be_bytes())?;
        output.write_all(&out)?;
        output.flush()?;
    }
    Ok(())
}
