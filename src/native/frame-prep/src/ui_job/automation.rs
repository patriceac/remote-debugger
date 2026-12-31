//! Windows UIA calls stay in the disposable helper process on its own STA.
use crate::{desktop_state, explorer::Apartment, input, monitors, resources};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;
use windows::Win32::{
    Foundation::{HWND, POINT},
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        Variant::VARIANT,
    },
    UI::Accessibility::*,
};
use windows_sys::Win32::UI::{
    HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
    WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Args {
    #[serde(default)]
    pid: u32,
    automation_id: Option<String>,
    name: Option<String>,
}

// UIA's localized name is not the programmatic ControlType.* wire value.
fn control_type(id: UIA_CONTROLTYPE_ID) -> String {
    const NAMES: [&str; 41] = [
        "Button",
        "Calendar",
        "CheckBox",
        "ComboBox",
        "Edit",
        "Hyperlink",
        "Image",
        "ListItem",
        "List",
        "Menu",
        "MenuBar",
        "MenuItem",
        "ProgressBar",
        "RadioButton",
        "ScrollBar",
        "Slider",
        "Spinner",
        "StatusBar",
        "Tab",
        "TabItem",
        "Text",
        "ToolBar",
        "ToolTip",
        "Tree",
        "TreeItem",
        "Custom",
        "Group",
        "Thumb",
        "DataGrid",
        "DataItem",
        "Document",
        "SplitButton",
        "Window",
        "Pane",
        "Header",
        "HeaderItem",
        "Table",
        "TitleBar",
        "Separator",
        "SemanticZoom",
        "AppBar",
    ];
    let index = id.0.wrapping_sub(UIA_ButtonControlTypeId.0) as usize;
    format!("ControlType.{}", NAMES.get(index).unwrap_or(&"Custom"))
}

fn inspect(ui: &IUIAutomation, root: &IUIAutomationElement) -> io::Result<Value> {
    unsafe {
        let items = root.FindAll(TreeScope_Descendants, &ui.CreateTrueCondition()?)?;
        let mut rows = Vec::new();
        for index in 0..items.Length()?.min(250) {
            let item = items.GetElement(index)?;
            let bounds = item.CurrentBoundingRectangle()?;
            let name = if item.CurrentIsPassword()?.as_bool() {
                "<password>".into()
            } else {
                item.CurrentName()?.to_string()
            };
            rows.push(json!({
                "automationId":item.CurrentAutomationId()?.to_string(),
                "name":name,
                "type":control_type(item.CurrentControlType()?),
                "enabled":item.CurrentIsEnabled()?.as_bool(),
                "bounds":{"x":bounds.left,"y":bounds.top,"width":bounds.right.saturating_sub(bounds.left),
                    "height":bounds.bottom.saturating_sub(bounds.top)}
            }));
        }
        Ok(Value::Array(rows))
    }
}

fn require_desktop() -> io::Result<()> {
    if unsafe { desktop_state::rd_capture_bound(windows_sys::core::w!("Default"), 7) } != 1 {
        return Err(io::Error::other(
            "Interactive desktop unavailable or secure desktop active; unlock or handle the Windows prompt locally.",
        ));
    }
    Ok(())
}

fn owner(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(window.0, &mut pid);
    }
    pid
}

fn verify_focus(window: HWND, pid: u32) -> io::Result<()> {
    require_desktop()?;
    if pid == 0 || owner(window) != pid || owner(HWND(unsafe { GetForegroundWindow() })) != pid {
        return Err(io::Error::other(
            "Windows refused foreground focus; no input was sent.",
        ));
    }
    Ok(())
}

fn selector(args: &Args) -> io::Result<(UIA_PROPERTY_ID, &str)> {
    let id = args.automation_id.as_deref().unwrap_or_default();
    let name = args.name.as_deref().unwrap_or_default();
    if id.trim().is_empty() && name.trim().is_empty() {
        return Err(io::Error::other("automationId or name is required."));
    }
    Ok(if id.is_empty() {
        (UIA_NamePropertyId, name)
    } else {
        (UIA_AutomationIdPropertyId, id)
    })
}

fn click(ui: &IUIAutomation, window: HWND, args: &Args) -> io::Result<Value> {
    let (property, value) = selector(args)?;
    require_desktop()?;
    let pid = owner(window);
    if args.pid != 0 && input::focus::rd_input_focus(args.pid, window.0) != 1 {
        return Err(io::Error::other(
            "Windows refused foreground focus; no input was sent.",
        ));
    }
    verify_focus(window, pid)?;
    unsafe {
        let rule = ui.CreatePropertyCondition(property, &VARIANT::from(value))?;
        let matches = ui
            .ElementFromHandle(window)?
            .FindAll(TreeScope_Descendants, &rule)?;
        let count = matches.Length()?;
        if count != 1 {
            return Err(io::Error::other(format!(
                "Expected one control; found {count}. Inspect the window."
            )));
        }
        let item = matches.GetElement(0)?;
        let available = item.GetCurrentPropertyValue(UIA_IsInvokePatternAvailablePropertyId)?;
        if bool::try_from(&available)? {
            let invoke =
                item.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?;
            verify_focus(window, pid)?;
            invoke.Invoke()?;
        } else {
            verify_focus(window, pid)?;
            item.SetFocus()?;
            let mut point = POINT::default();
            if !item.GetClickablePoint(&mut point)?.as_bool()
                || monitors::rd_capture_point(point.x, point.y, &mut [0; 32]) != 1
            {
                return Err(io::Error::other(
                    "The control has no visible clickable point.",
                ));
            }
            verify_focus(window, pid)?;
            if input::rd_input_send_pointer(input::CLICK, 1, 0, point.x, point.y) != 1 {
                return Err(io::Error::other("Windows blocked input."));
            }
        }
    }
    Ok(json!({"clicked":true}))
}

pub(super) fn run(operation: &str, args: &Value) -> io::Result<Value> {
    let args: Args = serde_json::from_value(args.clone())?;
    // This process exits after one request. Match the old helper's per-monitor
    // coordinates before any COM provider can create a window.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _sta = Apartment::open()?;
    require_desktop()?;
    let window = if args.pid == 0 && operation == "ui.click" {
        HWND(unsafe { GetForegroundWindow() })
    } else {
        let target = resources::main_window_handles()
            .get(&args.pid)
            .copied()
            .ok_or_else(|| io::Error::other("The process has no main window."))?;
        HWND(target)
    };
    if window.0.is_null() || (args.pid != 0 && owner(window) != args.pid) {
        return Err(io::Error::other("The process has no main window."));
    }
    let ui: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
    match operation {
        "ui.inspect" => inspect(&ui, &unsafe { ui.ElementFromHandle(window)? }),
        "ui.click" => click(&ui, window, &args),
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_control_names_and_unambiguous_selectors() {
        assert_eq!(
            control_type(UIA_ListItemControlTypeId),
            "ControlType.ListItem"
        );
        assert_eq!(control_type(UIA_WindowControlTypeId), "ControlType.Window");
        let mut args = Args {
            pid: 1,
            automation_id: Some("save".into()),
            name: Some("Save".into()),
        };
        assert_eq!(
            selector(&args).unwrap(),
            (UIA_AutomationIdPropertyId, "save")
        );
        args.automation_id = None;
        assert_eq!(selector(&args).unwrap(), (UIA_NamePropertyId, "Save"));
        args.name = Some(" ".into());
        assert!(selector(&args).is_err());
    }
}
