//! Fixed, local, read-only queries for the existing diagnostics protocol.
pub(crate) mod adapters;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::ptr::null;
use windows::core::PCWSTR;
use windows_sys::Win32::{
    Foundation::*,
    NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
    Networking::WinSock::{AF_INET, AF_INET6, SOCKADDR_IN, SOCKADDR_IN6, SOCKET_ADDRESS},
    System::{EventLog::*, Services::*},
};

type Current<'a> = &'a dyn Fn() -> bool;
const LIMIT: usize = 256 * 1024;

// Called on a thread-pool MTA. Only enumerate immediate children of the
// desktop, with the same optional PID filter and 100-window limit as UIA.
pub(super) fn windows(pid: i32, current: Current) -> std::io::Result<Value> {
    use windows::Win32::{
        System::{Com::*, Variant::VARIANT},
        UI::Accessibility::*,
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    let read = || -> windows::core::Result<Vec<Value>> {
        let mut rows = Vec::new();
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let _apt = Apartment;
            let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let filter = if pid > 0 {
                ui.CreatePropertyCondition(UIA_ProcessIdPropertyId, &VARIANT::from(pid))?
            } else {
                ui.CreateTrueCondition()?
            };
            let entries = ui.GetRootElement()?.FindAll(TreeScope_Children, &filter)?;
            for i in 0..entries.Length()?.min(100) {
                if !current() {
                    break;
                }
                let item = entries.GetElement(i)?;
                let owner = item.CurrentProcessId()?;
                let name = if item.CurrentIsPassword()?.as_bool() {
                    "<password>".into()
                } else {
                    item.CurrentName()?.to_string()
                };
                let hwnd = item.CurrentNativeWindowHandle()?.0 as i32;
                rows.push(json!({"pid":owner,"name":name,"handle":hwnd}));
            }
        }
        Ok(rows)
    };
    if !current() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    let rows = read().map_err(std::io::Error::other)?;
    if !current() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    Ok(Value::Array(rows))
}

fn check(current: Current) -> Result<(), u32> {
    if !current() {
        Err(ERROR_CANCELLED)
    } else {
        Ok(())
    }
}

fn bounded(value: &Value) -> Vec<u16> {
    let json = value.to_string();
    let mut chars = json.encode_utf16();
    let mut text: Vec<_> = chars.by_ref().take(LIMIT).collect();
    if chars.next().is_some() {
        if matches!(text.last(), Some(0xd800..=0xdbff)) {
            text.pop();
        }
        text.extend("\n[output truncated at 256 Ki characters]".encode_utf16());
    } else {
        text.extend([13, 10]);
    }
    text
}

fn collect(kind: i32, count: i32, current: Current) -> Result<Value, u32> {
    check(current)?;
    match kind {
        1 => network(current),
        2 => services(current),
        3 | 4 => events(kind == 4, count.clamp(1, 100), current),
        _ => Err(ERROR_INVALID_PARAMETER),
    }
}

/// Keep the established command-shaped result for local read-only queries.
pub(super) fn read(operation: &str, args: &Value, current: Current) -> std::io::Result<Value> {
    let kind = match operation {
        "network" => 1,
        "services" => 2,
        "events" => match args.get("log").map(Value::as_str) {
            None | Some(Some("Application")) => 3,
            Some(Some("System")) => 4,
            _ => return Err(std::io::ErrorKind::InvalidInput.into()),
        },
        _ => return Err(std::io::ErrorKind::Unsupported.into()),
    };
    let count = args["count"].as_i64().unwrap_or(30).clamp(1, 100) as i32;
    let (exit, out, error) = match collect(kind, count, current) {
        Ok(value) => (0, String::from_utf16_lossy(&bounded(&value)), String::new()),
        Err(ERROR_CANCELLED) => return Err(std::io::ErrorKind::Interrupted.into()),
        Err(code) => (
            1,
            String::new(),
            std::io::Error::from_raw_os_error(code as i32).to_string(),
        ),
    };
    if !current() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    Ok(json!({"pid":std::process::id(),"exitCode":exit,"stdout":out,"stderr":error}))
}

// ConvertTo-Json on one pipeline item returns a bare object.
fn rows(mut list: Vec<Value>) -> Value {
    if list.len() == 1 {
        list.remove(0)
    } else {
        Value::Array(list)
    }
}

// SAFETY: the pointer belongs to the current Windows enumeration buffer.
pub(super) unsafe fn wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let text = PCWSTR(p);
    String::from_utf16_lossy(unsafe { text.as_wide() })
}

struct Service(SC_HANDLE);
impl Drop for Service {
    fn drop(&mut self) {
        unsafe {
            CloseServiceHandle(self.0);
        }
    }
}

fn services(current: Current) -> Result<Value, u32> {
    unsafe {
        let handle = OpenSCManagerW(
            null(),
            null(),
            SC_MANAGER_ENUMERATE_SERVICE | SC_MANAGER_CONNECT,
        );
        if handle.is_null() {
            return Err(GetLastError());
        }
        let manager = Service(handle);
        let mut list = Vec::new();
        // SCM's maximum page and query sizes. u64 storage aligns the returned structures.
        let mut page = vec![0u64; 256 * 1024 / 8];
        let mut config = [0u64; 8192 / 8];
        let mut resume = 0;
        loop {
            let (mut needed, mut count) = (0, 0);
            let ok = EnumServicesStatusExW(
                manager.0,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                page.as_mut_ptr().cast(),
                size_of_val(&page[..]) as u32,
                &mut needed,
                &mut count,
                &mut resume,
                null(),
            );
            if ok == 0 {
                let error = GetLastError();
                if error != ERROR_MORE_DATA || count == 0 {
                    return Err(error);
                }
            }
            let entries = std::slice::from_raw_parts(
                page.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>(),
                count as usize,
            );
            for item in entries {
                check(current)?;
                let service = OpenServiceW(manager.0, item.lpServiceName, SERVICE_QUERY_CONFIG);
                let mut start = None;
                if !service.is_null() {
                    let service = Service(service);
                    let data = config.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
                    if QueryServiceConfigW(
                        service.0,
                        data,
                        size_of_val(&config) as u32,
                        &mut needed,
                    ) != 0
                    {
                        start = Some((*data).dwStartType);
                    }
                }
                list.push(
                    json!({"Name":wide(item.lpServiceName), "DisplayName":wide(item.lpDisplayName),
                    "Status":item.ServiceStatusProcess.dwCurrentState, "StartType":start}),
                );
            }
            if ok != 0 {
                break;
            }
        }
        list.sort_by_cached_key(|row| row["Name"].as_str().unwrap_or_default().to_lowercase());
        Ok(rows(list))
    }
}

pub(super) unsafe fn ip(addr: &SOCKET_ADDRESS) -> Option<IpAddr> {
    let len = usize::try_from(addr.iSockaddrLength).ok()?;
    let ptr = addr.lpSockaddr;
    if ptr.is_null() || len < size_of::<u16>() {
        return None;
    }
    unsafe {
        match ptr.cast::<u16>().read_unaligned() {
            AF_INET if len >= size_of::<SOCKADDR_IN>() => {
                let v4 = ptr
                    .cast::<SOCKADDR_IN>()
                    .read_unaligned()
                    .sin_addr
                    .S_un
                    .S_addr;
                Some(Ipv4Addr::from(v4.to_ne_bytes()).into())
            }
            AF_INET6 if len >= size_of::<SOCKADDR_IN6>() => Some(
                Ipv6Addr::from(ptr.cast::<SOCKADDR_IN6>().read_unaligned().sin6_addr.u.Byte).into(),
            ),
            _ => None,
        }
    }
}

pub(super) fn visit_adapters(
    flags: u32,
    mut visit: impl FnMut(&IP_ADAPTER_ADDRESSES_LH) -> Result<bool, u32>,
) -> Result<bool, u32> {
    let mut size = 15 * 1024u32;
    for _ in 0..4 {
        if size > 16 * 1024 * 1024 {
            return Err(ERROR_BUFFER_OVERFLOW);
        }
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let mut next = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        unsafe {
            match GetAdaptersAddresses(
                0,
                flags | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST,
                null(),
                next,
                &mut size,
            ) {
                ERROR_BUFFER_OVERFLOW => continue,
                ERROR_NO_DATA => return Ok(false),
                ERROR_SUCCESS => (),
                error => return Err(error),
            }
            while let Some(adapter) = next.as_ref() {
                if visit(adapter)? {
                    return Ok(true);
                }
                next = adapter.Next;
            }
        }
        return Ok(false);
    }
    Err(ERROR_BUFFER_OVERFLOW)
}

fn network(current: Current) -> Result<Value, u32> {
    let (mut adapters, mut stats) = (Vec::new(), Vec::new());
    visit_adapters(GAA_FLAG_INCLUDE_GATEWAYS, |adapter| unsafe {
        check(current)?;
        if adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
            return Ok(false);
        }
        let name = wide(adapter.FriendlyName);
        let mut row = MIB_IF_ROW2 {
            InterfaceLuid: adapter.Luid,
            ..Default::default()
        };
        if GetIfEntry2(&mut row) == ERROR_SUCCESS {
            stats.push(
                json!({"Name":name, "ReceivedBytes":row.InOctets, "SentBytes":row.OutOctets}),
            );
        }
        if adapter.OperStatus != IfOperStatusUp {
            return Ok(false);
        }
        let (mut ips, mut gateways, mut dns4, mut dns6) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut p = adapter.FirstUnicastAddress;
        while let Some(a) = p.as_ref() {
            if let Some(IpAddr::V4(v)) = ip(&a.Address) {
                ips.push(json!({"IPAddress":v,"PrefixLength":a.OnLinkPrefixLength}));
            }
            p = a.Next;
        }
        let mut p = adapter.FirstGatewayAddress;
        while let Some(a) = p.as_ref() {
            if let Some(IpAddr::V4(v)) = ip(&a.Address) {
                gateways.push(json!({"NextHop":v}));
            }
            p = a.Next;
        }
        let mut p = adapter.FirstDnsServerAddress;
        while let Some(a) = p.as_ref() {
            match ip(&a.Address) {
                Some(IpAddr::V4(v)) => dns4.push(v),
                Some(IpAddr::V6(v)) => dns6.push(v),
                None => (),
            }
            p = a.Next;
        }
        adapters.push(json!({"InterfaceAlias":name, "IPv4Address":ips, "IPv4DefaultGateway":gateways,
                    "DNSServer":[{"AddressFamily":AF_INET,"ServerAddresses":dns4},{"AddressFamily":AF_INET6,"ServerAddresses":dns6}]}));
        Ok(false)
    })?;
    Ok(json!({"Adapters":adapters,"Statistics":stats}))
}

struct Event(EVT_HANDLE);
impl Event {
    fn new(raw: EVT_HANDLE) -> Result<Self, u32> {
        if raw == 0 {
            Err(unsafe { GetLastError() })
        } else {
            Ok(Self(raw))
        }
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            EvtClose(self.0);
        }
    }
}

fn message(publisher: &Event, event: &Event, flag: u32) -> Option<String> {
    let mut buffer = vec![0u16; 512];
    let mut used = 0;
    for _ in 0..2 {
        unsafe {
            if EvtFormatMessage(
                publisher.0,
                event.0,
                0,
                0,
                null(),
                flag,
                buffer.len() as u32,
                buffer.as_mut_ptr(),
                &mut used,
            ) != 0
            {
                let text = buffer.get(..used as usize)?;
                return Some(String::from_utf16_lossy(
                    text.strip_suffix(&[0]).unwrap_or(text),
                ));
            }
            if GetLastError() != ERROR_INSUFFICIENT_BUFFER || used as usize > LIMIT {
                break;
            }
            buffer.resize(used as usize, 0);
        }
    }
    None
}

fn event_record(ctx: &Event, event: &Event) -> Result<Value, u32> {
    // All pointers inside the system variants borrow this buffer until projection completes.
    let mut fields = vec![EVT_VARIANT::default(); 128];
    let (mut bytes, mut n) = (0, 0);
    unsafe {
        loop {
            let capacity = size_of_val(&fields[..]) as u32;
            if EvtRender(
                ctx.0,
                event.0,
                EvtRenderEventValues,
                capacity,
                fields.as_mut_ptr().cast(),
                &mut bytes,
                &mut n,
            ) != 0
            {
                break;
            }
            let error = GetLastError();
            if error != ERROR_INSUFFICIENT_BUFFER || bytes <= capacity || bytes > 1024 * 1024 {
                return Err(error);
            }
            fields.resize(
                (bytes as usize).div_ceil(size_of::<EVT_VARIANT>()),
                EVT_VARIANT::default(),
            );
        }
        if n <= EvtSystemTimeCreated as u32 {
            return Err(ERROR_INVALID_DATA);
        }
        let provider = &fields[EvtSystemProviderName as usize];
        let time = &fields[EvtSystemTimeCreated as usize];
        let id = &fields[EvtSystemEventID as usize];
        if provider.Type != EvtVarTypeString as u32
            || provider.Anonymous.StringVal.is_null()
            || id.Type != EvtVarTypeUInt16 as u32
        {
            return Err(ERROR_INVALID_DATA);
        }
        let name = provider.Anonymous.StringVal;
        // A provider can be uninstalled while historical records are still available.
        let publisher = Event::new(EvtOpenPublisherMetadata(0, name, null(), 0, 0)).ok();
        let format = |flag| publisher.as_ref().and_then(|p| message(p, event, flag));
        let created = (time.Type == EvtVarTypeFileTime as u32).then(|| {
            let millis = (time.Anonymous.FileTimeVal / 10_000) as i64 - 11_644_473_600_000;
            format!("/Date({millis})/")
        });
        Ok(
            json!({"TimeCreated":created,"Id":id.Anonymous.UInt16Val,"LevelDisplayName":format(EvtFormatMessageLevel),
            "ProviderName":wide(name),"Message":format(EvtFormatMessageEvent)}),
        )
    }
}

fn events(system: bool, count: i32, current: Current) -> Result<Value, u32> {
    let channel = if system {
        windows_sys::w!("System")
    } else {
        windows_sys::w!("Application")
    };
    let query = Event::new(unsafe {
        EvtQuery(
            0,
            channel,
            null(),
            EvtQueryChannelPath | EvtQueryReverseDirection,
        )
    })?;
    let ctx = Event::new(unsafe { EvtCreateRenderContext(0, null(), EvtRenderContextSystem) })?;
    let mut list = Vec::new();
    let mut units = 0;
    for _ in 0..count {
        check(current)?;
        let (mut raw, mut returned) = (0, 0);
        if unsafe { EvtNext(query.0, 1, &mut raw, 1000, 0, &mut returned) } == 0 {
            let error = unsafe { GetLastError() };
            if error == ERROR_NO_MORE_ITEMS && !list.is_empty() {
                break;
            }
            return Err(error);
        }
        let event = Event::new(raw)?;
        let value = event_record(&ctx, &event)?;
        units += value.to_string().encode_utf16().count();
        list.push(value);
        if units > LIMIT {
            break;
        }
    }
    Ok(rows(list))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancelled_and_unknown_queries_never_open_windows_handles() {
        for kind in 1..=4 {
            assert_eq!(collect(kind, 30, &|| false), Err(ERROR_CANCELLED));
        }
        assert_eq!(collect(5, 30, &|| true), Err(ERROR_INVALID_PARAMETER));
        assert!(read("events", &json!({"log":"Security"}), &|| true).is_err());
    }

    #[test]
    fn single_record_and_utf16_limit_match_controller_contract() {
        let row = json!({"Id":12,"Message":"ok"});
        assert_eq!(rows(vec![row.clone()]), row);
        assert!(rows(vec![row.clone(), row]).is_array());
        let long = Value::String("x".repeat(LIMIT - 2) + "📦");
        let text = String::from_utf16(&bounded(&long)).unwrap();
        assert!(text.ends_with("\n[output truncated at 256 Ki characters]"));
    }

    #[test]
    fn socket_view_checks_family_length_and_byte_order() {
        let mut v4 = SOCKADDR_IN {
            sin_family: AF_INET,
            ..Default::default()
        };
        v4.sin_addr.S_un.S_addr = u32::from_ne_bytes([192, 0, 2, 1]);
        let mut socket = SOCKET_ADDRESS {
            lpSockaddr: (&raw mut v4).cast(),
            iSockaddrLength: size_of::<SOCKADDR_IN>() as i32,
        };
        assert_eq!(unsafe { ip(&socket) }.unwrap().to_string(), "192.0.2.1");
        socket.iSockaddrLength -= 1;
        assert!(unsafe { ip(&socket) }.is_none());
    }
}
