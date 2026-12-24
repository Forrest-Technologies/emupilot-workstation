//! What the controls in the guest's windows are and say, and using them, through UI Automation.
//!
//! All of this happens on a thread of its own, because a program that hangs makes its controls hang as well.

// The names of the UI Automation constants are not ours.
#![allow(non_upper_case_globals)]

use std::collections::VecDeque;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use emupilot_tools_proto::{Answer, Ask, Element, ElementAction, Rect, TASKBAR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::remote::Remote;
use crate::tracker::{class_of, id_of, title_of, top_level_windows};

/// How many descriptions stay usable. An agent often looks twice before it acts.
const KEPT: usize = 4;
const LONGEST_TEXT: usize = 2000;
/// Programs based on Chromium only describe their pages once somebody has asked.
const WAKE_UP: Duration = Duration::from_millis(600);
/// In milliseconds.
const PATIENCE: u32 = 15_000;

type Outcome = std::result::Result<(Answer, Vec<u8>), String>;

/// Passes requests on to the thread.
pub fn serve(remote: Remote) -> Sender<(u64, Ask)> {
    let (sender, requests) = channel::<(u64, Ask)>();
    std::thread::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut controls = Controls::new();
        while let Ok((request, what)) = requests.recv() {
            let outcome = match &mut controls {
                Ok(controls) => controls.answer(what),
                Err(e) => Err(format!("UI Automation is not available: {}", e.message())),
            };
            remote.answer(request, outcome);
        }
    });
    sender
}

struct Controls {
    automation: IUIAutomation,
    /// Everything about an element and all it contains, in one call to the program.
    tree: IUIAutomationCacheRequest,
    single: IUIAutomationCacheRequest,
    known: VecDeque<(u32, Vec<IUIAutomationElement>)>,
    next: u32,
    awake: Vec<u64>,
}

const PROPERTIES: [UIA_PROPERTY_ID; 14] = [
    UIA_NamePropertyId,
    UIA_ControlTypePropertyId,
    UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_IsEnabledPropertyId,
    UIA_IsOffscreenPropertyId,
    UIA_HasKeyboardFocusPropertyId,
    UIA_IsPasswordPropertyId,
    UIA_ValueValuePropertyId,
    UIA_ValueIsReadOnlyPropertyId,
    UIA_RangeValueValuePropertyId,
    UIA_ToggleToggleStatePropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_SelectionItemIsSelectedPropertyId,
];

/// In the order of the control types' numbers.
const ROLES: [&str; 41] = [
    "button",
    "calendar",
    "check box",
    "combo box",
    "edit",
    "link",
    "image",
    "list item",
    "list",
    "menu",
    "menu bar",
    "menu item",
    "progress bar",
    "radio button",
    "scroll bar",
    "slider",
    "spinner",
    "status bar",
    "tabs",
    "tab",
    "text",
    "tool bar",
    "tooltip",
    "tree",
    "tree item",
    "custom",
    "group",
    "thumb",
    "data grid",
    "data item",
    "document",
    "split button",
    "window",
    "pane",
    "header",
    "header item",
    "table",
    "title bar",
    "separator",
    "semantic zoom",
    "app bar",
];

/// Only there to hold others, and of no interest without a name.
const CONTAINERS: [&str; 10] =
    ["custom", "group", "pane", "window", "image", "header", "title bar", "semantic zoom", "app bar", "tool bar"];

struct Listing {
    elements: Vec<Element>,
    handles: Vec<IUIAutomationElement>,
    limit: usize,
    hidden: bool,
    cut: bool,
}

impl Controls {
    fn new() -> Result<Self> {
        unsafe {
            let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(newer) = automation.cast::<IUIAutomation2>() {
                let _ = newer.SetConnectionTimeout(PATIENCE);
                let _ = newer.SetTransactionTimeout(PATIENCE);
                let _ = newer.SetAutoSetFocus(false);
            }
            let request = |scope| {
                let request = automation.CreateCacheRequest()?;
                for property in PROPERTIES {
                    request.AddProperty(property)?;
                }
                request.SetTreeScope(scope)?;
                request.SetTreeFilter(&automation.ControlViewCondition()?)?;
                Result::Ok(request)
            };
            let (tree, single) = (request(TreeScope_Subtree)?, request(TreeScope_Element)?);
            Ok(Self { automation, tree, single, known: VecDeque::new(), next: 1, awake: Vec::new() })
        }
    }

    fn answer(&mut self, what: Ask) -> Outcome {
        match what {
            Ask::Elements { window, limit, hidden } => self.list(window, limit as usize, hidden),
            Ask::Act { element, action } => self.act(element, action).map(|a| (a, Vec::new())),
            _ => Err("EmuPilot Tools cannot do this.".into()),
        }
    }

    fn list(&mut self, window: u64, limit: usize, hidden: bool) -> Outcome {
        let windows = match window {
            0 => windows_in_use(),
            TASKBAR => [w!("Shell_TrayWnd"), w!("Progman")]
                .into_iter()
                .filter_map(|class| unsafe { FindWindowW(class, None) }.ok())
                .collect(),
            id => vec![HWND(id as usize as *mut _)],
        };
        let main = *windows.last().ok_or("No window is active.")?;
        if !unsafe { IsWindow(Some(main)) }.as_bool() {
            return Err("This window is gone.".into());
        }
        self.wake(main);
        let mut found = Listing { elements: Vec::new(), handles: Vec::new(), limit, hidden, cut: false };
        for hwnd in windows {
            let root = unsafe { self.automation.ElementFromHandleBuildCache(hwnd, &self.tree) };
            match root {
                Ok(root) => found.add(&root, 0, ""),
                Err(e) if hwnd == main => return Err(format!("The window does not answer: {}", e.message())),
                Err(_) => {}
            }
        }
        for (element, id) in found.elements.iter_mut().zip(self.next..) {
            element.id = id;
        }
        let first = self.next;
        self.next += found.elements.len() as u32;
        self.known.push_back((first, found.handles));
        if self.known.len() > KEPT {
            self.known.pop_front();
        }
        let payload = serde_json::to_vec(&found.elements).map_err(|e| e.to_string())?;
        Ok((Answer::Elements { window: id_of(main), title: title_of(main), cut: found.cut }, payload))
    }

    fn wake(&mut self, hwnd: HWND) {
        let id = id_of(hwnd);
        if class_of(hwnd).starts_with("Chrome_WidgetWin") && !self.awake.contains(&id) {
            self.awake.push(id);
            let _ = unsafe { self.automation.ElementFromHandleBuildCache(hwnd, &self.tree) };
            std::thread::sleep(WAKE_UP);
        }
    }

    fn act(&mut self, id: u32, action: ElementAction) -> std::result::Result<Answer, String> {
        let element = self
            .known
            .iter()
            .find_map(|(first, handles)| handles.get(id.checked_sub(*first)? as usize))
            .ok_or("This element is from an old description. Look at the window again.")?;
        perform(element, action)?;
        let Ok(now) = (unsafe { element.BuildUpdatedCache(&self.single) }) else {
            // Using it can well be what made it disappear.
            return Ok(Answer::Done);
        };
        Ok(Answer::Element { element: Element { id, ..describe(&now, 0) } })
    }
}

/// The active window, after the menus and lists that its program has opened on top of it.
fn windows_in_use() -> Vec<HWND> {
    let program = |hwnd| {
        let mut id = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut id)) };
        id
    };
    let active = unsafe { GetForegroundWindow() };
    if active.is_invalid() {
        return unsafe { FindWindowW(w!("Progman"), None) }.into_iter().collect();
    }
    let above = top_level_windows().into_iter().take_while(|h| *h != active);
    let mut windows: Vec<HWND> = above
        .filter(|h| unsafe { IsWindowVisible(*h) }.as_bool())
        .filter(|h| class_of(*h) == "#32768" || program(*h) == program(active))
        .collect();
    windows.push(active);
    windows
}

impl Listing {
    fn add(&mut self, element: &IUIAutomationElement, depth: u16, parent: &str) {
        let found = describe(element, depth);
        if matches!(found.role.as_str(), "scroll bar" | "thumb" | "separator") {
            return;
        }
        let in_sight = !found.states.iter().any(|s| s == "offscreen") && found.rect.w > 0 && found.rect.h > 0;
        let telling = match found.role.as_str() {
            role if CONTAINERS.contains(&role) => !found.name.is_empty() || !found.value.is_empty(),
            // A label that only repeats what it is part of says nothing new.
            "text" => !found.name.is_empty() && found.name != parent,
            _ => true,
        };
        let mut below = (depth, parent.to_owned());
        if telling && (in_sight || self.hidden) {
            if self.elements.len() >= self.limit {
                self.cut = true;
                return;
            }
            below = (depth + 1, found.name.clone());
            self.elements.push(found);
            self.handles.push(element.clone());
        }
        let Ok(children) = (unsafe { element.GetCachedChildren() }) else { return };
        for i in 0..unsafe { children.Length() }.unwrap_or(0) {
            if let Ok(child) = unsafe { children.GetElement(i) } {
                self.add(&child, below.0, &below.1);
            }
            if self.cut {
                return;
            }
        }
    }
}

fn describe(element: &IUIAutomationElement, depth: u16) -> Element {
    // Without the defaults, so that "cannot be checked" and "is not checked" stay apart.
    let get = |property| unsafe { element.GetCachedPropertyValueEx(property, true) }.unwrap_or_default();
    let text =
        |property| shorten(&BSTR::try_from(&get(property)).map(|t| String::from_utf16_lossy(&t)).unwrap_or_default());
    let number = |property| i32::try_from(&get(property)).ok();
    let yes = |property| bool::try_from(&get(property)).ok();
    let kind = unsafe { element.CachedControlType() }.unwrap_or_default().0 - UIA_ButtonControlTypeId.0;
    let role = usize::try_from(kind).ok().and_then(|k| ROLES.get(k)).copied().unwrap_or("custom");
    let rect = unsafe { element.CachedBoundingRectangle() }.unwrap_or_default();
    let password = yes(UIA_IsPasswordPropertyId) == Some(true);
    let editable = matches!(role, "edit" | "document" | "combo box" | "spinner");

    let checked = number(UIA_ToggleToggleStatePropertyId).map(|state| match ToggleState(state) {
        ToggleState_On => "checked",
        ToggleState_Off => "not checked",
        _ => "partly checked",
    });
    let expanded =
        number(UIA_ExpandCollapseExpandCollapseStatePropertyId).and_then(|state| match ExpandCollapseState(state) {
            ExpandCollapseState_Collapsed => Some("collapsed"),
            ExpandCollapseState_Expanded | ExpandCollapseState_PartiallyExpanded => Some("expanded"),
            _ => None,
        });
    let states = [
        (yes(UIA_HasKeyboardFocusPropertyId) == Some(true)).then_some("focused"),
        (yes(UIA_IsEnabledPropertyId) == Some(false)).then_some("disabled"),
        (yes(UIA_IsOffscreenPropertyId) == Some(true)).then_some("offscreen"),
        password.then_some("password"),
        checked,
        expanded,
        (yes(UIA_SelectionItemIsSelectedPropertyId) == Some(true)).then_some("selected"),
        (editable && yes(UIA_ValueIsReadOnlyPropertyId) == Some(true)).then_some("read-only"),
    ];

    let mut value = if password { String::new() } else { text(UIA_ValueValuePropertyId) };
    if value.is_empty()
        && let Ok(number) = f64::try_from(&get(UIA_RangeValueValuePropertyId))
    {
        value = number.to_string();
    }
    if value.is_empty() && !password && matches!(role, "edit" | "document") {
        value = shorten(&content(element).unwrap_or_default());
    }
    Element {
        id: 0,
        depth,
        role: role.into(),
        name: text(UIA_NamePropertyId),
        value,
        key: text(UIA_AutomationIdPropertyId),
        rect: Rect { x: rect.left, y: rect.top, w: rect.right - rect.left, h: rect.bottom - rect.top },
        states: states.into_iter().flatten().map(str::to_owned).collect(),
    }
}

fn content(element: &IUIAutomationElement) -> Result<String> {
    unsafe {
        let text: IUIAutomationTextPattern = element.GetCurrentPatternAs(UIA_TextPatternId)?;
        Ok(String::from_utf16_lossy(&text.DocumentRange()?.GetText(LONGEST_TEXT as i32 + 1)?))
    }
}

fn shorten(text: &str) -> String {
    let text = text.trim().replace("\r\n", "\n").replace('\r', "\n");
    match text.char_indices().nth(LONGEST_TEXT) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

fn perform(element: &IUIAutomationElement, action: ElementAction) -> std::result::Result<(), String> {
    let failed = |e: Error| match e.code().0 as u32 {
        UIA_E_ELEMENTNOTAVAILABLE => "This element is gone. Look at the window again.".to_owned(),
        UIA_E_ELEMENTNOTENABLED => "This element is disabled.".into(),
        _ => format!("The program did not go along: {}", e.message()),
    };
    macro_rules! pattern {
        ($kind:ty, $id:expr) => {
            element.GetCurrentPatternAs::<$kind>($id)
        };
    }
    unsafe {
        match action {
            ElementAction::Look => Ok(()),
            ElementAction::Reveal => {
                if let Ok(item) = pattern!(IUIAutomationVirtualizedItemPattern, UIA_VirtualizedItemPatternId) {
                    let _ = item.Realize();
                }
                if let Ok(item) = pattern!(IUIAutomationScrollItemPattern, UIA_ScrollItemPatternId) {
                    let _ = item.ScrollIntoView();
                }
                Ok(())
            }
            ElementAction::Focus => element.SetFocus().map_err(failed),
            ElementAction::Expand | ElementAction::Collapse => {
                let item = pattern!(IUIAutomationExpandCollapsePattern, UIA_ExpandCollapsePatternId)
                    .map_err(|_| "This element does not open or close.")?;
                if action == ElementAction::Expand { item.Expand() } else { item.Collapse() }.map_err(failed)
            }
            ElementAction::SetValue { value } => {
                if let Ok(range) = pattern!(IUIAutomationRangeValuePattern, UIA_RangeValuePatternId)
                    && let Ok(number) = value.trim().parse()
                {
                    return range.SetValue(number).map_err(failed);
                }
                let item = pattern!(IUIAutomationValuePattern, UIA_ValuePatternId)
                    .map_err(|_| "This element has no value to set. Focus it and type instead.")?;
                item.SetValue(&BSTR::from(value)).map_err(failed)
            }
            ElementAction::Use => {
                if let Ok(button) = pattern!(IUIAutomationInvokePattern, UIA_InvokePatternId) {
                    button.Invoke().map_err(failed)
                } else if let Ok(check) = pattern!(IUIAutomationTogglePattern, UIA_TogglePatternId) {
                    check.Toggle().map_err(failed)
                } else if let Ok(item) = pattern!(IUIAutomationSelectionItemPattern, UIA_SelectionItemPatternId) {
                    item.Select().map_err(failed)
                } else if let Ok(item) = pattern!(IUIAutomationExpandCollapsePattern, UIA_ExpandCollapsePatternId) {
                    let open = item.CurrentExpandCollapseState() == Ok(ExpandCollapseState_Expanded);
                    if open { item.Collapse() } else { item.Expand() }.map_err(failed)
                } else {
                    Err("This element has no action of its own. Click on it instead.".into())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_texts_are_cut() {
        assert_eq!(shorten(" a\r\nb "), "a\nb");
        assert_eq!(shorten(&"ä".repeat(LONGEST_TEXT + 5)).chars().count(), LONGEST_TEXT + 3);
    }

    /// Reads the taskbar and the desktop, and touches nothing.
    #[test]
    fn describes_the_taskbar() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut controls = Controls::new().unwrap();
        // There is none on a build machine without a desktop.
        let Ok((Answer::Elements { title, .. }, list)) = controls.list(TASKBAR, 500, false) else { return };
        let elements: Vec<Element> = serde_json::from_slice(&list).unwrap();
        assert!(elements.iter().any(|e| e.role == "button" && !e.name.is_empty() && e.rect.w > 0), "{title}");
        assert!(elements.iter().zip(1..).all(|(e, id)| e.id == id));
        let Ok(Answer::Element { element }) = controls.act(1, ElementAction::Look) else { panic!() };
        assert_eq!((element.id, &element.role), (1, &elements[0].role));
        assert!(controls.act(9999, ElementAction::Look).is_err());
    }
}
