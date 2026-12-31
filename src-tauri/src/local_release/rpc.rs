//! Minimal RFC 6455 client for the local Codex control socket. No extensions,
//! redirects or arbitrary RPC. Only accept complete, bounded JSON messages.
use super::{host, require, Result, UNSUPPORTED};
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    time::{Duration, Instant},
};
use uds_windows::UnixStream;

pub(super) struct Client {
    pub pid: u32,
    socket: BufReader<UnixStream>,
    serial: u32,
    deadline: Instant,
}

const TIMEOUT: Duration = Duration::from_secs(6);

impl Client {
    pub fn open(home: &Path, expected: Option<u32>) -> Result<Self> {
        let (stream, pid) = host::connect(home)?;
        require(expected.is_none_or(|p| p == pid))?;
        stream
            .set_write_timeout(Some(TIMEOUT))
            .map_err(|_| UNSUPPORTED)?;
        let mut client = Self {
            pid,
            socket: BufReader::new(stream),
            serial: 0,
            deadline: Instant::now() + TIMEOUT,
        };
        client.upgrade()?;
        client.call(
            "initialize",
            json!({"clientInfo":{"name":"memory_forge","version":"1"},"capabilities":{"experimentalApi":true}}),
        )?;
        client.text(&json!({"method":"initialized"}))?;
        Ok(client)
    }

    fn timeout(&self) -> Result<()> {
        let left = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(UNSUPPORTED)?;
        self.socket
            .get_ref()
            .set_read_timeout(Some(left))
            .map_err(|_| UNSUPPORTED.to_owned())
    }

    fn upgrade(&mut self) -> Result<()> {
        let mut nonce = [0; 16];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| UNSUPPORTED)?;
        let key = STANDARD.encode(nonce);
        write!(self.socket.get_mut(), "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n\r\n").map_err(|_| UNSUPPORTED)?;
        let challenge = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        let accept = STANDARD.encode(digest::digest(
            &digest::SHA1_FOR_LEGACY_USE_ONLY,
            challenge.as_bytes(),
        ));
        let mut verified = false;
        for i in 0..32 {
            self.timeout()?;
            let mut line = String::new();
            (&mut self.socket)
                .take(1024)
                .read_line(&mut line)
                .map_err(|_| UNSUPPORTED)?;
            require(line.ends_with("\r\n"))?;
            if i == 0 {
                require(line.starts_with("HTTP/1.1 101 "))?;
            }
            if line == "\r\n" {
                return require(verified);
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("sec-websocket-accept") {
                    verified = value.trim() == accept;
                }
            }
        }
        Err(UNSUPPORTED.into())
    }

    fn text(&mut self, value: &Value) -> Result<()> {
        let bytes = value.to_string();
        self.send(1, bytes.as_bytes())
    }

    fn send(&mut self, opcode: u8, bytes: &[u8]) -> Result<()> {
        let len = u16::try_from(bytes.len()).map_err(|_| UNSUPPORTED)?;
        let mut out = vec![0x80 | opcode];
        if len < 126 {
            out.push(0x80 | len as u8);
        } else {
            out.push(0xfe);
            out.extend(len.to_be_bytes());
        }
        let mut mask = [0; 4];
        SystemRandom::new()
            .fill(&mut mask)
            .map_err(|_| UNSUPPORTED)?;
        out.extend(mask);
        out.extend(bytes.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.socket
            .get_mut()
            .write_all(&out)
            .map_err(|_| UNSUPPORTED.to_owned())
    }

    fn read(&mut self, mut target: &mut [u8]) -> Result<()> {
        while !target.is_empty() {
            self.timeout()?;
            let count = self.socket.read(target).map_err(|_| UNSUPPORTED)?;
            require(count != 0)?;
            target = &mut target[count..];
        }
        Ok(())
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.serial += 1;
        self.deadline = Instant::now() + TIMEOUT;
        self.text(&json!({"id": self.serial,"method":method,"params":params}))?;
        let mut budget = 16 * 1024 * 1024usize;
        for _ in 0..128 {
            let mut head = [0; 2];
            self.read(&mut head)?;
            let [kind, size] = head;
            require(
                matches!(kind, 0x81 | 0x89 | 0x8a) && size < 128 && (kind == 0x81 || size < 126),
            )?;
            let mut buf = [0; 8];
            let len = match size {
                126 => {
                    self.read(&mut buf[6..])?;
                    u64::from_be_bytes(buf)
                }
                127 => {
                    self.read(&mut buf)?;
                    u64::from_be_bytes(buf)
                }
                n => u64::from(n),
            };
            require(len <= budget as u64)?;
            budget -= len as usize;
            let mut body = vec![0; len as usize];
            self.read(&mut body)?;
            if kind == 0x89 {
                self.send(10, &body)?;
                continue;
            }
            if kind == 0x8a {
                continue;
            }
            let mut response: Value = serde_json::from_slice(&body).map_err(|_| UNSUPPORTED)?;
            if response["id"] == self.serial && response.get("method").is_none() {
                require(response["error"].is_null() && response["result"].is_object())?;
                return Ok(response["result"].take());
            }
        }
        Err(UNSUPPORTED.into())
    }

    pub fn status(&mut self, id: &str, path: &Path) -> Result<String> {
        let response = self.call("thread/read", json!({"threadId":id,"includeTurns":false}))?;
        let thread = &response["thread"];
        require(
            thread["id"] == id
                && super::same_file(thread["path"].as_str().ok_or(UNSUPPORTED)?, path),
        )?;
        Ok(thread["status"]["type"]
            .as_str()
            .ok_or(UNSUPPORTED)?
            .to_owned())
    }

    pub fn archive(&mut self, id: &str) -> Result<()> {
        self.call("thread/archive", json!({"threadId":id}))
            .map(|_| ())
    }

    pub fn unarchive(&mut self, id: &str) -> Result<()> {
        self.call("thread/unarchive", json!({"threadId":id}))
            .map(|_| ())
    }

    #[cfg(test)]
    pub fn resume_fixture_by_id(&mut self, id: &str) -> Result<Value> {
        self.call("thread/resume",json!({"threadId":id,"approvalPolicy":"never","sandbox":"read-only"}))
    }

    #[cfg(test)]
    pub fn resume_fixture(&mut self, id: &str, path: &Path, home: &Path) -> Result<Value> {
        self.call("thread/resume",json!({"threadId":id,"path":path,"cwd":home,"approvalPolicy":"never","sandbox":"read-only"}))
    }
}
