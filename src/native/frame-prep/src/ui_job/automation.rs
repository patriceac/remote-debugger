//! Windows UIA providers run in a disposable STA. Inspection never activates
//! another window, invokes a control, or requests a value pattern.
use crate::{desktop_state, explorer::Apartment, resources};
use serde_json::{Value, json};
use std::io;
use windows::Win32::{
    Foundation::HWND,
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    UI::Accessibility::*,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};

fn target_pid(args: &Value) -> io::Result<u32> {
    args["pid"]
        .as_u64()
        .filter(|n| (1..=i32::MAX as u64).contains(n))
        .map(|n| n as u32)
        .ok_or(io::ErrorKind::InvalidInput.into())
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

fn inspect(
    root: &IUIAutomationElement,
    rule: &IUIAutomationCondition,
    pid: u32,
) -> io::Result<Vec<Value>> {
    unsafe {
        if root.CurrentProcessId()? != pid as i32 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let items = root.FindAll(TreeScope_Descendants, rule)?;
        let mut rows = Vec::new();
        for index in 0..items.Length()?.min(250) {
            let item = items.GetElement(index)?;
            if item.CurrentProcessId()? != pid as i32 {
                continue;
            }
            let password = item.CurrentIsPassword()?.as_bool();
            let id = item.CurrentAutomationId()?.to_string();
            let name = if password {
                "<password>".into()
            } else {
                item.CurrentName()?.to_string()
            };
            let enabled = item.CurrentIsEnabled()?.as_bool();
            let bounds = item.CurrentBoundingRectangle()?;
            rows.push(json!({
                "automationId":id, "name":name, "type":control_type(item.CurrentControlType()?),
                "enabled":enabled,
                "bounds":{"x":bounds.left,"y":bounds.top,"width":bounds.right.saturating_sub(bounds.left),
                    "height":bounds.bottom.saturating_sub(bounds.top)}
            }));
        }
        Ok(rows)
    }
}

pub(super) fn run(value: &Value) -> io::Result<Value> {
    let pid = target_pid(value)?;
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _sta = Apartment::open()?;
    let (current, window) = resources::visible_app(pid)?;
    let check = || {
        if !current() || !desktop_state::bound_to_default() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok::<_, io::Error>(())
    };
    check()?;
    let ui: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
    let rule = unsafe { ui.CreateTrueCondition()? };
    check()?;
    let root = unsafe { ui.ElementFromHandle(HWND(window))? };
    let rows = inspect(&root, &rule, pid)?;
    check()?;
    Ok(Value::Array(rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inspect_uses_only_the_process_id_and_programmatic_control_type() {
        assert_eq!(
            control_type(UIA_ListItemControlTypeId),
            "ControlType.ListItem"
        );
        assert_eq!(target_pid(&json!({"pid":5,"name":"Save"})).unwrap(), 5);
        for value in [
            json!({}),
            json!({"pid":0}),
            json!({"pid":-1}),
            json!({"pid":2147483648u32}),
        ] {
            assert!(target_pid(&value).is_err());
        }
    }
}
