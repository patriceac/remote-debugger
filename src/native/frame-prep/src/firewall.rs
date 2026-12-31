//! Fixed Private-profile rules for the installed receiver. The broker owns
//! the lease pipe and passes its registered application, never a caller path.
use crate::{
    diagnostics::{ip, visit_adapters},
    identity::{Emit, bytes},
    network::rd_network_ipv4,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::{
    net::{IpAddr, Ipv4Addr},
    path::Path,
};
use windows::{
    Win32::{
        Foundation::{E_ACCESSDENIED, RPC_E_CHANGED_MODE, VARIANT_TRUE},
        NetworkManagement::WindowsFirewall::*,
        System::{
            Com::*,
            Wmi::{ISWbemLocator, SWbemLocator, wbemFlagReturnImmediately},
        },
    },
    core::{BSTR, Result},
};
use windows_sys::Win32::NetworkManagement::{
    IpHelper::GAA_FLAG_SKIP_DNS_SERVER, Ndis::IfOperStatusUp,
};

const TEMPORARY: &str = "Remote Debugger - Temporary WAN TCP";
const TCP: i32 = 45832;
const CALLBACK: i32 = 45834;

fn lease_port(args: &Value, standby: bool) -> Option<i32> {
    let parameters = args.as_object()?;
    if parameters
        .keys()
        .any(|key| !matches!(key.as_str(), "local" | "controller" | "phoneCallback"))
    {
        return None;
    }
    match parameters.get("phoneCallback") {
        None => Some(TCP),
        Some(Value::Bool(true)) if standby => Some(CALLBACK),
        _ => None,
    }
}

/// # Safety
/// Caller lends the original request arguments for this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_firewall_port(data: *const u8, len: usize, standby: i32) -> i32 {
    unsafe { bytes(data, len) }
        .and_then(|b| serde_json::from_slice(b).ok())
        .and_then(|args| lease_port(&args, standby == 1))
        .unwrap_or(0)
}

fn interface(local: Ipv4Addr) -> Option<u32> {
    let mut index = None;
    // The adapter list and its address records borrow a single snapshot.
    visit_adapters(GAA_FLAG_SKIP_DNS_SERVER, |adapter| unsafe {
        if adapter.OperStatus == IfOperStatusUp {
            let mut next = adapter.FirstUnicastAddress;
            while let Some(row) = next.as_ref() {
                if ip(&row.Address) == Some(IpAddr::V4(local)) {
                    if index.is_some() {
                        return Err(1);
                    }
                    index = Some(adapter.Anonymous1.Anonymous.IfIndex);
                    break;
                }
                next = row.Next;
            }
        }
        Ok(false)
    })
    .ok()?;
    index.filter(|i| *i != 0)
}

struct Apartment(bool);
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() }
        }
    }
}

fn update(target: Option<(&str, Ipv4Addr, Ipv4Addr, i32)>) -> Result<()> {
    // The CLR may already have initialized this thread in either apartment.
    unsafe {
        let status = CoInitializeEx(None, COINIT_MULTITHREADED);
        if status != RPC_E_CHANGED_MODE {
            status.ok()?;
        }
        let _apartment = Apartment(status.is_ok());
        let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
        let rules = policy.Rules()?;
        let name = BSTR::from(TEMPORARY);
        let Some((app, local, remote, port)) = target else {
            return rules.Remove(&name);
        };
        let index = interface(local).ok_or(E_ACCESSDENIED)?;
        let locator: ISWbemLocator = CoCreateInstance(&SWbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let empty = BSTR::new();
        let cim = locator.ConnectServer(
            &BSTR::from("."),
            &BSTR::from(r"root\StandardCimv2"),
            &empty,
            &empty,
            &empty,
            &empty,
            0,
            None,
        )?;
        let query = format!(
            "SELECT InterfaceIndex FROM MSFT_NetConnectionProfile WHERE InterfaceIndex = {index} AND NetworkCategory = 1 AND IPv4Connectivity > 0"
        );
        let matches = cim.ExecQuery(
            &BSTR::from(query.as_str()),
            &BSTR::from("WQL"),
            wbemFlagReturnImmediately.0,
            None,
        )?;
        if matches.Count()? != 1
            || policy.get_FirewallEnabled(NET_FW_PROFILE2_PRIVATE)? != VARIANT_TRUE
            || policy.get_DefaultInboundAction(NET_FW_PROFILE2_PRIVATE)? != NET_FW_ACTION_BLOCK
        {
            return Err(E_ACCESSDENIED.into());
        }
        let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
        rule.SetName(&name)?;
        rule.SetApplicationName(&BSTR::from(app))?;
        rule.SetProfiles(NET_FW_PROFILE2_PRIVATE.0)?;
        rule.SetDirection(NET_FW_RULE_DIR_IN)?;
        rule.SetProtocol(NET_FW_IP_PROTOCOL_TCP.0)?;
        rule.SetLocalPorts(&BSTR::from(port.to_string().as_str()))?;
        rule.SetLocalAddresses(&BSTR::from(local.to_string().as_str()))?;
        rule.SetRemoteAddresses(&BSTR::from(remote.to_string().as_str()))?;
        rule.SetAction(NET_FW_ACTION_ALLOW)?;
        rule.SetEnabled(VARIANT_TRUE)?;
        rules.Remove(&name)?;
        rules.Add(&rule)
    }
}

/// # Safety
/// The authenticated broker lends a UTF-8 application path for the call.
/// Zero port is reserved for cleanup of the single named lease.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_firewall_wan(
    app: *const u8,
    len: usize,
    local: u32,
    remote: u32,
    port: i32,
) -> i32 {
    let target = if port == 0 {
        None
    } else {
        let Some(path) = unsafe { bytes(app, len) }.and_then(|b| std::str::from_utf8(b).ok())
        else {
            return 0;
        };
        if !Path::new(path).is_absolute()
            || path.contains('\0')
            || !matches!(port, TCP | CALLBACK)
            || rd_network_ipv4(local) != 1
            || rd_network_ipv4(remote) != 2
        {
            return 0;
        }
        Some((path, local.into(), remote.into(), port))
    };
    i32::from(update(target).is_ok())
}

// NetSecurity uses stable rule InstanceIDs distinct from COM display names.
// Keep those IDs for existing installs, setup rollback and removal.
fn private_plan(action: i32, program: &str) -> Option<String> {
    if action == 2 {
        return Some("$ErrorActionPreference='Stop'; Get-NetFirewallRule -Name 'RemoteDebugger-Private-TCP','RemoteDebugger-Private-UDP' -ErrorAction SilentlyContinue | Remove-NetFirewallRule".to_owned());
    }
    if !matches!(action, 0 | 1)
        || !Path::new(program).is_absolute()
        || program.contains(['\0', '\r', '\n'])
    {
        return None;
    }
    // PowerShell also recognizes typographic quotes. Keep the entire path
    // outside the script grammar, including after non-ASCII folder names.
    let mut script = format!(
        "$ErrorActionPreference='Stop';$program=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{}'));$changed=$false;",
        STANDARD.encode(program)
    );
    script.push_str(r#"
function Test-Rule([string]$name,[string]$protocol,[int]$port) {
    $rule=Get-NetFirewallRule -Name $name -ErrorAction SilentlyContinue
    if($null -eq $rule -or @($rule).Count -ne 1){return $false}
    if($rule.Enabled -ne 'True' -or $rule.Direction -ne 'Inbound' -or $rule.Action -ne 'Allow' -or $rule.Profile -ne 'Private'){return $false}
    $app=$rule|Get-NetFirewallApplicationFilter
    $address=$rule|Get-NetFirewallAddressFilter
    $ports=$rule|Get-NetFirewallPortFilter
    return ($app.Program -eq $program -and $address.RemoteAddress -contains 'LocalSubnet' -and $ports.Protocol -eq $protocol -and [int]$ports.LocalPort -eq $port)
}
function Test-Receiver {
    return ((Test-Rule 'RemoteDebugger-Private-TCP' 'TCP' 45832) -and (Test-Rule 'RemoteDebugger-Private-UDP' 'UDP' 45833))
}
$ready=Test-Receiver
"#);
    if action == 1 {
        script.push_str("if(-not $ready){Remove-NetFirewallRule -Name 'RemoteDebugger-Private-TCP','RemoteDebugger-Private-UDP' -ErrorAction SilentlyContinue;");
        for (protocol, port) in [("TCP", TCP), ("UDP", 45833)] {
            script.push_str(&format!("New-NetFirewallRule -Name 'RemoteDebugger-Private-{protocol}' -DisplayName 'Remote Debugger - Private {protocol}' -Direction Inbound -Action Allow -Enabled True -Profile Private -RemoteAddress LocalSubnet -Program $program -Protocol {protocol} -LocalPort {port}|Out-Null;"));
        }
        script.push_str("$changed=$true;$ready=Test-Receiver};");
    }
    script.push_str("[pscustomobject]@{ready=$ready;changed=$changed}|ConvertTo-Json -Compress");
    Some(script)
}

/// # Safety
/// The host copies the generated NetSecurity command before returning.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_firewall_private(
    action: i32,
    app: *const u8,
    len: usize,
    emit: Emit,
) -> i32 {
    let Some(path) = unsafe { bytes(app, len) }.and_then(|b| std::str::from_utf8(b).ok()) else {
        return 0;
    };
    let Some(plan) = private_plan(action, path) else {
        return 0;
    };
    emit(plan.as_ptr(), plan.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_fixed_purposes_and_private_subnet_rules_are_available() {
        assert_eq!(lease_port(&json!({}), false), Some(TCP));
        assert_eq!(
            lease_port(&json!({"phoneCallback":true}), true),
            Some(CALLBACK)
        );
        assert_eq!(lease_port(&json!({"phoneCallback":true}), false), None);
        for bad in [
            json!({"port":443}),
            json!({"phoneCallback":false}),
            json!({"phoneCallback":null}),
        ] {
            assert_eq!(lease_port(&bad, true), None);
        }
        let program = r"C:\User's Folder\app.exe";
        let probe = private_plan(0, program).unwrap();
        assert!(
            !probe.contains("New-NetFirewallRule") && !probe.contains("Remove-NetFirewallRule")
        );
        let ensure = private_plan(1, program).unwrap();
        assert!(ensure.contains(&STANDARD.encode(program)) && !ensure.contains(program));
        assert_eq!(
            ensure
                .matches("-Profile Private -RemoteAddress LocalSubnet")
                .count(),
            2
        );
        assert!(
            ensure.contains("-Protocol TCP -LocalPort 45832")
                && ensure.contains("-Protocol UDP -LocalPort 45833")
        );
        assert!(!private_plan(2, "").unwrap().contains("New-NetFirewallRule"));
    }
}
