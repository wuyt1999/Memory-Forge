//! One-use backend consent for a future live worker. No IPC, SSH or cache access.
pub mod discovery;
pub mod trust;
use super::{local_path, Approval, Credential, Frozen, Target};
use memory_forge_windows_file_guard::{fixed_drive, Guard};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Probe,
    Browse,
}

/// No paths or key material in diagnostics.
#[derive(Debug, PartialEq, Eq)]
pub enum Denied {
    Scope,
    Expired,
    Path,
    FilePolicy,
    Changed,
    Evidence,
}

const LIFETIME: Duration = Duration::from_secs(60);

fn check_age(age: Duration) -> Result<(), Denied> {
    if age >= LIFETIME {
        Err(Denied::Expired)
    } else {
        Ok(())
    }
}

fn checked_path(path: &Path) -> Result<(), Denied> {
    let text = path.to_str().ok_or(Denied::Path)?;
    if !fixed_drive(path)
        || text.chars().any(char::is_control)
        || text.split(['/', '\\']).skip(1).any(|part| {
            let stem = part
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end()
                .to_ascii_uppercase();
            part.is_empty()
                || part.ends_with([' ', '.'])
                || matches!(
                    stem.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                )
                || ["COM", "LPT"].iter().any(|prefix| {
                    stem.strip_prefix(prefix).is_some_and(|suffix| {
                        let mut chars = suffix.chars();
                        matches!(chars.next(), Some('0'..='9' | '¹' | '²' | '³'))
                            && chars.next().is_none()
                    })
                })
        })
    {
        return Err(Denied::Path);
    }
    local_path(path).map_err(|_| Denied::Path)?;
    Ok(())
}

struct Material(PathBuf, Guard);
impl Material {
    fn capture(path: &Path) -> Result<Self, Denied> {
        checked_path(path)?;
        let guard = Guard::acquire(path).ok_or(Denied::FilePolicy)?;
        Ok(Self(path.into(), guard))
    }
    fn external(path: &Path) -> Result<Self, Denied> {
        checked_path(path)?;
        let guard = Guard::public_record(path).ok_or(Denied::FilePolicy)?;
        Ok(Self(path.into(), guard))
    }
    fn check(&self) -> Result<(), Denied> {
        checked_path(&self.0)?;
        if !self.1.unchanged(&self.0) {
            return Err(Denied::Changed);
        }
        Ok(())
    }
}

/// Construct only after explicit consent for this exact target and purpose.
/// Deliberately neither Clone nor serializable. Even a failed attempt consumes it.
pub struct Grant {
    scope: Scope,
    issued: Instant,
    plan: Frozen,
    material: Vec<Material>,
    trust: Option<trust::Binding>,
}

impl Grant {
    pub(super) fn issue(scope: Scope, target: Target, approval: Approval) -> Result<Self, Denied> {
        if target != approval.approved_target {
            return Err(Denied::Evidence);
        }
        let selector = target.credential.selector();
        let public = selector
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pub"));
        if public != matches!(target.credential, Credential::Agent(_)) {
            return Err(Denied::Path);
        }
        let mut material = vec![
            Material::capture(selector)?,
            Material::capture(&approval.pin_file)?,
        ];
        if !public {
            let mut sidecar = selector.as_os_str().to_owned();
            sidecar.push(".pub");
            material.push(Material::external(Path::new(&sidecar))?);
        }
        for (i, item) in material.iter().enumerate() {
            if material[..i].iter().any(|prior| prior.1.same_file(&item.1)) {
                return Err(Denied::Path);
            }
        }
        let plan = Frozen::new(target, approval).map_err(|_| Denied::Evidence)?;
        Ok(Self {
            scope,
            issued: Instant::now(),
            plan,
            material,
            trust: None,
        })
    }

    pub fn consume(
        self,
        scope: Scope,
        current: &Target,
        approval: Option<&Approval>,
    ) -> Result<Authorized, Denied> {
        if scope != self.scope {
            return Err(Denied::Scope);
        }
        check_age(self.issued.elapsed())?;
        let authorized = Authorized(self);
        authorized.recheck(current, approval)?;
        Ok(authorized)
    }
}

/// Keep the handles alive through the operation. This cannot start a process.
pub struct Authorized(Grant);
impl Authorized {
    /// Supply a policy snapshot only after the durable one-use grant was consumed.
    pub fn policy(&self, interval: Option<u32>, count: Option<u32>) -> crate::Result<Frozen> {
        self.verify()?;
        let p = &self.0.plan;
        let mut frozen =
            Frozen::new(p.target.clone(), p.approval.clone())?.with_keepalive(interval, count)?;
        frozen.trust_source = p.trust_source.clone();
        Ok(frozen)
    }
    pub fn verify(&self) -> crate::Result<()> {
        if self.0.trust.is_none() {
            return Err(crate::Error::InvalidBinding);
        }
        self.recheck(&self.0.plan.target, Some(&self.0.plan.approval))
            .map_err(|_| crate::Error::HostVerification)
    }
    pub(crate) fn command(&self, plan: &Frozen) -> crate::Result<tokio::process::Command> {
        self.verify()?;
        if plan.approval != self.0.plan.approval || plan.target != self.0.plan.target {
            return Err(crate::Error::InvalidBinding);
        }
        plan.command(cfg!(feature = "offline-tests"))
    }
    pub(crate) fn session_helper(&self, plan: &Frozen) -> crate::Result<tokio::process::Command> {
        if cfg!(feature = "offline-tests")
            || self.scope() != Scope::Browse
            || !plan.source_id().starts_with("ssh-direct-")
        {
            return Err(crate::Error::Denied);
        }
        // Use exactly the same target, pin, selector, revocation and no-forwarding policy.
        self.command(plan)?;
        let mut cmd = crate::openssh::options(plan.base_command(false)?);
        cmd.arg(&plan.target.host).arg("/usr/bin/python3 -I -B -c 'import sys;exec(compile(sys.stdin.buffer.read(int(sys.stdin.buffer.readline())),\"mf-helper\",\"exec\"))'");
        Ok(cmd)
    }
    pub fn scope(&self) -> Scope {
        self.0.scope
    }
    pub fn recheck(&self, current: &Target, approval: Option<&Approval>) -> Result<(), Denied> {
        if current != &self.0.plan.target || approval != Some(&self.0.plan.approval) {
            return Err(Denied::Changed);
        }
        if let Some(binding) = &self.0.trust {
            binding.verify(&self.0)?;
        }
        for file in &self.0.material {
            file.check()?;
        }
        self.0
            .plan
            .recheck(current, approval)
            .map_err(|_| Denied::Evidence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grant_expires_at_one_minute() {
        assert_eq!(check_age(Duration::from_millis(59999)), Ok(()));
        assert_eq!(check_age(Duration::from_secs(60)), Err(Denied::Expired));
    }

    #[test]
    fn rejects_nonlocal_or_ambiguous_paths() {
        for name in [
            r"\\example.invalid\share\id",
            r"C:\NUL.pub",
            r"C:\id.",
            r"C:\id:stream",
            r"C:\..\id",
            r"relative.pub",
            r"C:\COM1",
            r"\\?\C:\id",
        ] {
            assert_eq!(checked_path(Path::new(name)), Err(Denied::Path));
        }
    }
}
