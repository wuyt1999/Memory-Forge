//! Drain stderr even while the peer is silent on stdout. Keep only a coarse
//! classification, never return command output, hostnames or identity paths.
use crate::Error;
use std::time::Duration;
use tokio::{io::AsyncReadExt, process::ChildStderr, task::JoinHandle, time::timeout};

pub(super) struct Diagnostics(JoinHandle<Option<Error>>);

impl Diagnostics {
    pub fn start(mut stderr: ChildStderr) -> Self {
        Self(tokio::spawn(async move {
            let mut result = None;
            let mut buf = [0; 4096];
            let mut line = Vec::with_capacity(1024);
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                for &byte in &buf[..n] {
                    if byte == b'\n' || byte == b'\r' {
                        update(&mut result, &line);
                        line.clear();
                    } else if line.len() < 1024 {
                        line.push(byte.to_ascii_lowercase());
                    }
                }
            }
            update(&mut result, &line);
            result
        }))
    }

    pub async fn finish(&mut self) -> Option<Error> {
        timeout(Duration::from_millis(200), &mut self.0)
            .await
            .ok()?
            .ok()?
    }
}

impl Drop for Diagnostics {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn update(result: &mut Option<Error>, line: &[u8]) {
    let Ok(line) = std::str::from_utf8(line) else {
        return;
    };
    let error = if line.contains("remote host identification has changed")
        || line.contains("host key for ") && line.contains("has changed")
    {
        Error::HostKeyChanged
    } else if line.contains("no ") && line.contains("host key is known for") {
        Error::HostUnknown
    } else if line.contains("host key verification failed") {
        Error::HostVerification
    } else if line.contains("permission denied (")
        || line.contains("too many authentication failures")
    {
        Error::Authentication
    } else if line.contains("subsystem request failed") {
        Error::SftpUnavailable
    } else if line.contains("could not resolve hostname") {
        Error::Resolution
    } else if line.contains("connection refused") {
        Error::Refused
    } else if line.contains("connection timed out") || line.contains("connection timeout") {
        Error::Timeout
    } else {
        return;
    };
    // OpenSSH often follows a specific host-key warning with a generic failure.
    if result.is_none() || error == Error::HostKeyChanged {
        *result = Some(error);
    }
}
