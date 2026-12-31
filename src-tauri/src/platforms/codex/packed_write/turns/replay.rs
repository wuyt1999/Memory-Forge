//! Replay uses the most recent checkpoint strictly before the first cut.
//! The byte guard is intentionally conservative. It is not token accounting.
use super::*;
#[cfg(not(test))]
use std::process::{Command, Stdio};

pub(super) const FAILED: &str = "无法完成摘要重建，未提交删除。已发出的请求可能消耗额度。";

fn replay_error(code: &str) -> &'static str {
    match code {
        "ReplayOpaque" => "检测到原生加密摘要，无法安全跨会话重建。未调用模型，未删除。",
        "ReplaySegment" => {
            "无法安全拆分保留记录，请核对记录大小和工具调用配对。未调用模型，未删除。"
        }
        "ReplayEnvironment" => "未找到可用的 Codex 或默认配置目录，请检查安装路径和权限。未删除。",
        "ReplayTimeout" => "重新压缩超时，未删除。已发出的请求可能消耗额度。",
        "ReplayRequest" => {
            "Codex 压缩请求失败，请检查登录状态、模型服务和网络。未删除，可能已消耗额度。"
        }
        "ReplaySummary" => "Codex 未返回可验证的纯文本摘要，未删除。已发出的请求可能消耗额度。",
        "ReplayNativeResult" => "Codex 返回了原生加密摘要，无法安全移植。未删除，可能已消耗额度。",
        _ => FAILED,
    }
}

pub(super) fn budget(
    removed: &[&Turn],
    total: usize,
    selected: &[usize],
    consent: bool,
) -> Result<(), String> {
    let first = removed[0];
    let bytes = first
        .replay
        .checked_sub(
            removed
                .iter()
                .filter(|t| !t.id.is_empty())
                .map(|t| t.load)
                .sum(),
        )
        .ok_or(BOUNDARY)?;
    // cut() has checked strict ordering, uniqueness, bounds and blocked rows.
    // A contiguous suffix leaves the original replay prefix intact.
    if first.fallback && selected[0] + selected.len() == total {
        return if consent {
            Err("末尾删除无需重新压缩，请刷新后重新核对。".into())
        } else {
            Ok(())
        };
    }
    let needed = first.compacted && bytes * 100 > first.window * 65;
    if needed && first.opaque {
        return Err(replay_error("ReplayOpaque").into());
    }
    if (first.compacted && bytes > (first.window * 48).min(16 * 1024 * 1024)) || needed != consent {
        return Err("保留内容过长或重新压缩未确认。请重新核对选区，未删除。".into());
    }
    Ok(())
}

#[cfg(not(test))]
fn program(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    let cwd = std::env::current_dir().ok()?.canonicalize().ok()?;
    std::env::split_paths(&paths)
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| dir.join(name).canonicalize().ok())
        .find(|p| {
            p.is_file()
                && p.parent() != Some(&cwd)
                && (name != "codex.exe"
                    || p.to_string_lossy()
                        .to_ascii_lowercase()
                        .contains(r"\windowsapps\openai.codex_"))
        })
}

// Keep the original host, file, project cwd, and real thread ID out of the
// temporary Codex session. No args or commands are supplied by the webview.
pub(super) fn generate(home: &Path, cleaned: impl Read, window: usize) -> Result<Vec<u8>, String> {
    #[cfg(test)]
    {
        let _ = (home, window);
        // Tests may never reach the user's installed provider.
        let mut cleaned = cleaned;
        let mut input = String::new();
        cleaned.read_to_string(&mut input).map_err(|_| FAILED)?;
        if !input.starts_with("{")
            || !input.contains("trusted")
            || input.contains("private")
            || input.contains("question-58")
            || !input.contains("question-62")
            || input.contains("question-55")
        {
            return Err(FAILED.into());
        }
        return Ok(
            b"{\"type\":\"compacted\",\"payload\":{\"message\":\"synthetic-clean\"}}\n".to_vec(),
        );
    }
    #[cfg(not(test))]
    run(home, cleaned, window)
}

#[cfg(not(test))]
fn run(home: &Path, mut cleaned: impl Read, window: usize) -> Result<Vec<u8>, String> {
    let profile = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .ok_or(FAILED)?
        .join(".codex");
    if home.canonicalize().map_err(|_| FAILED)? != profile.canonicalize().map_err(|_| FAILED)? {
        return Err("仅支持在本机默认 Codex 目录中重新压缩。".into());
    }
    let python = program("python.exe").ok_or("未找到 Python 3，未请求压缩。")?;
    let cli = program("codex.exe").ok_or("未找到 Windows 应用版 Codex，未请求压缩。")?;
    let script = concat!(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/crates/ssh-transport/src/remote/recompact.py"
        )),
        r#"
import sys
try:
    sys.stdout.buffer.write(codex_checkpoint(sys.stdin.buffer,sys.argv[1],sys.argv[2],int(sys.argv[3])))
except ReplayFailure as error:
    # Drain the bounded pipe so a preflight error cannot turn into BrokenPipe.
    for _ in sys.stdin.buffer:
        pass
    print(str(error))
    sys.exit(2)
"#
    );
    let mut cmd = Command::new(python);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .args(["-I", "-B", "-c", script])
        .arg(profile)
        .arg(cli)
        .arg(window.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FAILED)?;
    let result = (|| {
        let mut input = child.stdin.take().ok_or(FAILED)?;
        std::io::copy(&mut cleaned, &mut input).map_err(|_| FAILED)?;
        drop(input);
        let mut data = vec![];
        child
            .stdout
            .take()
            .ok_or(FAILED)?
            .take(8 * 1024 * 1024 + 1)
            .read_to_end(&mut data)
            .map_err(|_| FAILED)?;
        if !child.wait().map_err(|_| FAILED)?.success() {
            return Err(replay_error(std::str::from_utf8(&data).unwrap_or("").trim()).into());
        }
        let row: Value = serde_json::from_slice(&data).map_err(|_| FAILED)?;
        if data.len() > 8 * 1024 * 1024
            || !data.ends_with(b"\n")
            || row["type"] != "compacted"
            || row["payload"]["message"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
        {
            return Err(FAILED.to_owned());
        }
        Ok(data)
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
