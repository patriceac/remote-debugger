//! Windows UIA providers run in a disposable STA. Inspection never activates
//! another window, invokes a control, or requests a value pattern.
use crate::{desktop_state, explorer::Apartment, resources};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io, thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HWND,
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        Variant::VARIANT,
    },
    UI::Accessibility::*,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Args {
    pid: u32,
    automation_id: Option<String>,
    name: Option<String>,
    enabled: Option<bool>,
    #[serde(default)]
    pub(super) wait_ms: u32,
}

impl Args {
    pub(super) fn parse(value: &Value) -> io::Result<Self> {
        let args: Self = serde_json::from_value(value.clone())?;
        if !(1..=i32::MAX as u32).contains(&args.pid)
            || args.wait_ms > 30000
            || (args.enabled.is_some() || args.wait_ms != 0) && !args.filtered()
            || [&args.automation_id, &args.name]
                .into_iter()
                .flatten()
                .any(|s| s.trim().is_empty() || s.len() > 512 || s.contains('\0'))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(args)
    }

    fn filtered(&self) -> bool {
        self.automation_id.is_some() || self.name.is_some()
    }

    fn matches(&self, id: &str, name: &str, enabled: bool, password: bool) -> bool {
        !(password && self.filtered())
            && self.automation_id.as_deref().is_none_or(|s| s == id)
            && self.name.as_deref().is_none_or(|s| s == name)
            && self.enabled.is_none_or(|v| v == enabled)
    }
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
    args: &Args,
) -> io::Result<Vec<Value>> {
    unsafe {
        if root.CurrentProcessId()? != args.pid as i32 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let items = root.FindAll(TreeScope_Descendants, rule)?;
        let mut rows = Vec::new();
        for index in 0..items.Length()?.min(250) {
            let item = items.GetElement(index)?;
            if item.CurrentProcessId()? != args.pid as i32 {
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
            if !args.matches(&id, &name, enabled, password) {
                continue;
            }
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
    let args = Args::parse(value)?;
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _sta = Apartment::open()?;
    let (current, window) = resources::visible_app(args.pid)?;
    let check = || {
        if !current() || !desktop_state::bound_to_default() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok::<_, io::Error>(())
    };
    check()?;
    let ui: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
    // Ask the provider for the target first so unrelated controls cannot
    // displace it from the 250-row inspection budget.
    let rule = unsafe {
        if let Some(id) = &args.automation_id {
            ui.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(id.as_str()))?
        } else if let Some(name) = &args.name {
            ui.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(name.as_str()))?
        } else {
            ui.CreateTrueCondition()?
        }
    };
    let deadline = Instant::now() + Duration::from_millis(args.wait_ms.into());
    loop {
        check()?;
        let root = unsafe { ui.ElementFromHandle(HWND(window))? };
        let rows = inspect(&root, &rule, &args)?;
        check()?;
        let left = deadline.saturating_duration_since(Instant::now());
        if !rows.is_empty() || left.is_zero() {
            return Ok(Value::Array(rows));
        }
        thread::sleep(left.min(Duration::from_millis(250)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_inspection_uses_exact_selectors_and_skips_passwords() {
        assert_eq!(
            control_type(UIA_ListItemControlTypeId),
            "ControlType.ListItem"
        );
        let args = Args::parse(
            &json!({"pid":5,"automationId":"save","name":"Save","enabled":true,"waitMs":500}),
        )
        .unwrap();
        assert!(args.matches("save", "Save", true, false));
        assert!(!args.matches("save", "Save", false, false));
        assert!(!args.matches("save", "Other", true, false));
        assert!(!args.matches("save", "Save", true, true));
        for value in [
            json!({"pid":0}),
            json!({"pid":1,"name":" "}),
            json!({"pid":1,"click":true}),
            json!({"pid":1,"waitMs":500}),
            json!({"pid":1,"name":"Save","waitMs":30001}),
        ] {
            assert!(Args::parse(&value).is_err());
        }
    }
}
