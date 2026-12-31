//! Read-only account and boot checks for the broker's verified caller.
//! No credential is read from the registry or returned by the host.
use super::{AUTOMATIC, INTERACTIVE, LOCAL, MATCHING, PENDING, SECRET, preflight};
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, LocalFree},
        Globalization::{CSTR_EQUAL, CompareStringOrdinal},
        Security::{Authorization::ConvertStringSidToSidW, LookupAccountSidW, SidTypeUser},
        System::{
            Registry::*,
            SystemInformation::{ComputerNameNetBIOS, GetComputerNameExW},
        },
    },
    core::PCWSTR,
    w,
};

const WINLOGON: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon");
const POLICY: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System");

fn account(sid: PCWSTR) -> Option<(String, String)> {
    let (mut user, mut domain) = ([0u16; 257], [0u16; 257]);
    let (mut n, mut d, mut kind) = (user.len() as u32, domain.len() as u32, 0);
    let mut raw = null_mut();
    unsafe {
        if ConvertStringSidToSidW(sid, &mut raw) == 0 {
            return None;
        }
        let ok = LookupAccountSidW(
            null(),
            raw,
            user.as_mut_ptr(),
            &mut n,
            domain.as_mut_ptr(),
            &mut d,
            &mut kind,
        );
        LocalFree(raw);
        if ok == 0 || kind != SidTypeUser || n == 0 || d == 0 {
            return None;
        }
    }
    Some((
        String::from_utf16(domain.get(..d as usize)?).ok()?,
        String::from_utf16(user.get(..n as usize)?).ok()?,
    ))
}

fn same(a: &str, b: &str) -> bool {
    let a: Vec<_> = a.encode_utf16().collect();
    let b: Vec<_> = b.encode_utf16().collect();
    unsafe {
        CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
            == CSTR_EQUAL
    }
}

// A missing value uses its Windows default. Access errors, malformed data
// and unexpected types must never act like a missing policy.
enum Value {
    Missing,
    Dword(i32),
    Text(String),
}

fn read(path: PCWSTR, name: PCWSTR) -> Option<Value> {
    let mut data = vec![0u16; 32768];
    let mut bytes = size_of_val(data.as_slice()) as u32;
    let mut kind = 0;
    match unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            path,
            name,
            RRF_RT_REG_SZ | RRF_RT_REG_DWORD | RRF_NOEXPAND,
            &mut kind,
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    } {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Some(Value::Missing),
        0 if kind == REG_DWORD && bytes == 4 => Some(Value::Dword(
            i32::from(data[0]) | (i32::from(data[1]) << 16),
        )),
        0 if kind == REG_SZ && bytes.is_multiple_of(2) => {
            data.truncate(bytes as usize / 2);
            if data.pop() != Some(0) {
                return None;
            }
            String::from_utf16(&data).ok().map(Value::Text)
        }
        _ => None,
    }
}

fn value(path: PCWSTR, name: PCWSTR, default: &str) -> Option<String> {
    Some(match read(path, name)? {
        Value::Missing => default.to_owned(),
        Value::Dword(n) => n.to_string(),
        Value::Text(s) => s,
    })
}

fn snapshot() -> Option<Vec<u8>> {
    let mut saved = Vec::new();
    for name in crate::power_journal::NAMES {
        let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
        let (kind, text, number) = match read(WINLOGON, wide.as_ptr())? {
            Value::Missing => (-1, None, None),
            Value::Dword(n) => (4, None, Some(n)),
            Value::Text(s) if !s.contains('\0') => (1, Some(s), None),
            _ => return None,
        };
        saved.push(serde_json::json!({"name":name,"kind":kind,"text":text,"number":number}));
    }
    serde_json::to_vec(&saved).ok()
}

// Only the four non-secret, restorable settings are copied to the journal.
#[unsafe(no_mangle)]
extern "system" fn rd_logon_snapshot(accept: extern "system" fn(*const u8, i32) -> i32) -> i32 {
    let Some(bytes) = snapshot().filter(|v| v.len() <= 1024 * 1024) else {
        return 0;
    };
    accept(bytes.as_ptr(), bytes.len() as i32)
}

fn existing_secret(probe: extern "system" fn() -> i32) -> Option<bool> {
    // Query metadata only. Never allocate a buffer for this value.
    let mut size = 0;
    match unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            WINLOGON,
            w!("DefaultPassword"),
            RRF_RT_ANY | RRF_NOEXPAND,
            null_mut(),
            null_mut(),
            &mut size,
        )
    } {
        0 => Some(true),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => match probe() {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        _ => None,
    }
}

fn notice(text: &str) -> bool {
    text.chars().any(|c| c != '\0' && !c.is_whitespace())
}

fn boot_ready() -> bool {
    // Only protection disabled or a TPM-only protector permits a prediction.
    // Unknown, PIN-only and startup-key volumes require manual interaction.
    const STATUS: &str = r#"
        $ErrorActionPreference = 'Stop'
        $v = @(Get-CimInstance -Namespace root/CIMV2/Security/MicrosoftVolumeEncryption -ClassName Win32_EncryptableVolume | Where-Object DriveLetter -eq $env:SystemDrive)
        if ($v.Count -ne 1) { exit 1 }
        if ($v[0].ProtectionStatus -eq 0) { 'unattended' }
        elseif ($v[0].ProtectionStatus -eq 1) {
            $p = Invoke-CimMethod -InputObject $v[0] -MethodName GetKeyProtectors -Arguments @{KeyProtectorType=[uint32]1}
            if ($p.ReturnValue -eq 0 -and $p.VolumeKeyProtectorID.Count -gt 0) { 'unattended' }
        }
    "#;
    crate::cim::query(STATUS).as_deref() == Some("unattended")
}

fn inspect(
    sid: PCWSTR,
    pending: bool,
    probe: extern "system" fn() -> i32,
    display: &mut [u16; 520],
) -> Option<i32> {
    let (domain, name) = account(sid)?;
    let mut machine = [0u16; 256];
    let mut size = machine.len() as u32;
    if unsafe { GetComputerNameExW(ComputerNameNetBIOS, machine.as_mut_ptr(), &mut size) } == 0
        || size == 0
    {
        return None;
    }
    let machine = String::from_utf16(machine.get(..size as usize)?).ok()?;
    let local = same(&domain, &machine);
    let automatic = match value(WINLOGON, w!("AutoAdminLogon"), "0")?.as_str() {
        "1" => true,
        "0" | "" => false,
        _ => return None,
    };
    let secret = existing_secret(probe)?;
    let interactive = notice(&value(POLICY, w!("legalnoticetext"), "")?)
        || notice(&value(POLICY, w!("legalnoticecaption"), "")?)
        || value(POLICY, w!("scforceoption"), "0")?
            .trim()
            .parse::<i32>()
            .ok()?
            != 0;
    let mut facts = (u32::from(local) * LOCAL)
        | (u32::from(pending) * PENDING)
        | (u32::from(automatic) * AUTOMATIC)
        | (u32::from(secret) * SECRET)
        | (u32::from(interactive) * INTERACTIVE);
    if local && automatic && secret && !interactive {
        let saved = value(WINLOGON, w!("DefaultDomainName"), "")?;
        if (matches!(saved.as_str(), "" | ".") || same(&saved, &machine))
            && same(&value(WINLOGON, w!("DefaultUserName"), "")?, &name)
            && value(WINLOGON, w!("AutoLogonCount"), "1")?
                .trim()
                .parse::<i32>()
                .ok()?
                > 0
        {
            facts |= MATCHING;
        }
    }
    let full: Vec<_> = format!("{domain}\\{name}")
        .encode_utf16()
        .chain([0])
        .collect();
    display.get_mut(..full.len())?.copy_from_slice(&full);
    Some(preflight(facts, boot_ready))
}

/// # Safety
/// The host lends the verified caller SID and a 520-unit output buffer
/// exclusively for the duration of this synchronous call.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_power_preflight_v2(
    sid: PCWSTR,
    len: i32,
    pending: i32,
    probe: extern "system" fn() -> i32,
    display: &mut [u16; 520],
) -> i32 {
    display.fill(0);
    if sid.is_null() || !(1..=184).contains(&len) || !matches!(pending, 0 | 1) {
        return -1;
    }
    let text = unsafe { std::slice::from_raw_parts(sid, len as usize + 1) };
    if text.last() != Some(&0) || text[..len as usize].contains(&0) {
        return -1;
    }
    if text
        .iter()
        .copied()
        .eq("S-1-5-18".encode_utf16().chain([0]))
    {
        return 5;
    }
    inspect(sid, pending == 1, probe, display).unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_nonempty_notice_requires_interaction() {
        assert!(!notice("\0 \0\t\r\n\0"));
        assert!(notice("\0 Please acknowledge this notice.\0"));
    }

    #[test]
    fn system_and_malformed_callers_never_probe_accounts() {
        extern "system" fn unused() -> i32 {
            -1
        }
        let mut display = [1; 520];
        assert_eq!(
            unsafe { rd_power_preflight_v2(w!("S-1-5-18"), 8, 0, unused, &mut display) },
            5
        );
        assert_eq!(display[0], 0);
        assert_eq!(
            unsafe { rd_power_preflight_v2(w!("S-1-5-18"), 3, 0, unused, &mut display) },
            -1
        );
    }
}
