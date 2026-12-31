//! Synchronous Explorer integration on the host's bounded STA workers.
//! No COM reference or shell item survives the authorized request.
use std::{collections::HashSet, mem::size_of, path::Path, ptr::null_mut, time::Instant};
use windows::{
    Win32::{
        Foundation::{E_ABORT, E_FAIL, E_INVALIDARG, POINT, RECT},
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint},
        System::{Com::*, Variant::VARIANT},
        UI::{Accessibility::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{BSTR, Interface, PCWSTR, Result},
};

type Report = extern "system" fn(*const u16, i32, i32) -> i32;
type Cancelled = extern "system" fn() -> i32;

pub(super) struct Apartment;
impl Apartment {
    pub(super) fn open() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

fn shell() -> Result<(IShellDispatch, IShellWindows)> {
    unsafe {
        let app: IShellDispatch = CoCreateInstance(&Shell, None, CLSCTX_ALL)?;
        let windows = app.Windows()?.cast()?;
        Ok((app, windows))
    }
}
fn text(value: BSTR) -> Result<String> {
    String::from_utf16(&value).map_err(|_| E_INVALIDARG.into())
}
fn area(point: POINT) -> Result<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONULL);
        if monitor.0.is_null() || !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return Err(E_INVALIDARG.into());
        }
    }
    Ok(info.rcWork)
}

fn hit(point: POINT) -> Result<Option<(String, IUIAutomationElement)>> {
    unsafe {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let walker = automation.ControlViewWalker()?;
        let mut item = automation.ElementFromPoint(point)?;
        for _ in 0..8 {
            let kind = item.CurrentControlType()?;
            if kind == UIA_ListItemControlTypeId || kind == UIA_DataItemControlTypeId {
                return Ok(Some((text(item.CurrentName()?)?, item)));
            }
            if kind == UIA_WindowControlTypeId {
                break;
            }
            let Ok(parent) = walker.GetParentElement(&item) else {
                break;
            };
            item = parent;
        }
    }
    Ok(None)
}
fn selected_names(element: &IUIAutomationElement) -> Result<HashSet<String>> {
    unsafe {
        let item: IUIAutomationSelectionItemPattern =
            element.GetCurrentPatternAs(UIA_SelectionItemPatternId)?;
        let pattern: IUIAutomationSelectionPattern = item
            .CurrentSelectionContainer()?
            .GetCurrentPatternAs(UIA_SelectionPatternId)?;
        let selection = pattern.GetCurrentSelection()?;
        (0..selection.Length()?)
            .map(|i| text(selection.GetElement(i)?.CurrentName()?))
            .collect()
    }
}

fn paths(items: FolderItems, names: Option<&HashSet<String>>) -> Result<Vec<String>> {
    let mut found = Vec::new();
    unsafe {
        for i in 0..items.Count()? {
            let item = items.Item(&VARIANT::from(i))?;
            if item.IsFileSystem()?.0 != 0 {
                if let Some(names) = names
                    && !names.contains(&text(item.Name()?)?)
                {
                    continue;
                }
                found.push(text(item.Path()?)?);
            }
        }
    }
    Ok(found)
}

fn matching_item(folder: &Folder, name: &str, directory: bool) -> Result<Option<String>> {
    if name.is_empty() {
        return Ok(None);
    }
    unsafe {
        let items = folder.Items()?;
        for i in 0..items.Count()? {
            let item = items.Item(&VARIANT::from(i))?;
            if text(item.Name()?)? == name
                && item.IsFileSystem()?.0 != 0
                && (!directory || item.IsFolder()?.0 != 0)
            {
                return Ok(Some(text(item.Path()?)?));
            }
        }
    }
    Ok(None)
}

// Explorer can still report the last selection after a click. Never export it
// unless it includes the item under the pointer.
fn selection(hit: String, selected: Vec<String>) -> Vec<String> {
    let actual: Vec<_> = hit.encode_utf16().collect();
    if selected.iter().any(|s| {
        let other: Vec<_> = s.encode_utf16().collect();
        unsafe {
            windows_sys::Win32::Globalization::CompareStringOrdinal(
                actual.as_ptr(),
                actual.len() as i32,
                other.as_ptr(),
                other.len() as i32,
                1,
            ) == 2
        }
    }) {
        selected
    } else {
        vec![hit]
    }
}

struct Context {
    directory: String,
    desktop: bool,
    paths: Vec<String>,
}

fn query(point: POINT, target: bool, desktop: String) -> Result<Context> {
    area(point)?;
    let _sta = Apartment::open()?;
    let window = unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) };
    if window.0.is_null() {
        return Err(E_FAIL.into());
    }
    let item = hit(point)?;
    let name = item.as_ref().map_or("", |i| i.0.as_str());
    let (shell, windows) = shell()?;
    unsafe {
        for i in 0..windows.Count()? {
            let browser: IWebBrowserApp = windows.Item(&VARIANT::from(i))?.cast()?;
            if browser.HWND()?.0 != window.0 as isize {
                continue;
            }
            let view: IShellFolderViewDual = browser.Document()?.cast()?;
            let folder = view.Folder()?;
            let directory = text(folder.cast::<Folder2>()?.Self_()?.Path()?)?;
            let base = Path::new(&directory);
            if !base.is_absolute() || !base.is_dir() {
                return Err(E_FAIL.into());
            }
            if target {
                return Ok(Context {
                    directory: matching_item(&folder, name, true)?.unwrap_or(directory),
                    desktop: false,
                    paths: vec![],
                });
            }
            let paths = match &item {
                None => vec![],
                Some(_) => {
                    let picked = paths(view.SelectedItems()?, None)?;
                    let Some(hit) = matching_item(&folder, name, false)? else {
                        continue;
                    };
                    selection(hit, picked)
                }
            };
            return Ok(Context {
                directory,
                desktop: false,
                paths,
            });
        }
        let mut class = [0u16; 256];
        let count = GetClassNameW(window, &mut class) as usize;
        if !matches!(
            String::from_utf16_lossy(&class[..count]).as_str(),
            "Progman" | "WorkerW"
        ) {
            return Err(E_FAIL.into());
        }
        let folder = shell.NameSpace(&VARIANT::from(0))?;
        if target {
            let child = matching_item(&folder, name, true)?;
            return Ok(Context {
                desktop: child.is_none(),
                directory: child.unwrap_or(desktop),
                paths: vec![],
            });
        }
        let mut selected = vec![];
        if let Some((name, element)) = item {
            let mut names = selected_names(&element).unwrap_or_default();
            if !names.contains(&name) {
                names.clear();
                names.insert(name);
            }
            selected = paths(folder.Items()?, Some(&names))?;
        }
        Ok(Context {
            directory: desktop,
            desktop: false,
            paths: selected,
        })
    }
}

/// # Safety
/// Caller provides a UTF-16 desktop path and a synchronous collector.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_explorer_query(
    x: i32,
    y: i32,
    target: i32,
    desktop: *const u16,
    len: i32,
    report: Report,
) -> i32 {
    if desktop.is_null() || !(1..=32767).contains(&len) {
        return E_INVALIDARG.0;
    }
    let Ok(base) = String::from_utf16(unsafe { std::slice::from_raw_parts(desktop, len as usize) })
    else {
        return E_INVALIDARG.0;
    };
    let result = query(POINT { x, y }, target == 1, base);
    let ctx = match result {
        Ok(c) => c,
        Err(e) => return e.code().0,
    };
    let emit = |s: String, kind| {
        let wide: Vec<_> = s.encode_utf16().collect();
        !wide.is_empty()
            && !wide.contains(&0)
            && report(wide.as_ptr(), wide.len() as i32, kind) == 0
    };
    if !emit(ctx.directory, i32::from(ctx.desktop)) || !ctx.paths.into_iter().all(|s| emit(s, 2)) {
        return E_ABORT.0;
    }
    0
}

struct Pidl(*mut Common::ITEMIDLIST);
impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) }
    }
}
fn positions(point: POINT, spacing: POINT, bounds: RECT, count: usize) -> Vec<POINT> {
    let dx = i64::from(spacing.x.max(1));
    let dy = i64::from(spacing.y.max(1));
    let columns = ((i64::from(bounds.right) - point.x as i64) / dx).max(1);
    (0..count as i64)
        .map(|i| POINT {
            x: (point.x as i64 + i % columns * dx) as i32,
            y: (point.y as i64 + i / columns * dy)
                .min(bounds.bottom as i64 - dy)
                .max(i32::MIN as i64) as i32,
        })
        .collect()
}

fn position(point: POINT, paths: &[u16], cancelled: Cancelled) -> Result<()> {
    let area = area(point)?;
    let _sta = Apartment::open()?;
    let (_shell, windows) = shell()?;
    let check = || {
        if cancelled() != 0 {
            Err(windows::core::Error::from(E_ABORT))
        } else {
            Ok(())
        }
    };
    unsafe {
        let zero = VARIANT::from(0);
        let mut hwnd = 0;
        let desktop: IServiceProvider = windows
            .FindWindowSW(&zero, &zero, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?
            .cast()?;
        let browser: IShellBrowser = desktop.QueryService(&SID_STopLevelBrowser)?;
        let view: IFolderView = browser.QueryActiveShellView()?.cast()?;
        let mut spacing = POINT::default();
        view.GetSpacing(&mut spacing)?;
        let mut ids = Vec::new();
        for path in paths.split_inclusive(|c| *c == 0) {
            check()?;
            if path.len() < 2 || path.last() != Some(&0) || ids.len() >= 256 {
                return Err(E_INVALIDARG.into());
            }
            let mut id = null_mut();
            SHParseDisplayName(PCWSTR(path.as_ptr()), None, &mut id, 0, None)?;
            ids.push(Pidl(id));
        }
        let children: Vec<_> = ids
            .iter()
            .map(|id| ILFindLastID(id.0).cast_const())
            .collect();
        let start = Instant::now();
        while children.iter().any(|id| view.GetItemPosition(*id).is_err()) {
            check()?;
            if start.elapsed().as_secs() >= 5 {
                return Err(windows::core::HRESULT(0x800705b4u32 as i32).into());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let points = positions(point, spacing, area, children.len());
        check()?;
        view.SelectAndPositionItems(
            children.len() as u32,
            children.as_ptr(),
            Some(points.as_ptr()),
            0x400000a1,
        )
    }
}

/// # Safety
/// Paths are the host's validated top-level desktop items, nul-terminated.
/// The host supplies the original cancellation/desktop guard for this request.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_explorer_position(
    x: i32,
    y: i32,
    paths: *const u16,
    len: i32,
    cancelled: Cancelled,
) -> i32 {
    if paths.is_null() || !(2..=256 * 32768).contains(&len) {
        return E_INVALIDARG.0;
    }
    position(
        POINT { x, y },
        unsafe { std::slice::from_raw_parts(paths, len as usize) },
        cancelled,
    )
    .err()
    .map_or(0, |e| e.code().0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_selection_is_replaced_and_negative_coordinates_wrap() {
        let selected = vec!["A".into(), "B".into()];
        assert_eq!(selection("a".into(), selected.clone()), selected);
        assert_eq!(selection("C".into(), selected), ["C"]);
        let p = positions(
            POINT { x: -200, y: 40 },
            POINT { x: 100, y: 64 },
            RECT {
                left: -1600,
                right: 0,
                bottom: 150,
                top: 0,
            },
            3,
        );
        assert_eq!(
            p.iter().map(|p| (p.x, p.y)).collect::<Vec<_>>(),
            [(-200, 40), (-100, 40), (-200, 86)]
        );
    }
}
