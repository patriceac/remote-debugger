//! Installer-owned private LAN permissions. Only the two signed product
//! endpoints can trade places during a local upgrade or its rollback.
use crate::application::PUBLISHER;
use rd_update_job::{
    Product, SignedImageIdentity, durable, pin_file, service::trial, storage::Paths,
};
use std::{fs::File, io, path::Path};
use windows::{
    Win32::{
        Foundation::{E_ACCESSDENIED, RPC_E_CHANGED_MODE, VARIANT_TRUE},
        NetworkManagement::WindowsFirewall::*,
        System::{Com::*, Ole::IEnumVARIANT, Variant::VARIANT},
    },
    core::{BSTR, Interface, Result},
};

const TCP: i32 = 45832;

struct Apartment(bool);
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() }
        }
    }
}

// Older releases could leave this temporary lease behind after a crash.
// Never create it on behalf of a client.
pub(crate) fn clear_lease() -> io::Result<()> {
    policy(|rules| {
        match unsafe { rules.Remove(&BSTR::from("Remote Debugger - Temporary WAN TCP")) } {
            Err(err) if err.code().0 as u32 == 0x80070002 => Ok(()),
            result => result,
        }
    })
}

const RULES: [(&str, i32, i32); 2] = [("TCP", 6, TCP), ("UDP", 17, 45833)];

fn receiver(path: &Path) -> io::Result<File> {
    let p = Paths::system()?;
    durable::safe(path)?;
    let held = pin_file(path)?;
    if path == p.app() {
        Product::inspect(path, PUBLISHER)?;
    } else if path != trial::receiver_path(&p)
        || SignedImageIdentity::inspect(path, PUBLISHER)?.original != "RemoteDebugger.Standby.exe"
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(held)
}

fn policy<T>(call: impl FnOnce(&INetFwRules) -> Result<T>) -> io::Result<T> {
    // COM protects the rules collection, and all objects die before uninitializing.
    unsafe {
        let status = CoInitializeEx(None, COINIT_MULTITHREADED);
        if status != RPC_E_CHANGED_MODE {
            status.ok().map_err(io::Error::other)?;
        }
        let _apartment = Apartment(status.is_ok());
        let manager: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)
            .map_err(io::Error::other)?;
        call(&manager.Rules().map_err(io::Error::other)?).map_err(io::Error::other)
    }
}

fn existing(rules: &INetFwRules, name: &BSTR) -> Result<Option<INetFwRule>> {
    match unsafe { rules.Item(name) } {
        Ok(rule) => Ok(Some(rule)),
        Err(err) if err.code().0 as u32 == 0x80070002 => Ok(None),
        Err(err) => Err(err),
    }
}

fn path_eq(value: &BSTR, path: &Path) -> bool {
    path.to_str()
        .is_some_and(|p| value.to_string().eq_ignore_ascii_case(p))
}

fn enabled(rule: &INetFwRule, protocol: i32, port: i32) -> Result<bool> {
    unsafe {
        Ok(rule.Protocol()? == protocol
            && rule.Enabled()? == VARIANT_TRUE
            && rule.Direction()? == NET_FW_RULE_DIR_IN
            && rule.Action()? == NET_FW_ACTION_ALLOW
            && rule.Profiles()? == NET_FW_PROFILE2_PRIVATE.0
            && rule.LocalPorts()? == port.to_string().as_str()
            && rule
                .RemoteAddresses()?
                .to_string()
                .eq_ignore_ascii_case("LocalSubnet")
            && rule.ServiceName()?.is_empty())
    }
}

fn add(rules: &INetFwRules, name: &BSTR, program: &BSTR, protocol: i32, port: i32) -> Result<()> {
    unsafe {
        let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
        rule.SetName(name)?;
        rule.SetApplicationName(program)?;
        rule.SetDirection(NET_FW_RULE_DIR_IN)?;
        rule.SetProfiles(NET_FW_PROFILE2_PRIVATE.0)?;
        rule.SetProtocol(protocol)?;
        rule.SetLocalPorts(&BSTR::from(port.to_string().as_str()))?;
        rule.SetRemoteAddresses(&BSTR::from("LocalSubnet"))?;
        rule.SetAction(NET_FW_ACTION_ALLOW)?;
        rule.SetEnabled(VARIANT_TRUE)?;
        rules.Add(&rule)
    }
}

pub(crate) fn ready(path: &Path) -> io::Result<bool> {
    policy(|rules| {
        for (kind, protocol, port) in RULES {
            let name = BSTR::from(format!("Remote Debugger - Private {kind}").as_str());
            let Some(rule) = existing(rules, &name)? else {
                return Ok(false);
            };
            if !enabled(&rule, protocol, port)?
                || !path_eq(&unsafe { rule.ApplicationName()? }, path)
            {
                return Ok(false);
            }
        }
        Ok(true)
    })
}

pub(crate) fn ensure(path: &Path) -> io::Result<()> {
    let _image = receiver(path)?;
    let p = Paths::system()?;
    let program = BSTR::from(path.to_str().ok_or(io::ErrorKind::InvalidInput)?);
    policy(|rules| {
        for (kind, protocol, port) in RULES {
            let name = BSTR::from(format!("Remote Debugger - Private {kind}").as_str());
            if let Some(rule) = existing(rules, &name)? {
                // Keep the installed rule ID and any additional restrictions.
                // A custom rule with our display name is not an installer grant.
                let current = unsafe { rule.ApplicationName()? };
                if !enabled(&rule, protocol, port)?
                    || !(path_eq(&current, p.app()) || path_eq(&current, &trial::receiver_path(&p)))
                {
                    return Err(E_ACCESSDENIED.into());
                }
                if !path_eq(&current, path) {
                    unsafe {
                        rule.SetApplicationName(&program)?;
                    }
                }
            } else {
                add(rules, &name, &program, protocol, port)?;
            }
        }
        Ok(())
    })?;
    if ready(path)? {
        Ok(())
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

pub(crate) fn remove(p: &Paths) -> io::Result<()> {
    policy(|rules| {
        for prefix in ["Private", "Migrated LAN"] {
            for (kind, protocol, port) in RULES {
                let name = BSTR::from(format!("Remote Debugger - {prefix} {kind}").as_str());
                if let Some(rule) = existing(rules, &name)? {
                    let current = unsafe { rule.ApplicationName()? };
                    if enabled(&rule, protocol, port)?
                        && (path_eq(&current, p.app())
                            || path_eq(&current, &trial::receiver_path(p)))
                    {
                        unsafe {
                            rules.Remove(&name)?;
                        }
                    }
                }
            }
        }
        Ok(())
    })
}

fn unrestricted(rule: &INetFwRule, old: &Path, protocol: i32) -> Result<bool> {
    unsafe {
        if rule.Protocol()? != protocol
            || rule.Enabled()? != VARIANT_TRUE
            || rule.Direction()? != NET_FW_RULE_DIR_IN
            || rule.Action()? != NET_FW_ACTION_ALLOW
            || rule.Profiles()? & NET_FW_PROFILE2_PUBLIC.0 == 0
            || !path_eq(&rule.ApplicationName()?, old)
        {
            return Ok(false);
        }
        let extended: INetFwRule3 = rule.cast()?;
        Ok(rule.LocalPorts()? == "*"
            && rule.RemotePorts()? == "*"
            && rule.LocalAddresses()? == "*"
            && rule.RemoteAddresses()? == "*"
            && rule.InterfaceTypes()? == "All"
            && rule.Interfaces()?.is_empty()
            && rule.ServiceName()?.is_empty()
            && extended.SecureFlags()? == 0
            && extended.LocalUserAuthorizedList()?.is_empty()
            && extended.RemoteUserAuthorizedList()?.is_empty()
            && extended.RemoteMachineAuthorizedList()?.is_empty())
    }
}

pub(crate) fn migrate(p: &Paths, expected: &str) -> io::Result<()> {
    let path = trial::receiver_path(p);
    let held = receiver(&path)?;
    if rd_update_job::digest(&held)? != expected {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let program = BSTR::from(path.to_str().ok_or(io::ErrorKind::InvalidInput)?);
    policy(|rules| unsafe {
        let items: IEnumVARIANT = rules._NewEnum()?.cast()?;
        let mut granted = [false; 2];
        loop {
            let mut item = [VARIANT::default()];
            let mut count = 0;
            items.Next(&mut item, &mut count).ok()?;
            if count != 1 {
                break;
            }
            let rule: INetFwRule = IDispatch::try_from(&item[0])?.cast()?;
            for (index, (_, protocol, _)) in RULES.iter().enumerate() {
                if !granted[index] && unrestricted(&rule, p.app(), *protocol)? {
                    granted[index] = true;
                }
            }
        }
        for ((kind, protocol, port), approved) in RULES.into_iter().zip(granted) {
            let name = BSTR::from(format!("Remote Debugger - Migrated LAN {kind}").as_str());
            if approved && existing(rules, &name)?.is_none() {
                add(rules, &name, &program, protocol, port)?;
            }
        }
        Ok(())
    })
}
