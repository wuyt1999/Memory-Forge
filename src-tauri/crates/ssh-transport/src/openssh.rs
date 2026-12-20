use crate::{Error, Result};
use std::path::PathBuf;
use tokio::process::Command;

pub(super) fn executable() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let windows = std::env::var_os("SystemRoot").ok_or(Error::MissingClient)?;
        Ok(PathBuf::from(windows).join(r"System32\OpenSSH\ssh.exe"))
    }
    #[cfg(not(windows))]
    {
        Ok(PathBuf::from("/usr/bin/ssh"))
    }
}

// Only a trusted, locally configured Host alias is accepted. No user@host,
// URI, shell arguments, arbitrary -o options or remote command.
pub(super) fn command(alias: &str, inspect: bool) -> Result<Command> {
    if !memory_forge_ssh_profile::valid_alias(alias) {
        return Err(Error::InvalidAlias);
    }

    let mut cmd = Command::new(executable()?);
    if inspect {
        // Print the effective configuration and exit. Do not load user config.
        cmd.args(["-G", "-F", "none"]);
    }
    Ok(subsystem(cmd, alias))
}

// Published only by ssh-lab:start after comparing the host key directly with
// WSL and validating the local ACLs. This detects drift, not a malicious owner.
pub(crate) fn lab_binding(dir: &std::path::Path, public: &str) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut binding = String::new();
    for name in ["config", "known_hosts", public] {
        let path = dir.join(name);
        if !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && (1..=8192).contains(&m.len()))
        {
            return Err(Error::Denied);
        }
        let digest = Sha256::digest(std::fs::read(path).map_err(|_| Error::Denied)?);
        binding.push_str(&format!("{digest:x}\n"));
    }
    Ok(binding)
}

pub(super) fn lab_command(dir: &std::path::Path) -> Result<Command> {
    let cmd = fixture(dir, "mf-lab-a", "22222", "mf-test")?;
    Ok(subsystem(cmd, "MF-Lab-A"))
}

#[cfg(feature = "lab-b")]
pub enum LabB {
    Control,
    Trial,
    Run,
    Sftp,
}

#[cfg(feature = "lab-b")]
impl LabB {
    pub fn command(self) -> Result<Command> {
        let dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(Error::Denied)?)
            .join("MemoryForge-Lab")
            .join("ssh-b");
        self.command_at(&dir)
    }

    fn command_at(self, dir: &std::path::Path) -> Result<Command> {
        let cmd = fixture(dir, "mf-lab-b", "22223", "mf-helper")?;
        let action = match self {
            Self::Sftp => return Ok(subsystem(cmd, "MF-Lab-B")),
            Self::Control => "mf-control",
            Self::Trial => "mf-trial",
            Self::Run => "mf-run",
        };
        let mut cmd = options(cmd);
        cmd.args(["MF-Lab-B", action]);
        Ok(cmd)
    }
}

fn fixture(dir: &std::path::Path, key_name: &str, port: &str, user: &str) -> Result<Command> {
    if !dir.is_absolute() {
        return Err(Error::UnsafePath);
    }
    let known = dir.join("known_hosts");
    let key = dir.join("keys").join(key_name);
    let active = dir.join("active.sha256");
    for path in [
        dir.parent().ok_or(Error::UnsafePath)?,
        dir,
        &dir.join("keys"),
    ] {
        if !path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return Err(Error::Denied);
        }
    }
    if !key
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() > 0)
    {
        return Err(Error::Denied);
    }
    let meta = active.symlink_metadata().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            Error::LabInactive
        } else {
            Error::Denied
        }
    })?;
    if !meta.is_file()
        || meta.len() != 195
        || std::fs::read_to_string(active).map_err(|_| Error::Denied)?
            != lab_binding(dir, &format!("keys/{key_name}.pub"))?
    {
        return Err(Error::Denied);
    }
    // Use only fixed arguments. Even a raced config replacement cannot inject
    // Include, Match exec, a proxy, another identity or a different destination.
    let mut cmd = Command::new(executable()?);
    cmd.args(["-F", "none", "-i"])
        .arg(key)
        .args(["-p", port, "-l", user]);
    for option in [
        "HostName=127.0.0.1",
        "IdentitiesOnly=yes",
        "IdentityAgent=none",
        "GlobalKnownHostsFile=none",
        "ProxyCommand=none",
        "CanonicalizeHostname=no",
        "PreferredAuthentications=publickey",
        "ServerAliveInterval=5",
        "ServerAliveCountMax=2",
        "PasswordAuthentication=no",
        "KbdInteractiveAuthentication=no",
    ] {
        cmd.args(["-o", option]);
    }
    let known = known.to_str().ok_or(Error::UnsafePath)?.replace('\\', "/");
    if known.contains(['"', '%', '\r', '\n', '$']) {
        return Err(Error::UnsafePath);
    }
    cmd.arg("-o").arg(format!("UserKnownHostsFile=\"{known}\""));
    Ok(cmd)
}

pub(super) fn subsystem(cmd: Command, alias: &str) -> Command {
    let mut cmd = options(cmd);
    cmd.args(["-s", alias, "sftp"]);
    cmd
}

pub(super) fn options(mut cmd: Command) -> Command {
    cmd.arg("-T");
    for option in [
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        "UpdateHostKeys=no",
        "CheckHostIP=no",
        "ClearAllForwardings=yes",
        "ForwardAgent=no",
        "ForwardX11=no",
        "PermitLocalCommand=no",
        "ControlPath=none",
        "RemoteCommand=none",
        "ForkAfterAuthentication=no",
        "StdinNull=no",
        "ConnectTimeout=10",
    ] {
        cmd.args(["-o", option]);
    }
    cmd.env("SSH_ASKPASS_REQUIRE", "never");
    #[cfg(windows)]
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    #[cfg(feature = "lab-b")]
    #[test]
    fn lab_b_is_fixed_and_rejects_changed_trust_before_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir(dir.join("keys")).unwrap();
        for name in [
            "config",
            "known_hosts",
            "keys/mf-lab-b",
            "keys/mf-lab-b.pub",
        ] {
            std::fs::write(dir.join(name), b"synthetic").unwrap();
        }
        assert_eq!(LabB::Run.command_at(dir).err(), Some(Error::LabInactive));
        std::fs::write(
            dir.join("active.sha256"),
            lab_binding(dir, "keys/mf-lab-b.pub").unwrap(),
        )
        .unwrap();
        for (route, command) in [
            (LabB::Run, "mf-run"),
            (LabB::Trial, "mf-trial"),
            (LabB::Control, "mf-control"),
            (LabB::Sftp, "sftp"),
        ] {
            let cmd = route.command_at(dir).unwrap();
            let args: Vec<_> = cmd
                .as_std()
                .get_args()
                .map(|a| a.to_str().unwrap())
                .collect();
            assert_eq!(&args[..2], ["-F", "none"]);
            assert_eq!(&args[4..8], ["-p", "22223", "-l", "mf-helper"]);
            assert!(args.contains(&"HostName=127.0.0.1"));
            assert!(args.contains(&"StrictHostKeyChecking=yes"));
            assert_eq!(&args[args.len() - 2..], ["MF-Lab-B", command]);
        }
        std::fs::write(dir.join("known_hosts"), b"changed").unwrap();
        assert_eq!(LabB::Control.command_at(dir).err(), Some(Error::Denied));
    }

    #[test]
    fn missing_lab_config_never_falls_back_to_user_ssh() {
        let root = std::env::temp_dir().join("mf-lab-missing-config-test");
        assert_eq!(lab_command(&root).err(), Some(Error::Denied));
        assert_eq!(
            lab_command(std::path::Path::new("relative")).err(),
            Some(Error::UnsafePath)
        );
    }

    #[test]
    fn lab_command_only_uses_the_dedicated_endpoint_and_files() {
        let root = std::env::temp_dir().join(format!("mf lab command {}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("keys")).unwrap();
        for name in [
            "config",
            "known_hosts",
            "keys/mf-lab-a",
            "keys/mf-lab-a.pub",
        ] {
            std::fs::write(root.join(name), b"synthetic").unwrap();
        }
        assert_eq!(lab_command(&root).err(), Some(Error::LabInactive));
        std::fs::write(
            root.join("active.sha256"),
            lab_binding(&root, "keys/mf-lab-a.pub").unwrap(),
        )
        .unwrap();
        // No process is started. In particular, do not load even a test config.
        let cmd = lab_command(&root).unwrap();
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|v| v.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args[0], "-F");
        assert_eq!(args[1], "none");
        assert_eq!(args[2], "-i");
        assert_eq!(std::path::Path::new(&args[3]), root.join("keys/mf-lab-a"));
        assert_eq!(&args[4..8], ["-p", "22222", "-l", "mf-test"]);
        assert!(args
            .iter()
            .any(|v| v.starts_with("UserKnownHostsFile=") && v.contains("known_hosts")));
        for opt in [
            "HostName=127.0.0.1",
            "IdentityAgent=none",
            "GlobalKnownHostsFile=none",
            "ProxyCommand=none",
            "StrictHostKeyChecking=yes",
            "BatchMode=yes",
        ] {
            assert!(args.iter().any(|v| v == opt));
        }
        assert_eq!(&args[args.len() - 3..], ["-s", "MF-Lab-A", "sftp"]);
        for name in [
            "known_hosts",
            "config",
            "keys/mf-lab-a.pub",
            "active.sha256",
        ] {
            let path = root.join(name);
            let saved = std::fs::read(&path).unwrap();
            std::fs::write(&path, "changed").unwrap();
            assert_eq!(lab_command(&root).err(), Some(Error::Denied));
            std::fs::write(path, saved).unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn accepts_only_a_single_alias_argument() {
        for alias in [
            "",
            "-V",
            "-oProxyCommand=x",
            "a b",
            "user@host",
            "a\nb",
            "../a",
            "a;id",
            &"a".repeat(256),
        ] {
            assert!(matches!(command(alias, false), Err(Error::InvalidAlias)));
        }
        let cmd = command("lab-1.example_a", false).unwrap();
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(&args[args.len() - 3..], &["-s", "lab-1.example_a", "sftp"]);
        assert!(!args.contains(&"-G"));
        assert!(!args.contains(&"-F"));
    }

    #[tokio::test]
    async fn system_ssh_parses_subsystem_options_without_connecting() {
        let mut cmd = command("synthetic.invalid", true).unwrap();
        assert_eq!(cmd.as_std().get_args().next().unwrap(), "-G");
        let output = cmd.stdin(Stdio::null()).output().await.unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        for setting in [
            "sessiontype subsystem",
            "batchmode yes",
            "clearallforwardings yes",
            "permitlocalcommand no",
            "forwardagent no",
            "connecttimeout 10",
        ] {
            assert!(text.lines().any(|s| s == setting), "missing {setting}");
        }
        assert!(text.lines().any(|s| matches!(
            s,
            "stricthostkeychecking true" | "stricthostkeychecking yes"
        )));
    }
}
