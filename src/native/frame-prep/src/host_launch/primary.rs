use super::{Bindings, Claim, Value, application_path, durable, io, json, trial};
use crate::admin_setup;
use std::{
    cell::{Cell, RefCell},
    path::Path,
};

pub(super) struct Workspace {
    valid_flags: bool,
    plan: RefCell<Option<Value>>,
}

impl Workspace {
    pub(super) fn new(args: &[String]) -> Self {
        Self {
            valid_flags: rd_local_api::workspace_scope(args).is_ok(),
            plan: RefCell::default(),
        }
    }

    pub(super) fn initialize(
        &self,
        plan: &Value,
        installed: bool,
        default: &Path,
        root: Option<&Path>,
    ) -> io::Result<()> {
        if !self.valid_flags || self.plan.borrow().is_some() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let root = root.unwrap_or(default);
        durable::safe(root)?;
        let separate = !root.as_os_str().eq_ignore_ascii_case(default.as_os_str());
        if (plan["loopbackOnly"] == true && !separate)
            || (separate
                && root.try_exists()?
                && default.try_exists()?
                && root
                    .canonicalize()?
                    .as_os_str()
                    .eq_ignore_ascii_case(default.canonicalize()?.as_os_str()))
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // A staged launch can be redirected to an installed host by Relaunch,
        // but cannot run its own UI or prompts against the installed profile.
        if installed {
            if !application_path(&rd_local_api::product()?)
                || !rd_local_api::machine_name()?.eq_ignore_ascii_case("PC-PATRICE")
                || !trial::active_user()
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let image = std::env::current_exe()?;
            let _lock = rd_update_job::pin_file(&image)?;
            rd_update_job::Product::inspect(&image, crate::application::PUBLISHER)?;
        }
        self.plan.replace(Some(plan.clone()));
        Ok(())
    }

    pub(super) fn activate_admin(&self, root: &Path) -> io::Result<bool> {
        let entry = self.plan.borrow();
        let plan = entry.as_ref().ok_or(io::ErrorKind::InvalidInput)?;
        admin_setup::activate_admin(root, plan["language"].as_str())
    }

    pub(super) fn show(
        &self,
        claim: Claim,
        root: &Path,
        separate: bool,
        warning: Option<&str>,
        invoke: &Bindings<'_>,
    ) -> io::Result<Value> {
        let plan = self.plan.take().ok_or(io::ErrorKind::InvalidInput)?;
        let language = plan["language"].as_str();
        let loopback = plan["loopbackOnly"] == true;
        let pending = root.join("internet.pending.rdrelay").try_exists()?;
        if pending || plan["security"] == true {
            if pending
                && (plan["silent"] == true
                    || plan["controllerOnly"] == true
                    || loopback
                    || separate && plan["security"] != true)
            {
                // A background or isolated launch cannot accept enrollment.
                return Ok(1.into());
            }
            if !admin_setup::security(root, language, separate)?
                || root.join("internet.pending.rdrelay").try_exists()?
            {
                return Ok(1.into());
            }
        }
        let launch = rd_desktop::Primary {
            root,
            separate,
            loopback,
            language,
            warning,
            start_in_tray: plan["startInTray"] == true,
            controller_only: plan["controllerOnly"] == true,
        };
        let started = Cell::new(false);
        let result = rd_desktop::run_primary(
            launch,
            claim,
            || {
                started.set(true);
                invoke(&json!({"action":"WindowStart","plan":plan}))
            },
            |changed| invoke(&json!({"action":"WindowTick","preferenceChanged":changed})),
        );
        if started.get() {
            invoke(&json!({"action":"WindowStop"}))?;
        }
        result.map(|()| 0.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_requires_a_separate_profile_and_uses_its_own_claim() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let profile = root.join("lab");
        let host = Workspace::new(&[
            "--loopback-only".into(),
            "--data-root".into(),
            profile.to_string_lossy().into(),
        ]);
        let plan = json!({"loopbackOnly":true});
        assert!(host.initialize(&plan, false, root, Some(root)).is_err());
        host.initialize(&plan, false, root, Some(&profile))?;
        let mut claim = Claim::open(Some(&profile))?;
        assert!(claim.acquire()?);
        let instance = claim.listen(None, |event| {
            if let rd_local_api::Event::Request(request) = event {
                request.ok(json!({"view":"tray"}));
            }
            true
        })?;
        let reply = std::thread::spawn(move || {
            let mut other = Claim::open(Some(&profile))?;
            assert!(!other.acquire()?);
            other.activate(false)?;
            let command = serde_json::from_value(json!({
                "operation":"local.status","id":rd_local_api::identifier()?,
                "timeoutSeconds":5, "targetId":""
            }))?;
            rd_local_api::send(&command, Some(&profile), || false, || false)
        })
        .join()
        .unwrap()?;
        assert_eq!(reply["targetId"], instance.target_id());
        assert_eq!(reply["data"]["view"], "tray");
        Ok(())
    }

    #[test]
    fn a_malformed_scope_never_selects_the_installed_desktop() {
        let valid = |args: &[&str]| {
            rd_local_api::workspace_scope(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
                .is_ok()
        };
        assert!(valid(&[]));
        assert!(valid(&["--data-root", "other"]));
        assert!(valid(&["--loopback-only", "--data-root", "other"]));
        for args in [
            &["--loopback-only"][..],
            &["--loopback-only", "--data-root", "--controller"],
            &["--data-root", ""],
            &["--data-root", "one", "--data-root", "two"],
            &["--Loopback-only", "--data-root", "one"],
            &["--data-root=one"],
        ] {
            assert!(!valid(args));
        }
    }
}
