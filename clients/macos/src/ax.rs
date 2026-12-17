//! The core's `Accessibility` over the macOS Accessibility API: read the
//! bound target's tree, and act on its elements without the pointer
//! (AXPress, AXFocused, AXSelectedText / AXValue). Generic over [`Source`]
//! so the walk is tested on any OS; `mac::axui` is the AXUIElement source.
//!
//! Rules it keeps:
//!
//! - Only the target's application element is walked, and only while the
//!   pid still has the bound start time. A child whose pid is another
//!   process (a remote view) is skipped with everything under it.
//! - Password fields (subrole AXSecureTextField) are never listed and their
//!   value is never read; nothing under them is walked.
//! - The walk is capped in depth and nodes.

use freefall_client_core::backend::{Accessibility, AxAction};
use freefall_client_core::privacy::{AxNode, ProcessProbe, TargetBinding};
use freefall_client_core::protocol::AxElement;

use crate::pixels::to_frame;

pub const MAX_DEPTH: usize = 48;
pub const MAX_NODES: usize = 4000;
pub const MAX_VALUE: usize = 500;

/// What one element reports, before its value (read only when not secure).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    pub role: String,
    pub subrole: String,
    pub title: String,
    pub description: String,
    pub placeholder: String,
    pub identifier: String,
    pub enabled: bool,
    /// AXPosition and AXSize, Quartz global points.
    pub frame: Option<[f64; 4]>,
    pub pid: Option<u32>,
}

pub trait Source {
    type El: Clone;
    /// The application element of `pid`.
    fn app(&mut self, pid: u32) -> Option<Self::El>;
    /// The app's windows (AXWindows, plus window children it leaves out).
    fn windows(&mut self, app: &Self::El) -> Vec<Self::El>;
    fn info(&mut self, el: &Self::El) -> Option<Info>;
    fn value(&mut self, el: &Self::El) -> Option<String>;
    fn children(&mut self, el: &Self::El) -> Vec<Self::El>;
    fn perform(&mut self, el: &Self::El, action: &str) -> Result<(), String>;
    /// Set a string attribute (AXSelectedText, AXValue) or AXFocused.
    fn set_text(&mut self, el: &Self::El, attribute: &str, text: &str) -> Result<(), String>;
    fn set_focused(&mut self, el: &Self::El) -> Result<(), String>;
}

/// macOS role (and subrole) to a normalized role. The second value is true
/// for a password field, which is never listed.
pub fn role(role: &str, subrole: &str) -> (&'static str, bool) {
    if subrole == "AXSecureTextField" {
        return ("field", true);
    }
    let norm = match role {
        "AXButton" | "AXMenuButton" | "AXPopUpButton" | "AXDisclosureTriangle" => "button",
        "AXTextField" | "AXTextArea" | "AXSearchField" => "field",
        "AXLink" => "link",
        "AXRadioButton" if subrole == "AXTabButton" => "tab",
        "AXTab" => "tab",
        "AXMenuItem" | "AXMenuBarItem" => "menuitem",
        "AXCell" => "cell",
        "AXRow" | "AXOutlineRow" => "row",
        "AXCheckBox" => "checkbox",
        "AXRadioButton" => "radio",
        "AXComboBox" => "combobox",
        "AXSlider" | "AXIncrementor" | "AXStepper" => "slider",
        "AXStaticText" | "AXHeading" => "text",
        "AXImage" => "image",
        "AXWebArea" => "document",
        "AXWindow" | "AXSheet" | "AXDialog" => "window",
        _ => "group",
    };
    (norm, false)
}

/// Actions tried in order for `press #N`.
pub const PRESS_ACTIONS: [&str; 3] = ["AXPress", "AXConfirm", "AXPick"];

/// One listed element and the element it came from (for acting on it).
#[derive(Debug, Clone)]
pub struct Listed<E> {
    pub role: String,
    pub title: Option<String>,
    pub label: Option<String>,
    pub rect: [i64; 4],
    pub el: E,
}

fn some(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// The walked roots and the elements behind every listed node.
pub type Tree<E> = (Vec<AxNode>, Vec<Listed<E>>);

struct Walk<'a, S: Source> {
    src: &'a mut S,
    target: TargetBinding,
    region: [f64; 4],
    frame: [u32; 2],
    nodes: usize,
    listed: Vec<Listed<S::El>>,
}

impl<S: Source> Walk<'_, S> {
    fn node(&mut self, el: &S::El, depth: usize) -> Option<AxNode> {
        if depth > MAX_DEPTH || self.nodes >= MAX_NODES {
            return None;
        }
        self.nodes += 1;
        let info = self.src.info(el)?;
        if info.pid != Some(self.target.pid) {
            return None; // another process's view: not read, nor anything under it
        }
        let (norm, secure) = role(&info.role, &info.subrole);
        let rect = info
            .frame
            .map(|f| to_frame(f, self.region, self.frame))
            .unwrap_or([0, 0, 0, 0]);
        let mut node = AxNode {
            role: norm.to_string(),
            title: some(&info.title),
            label: some(&info.description),
            placeholder: some(&info.placeholder),
            id: some(&info.identifier),
            value: None,
            enabled: info.enabled,
            secure,
            owner: Some(self.target),
            rect,
            children: Vec::new(),
        };
        if secure {
            return Some(node);
        }
        if matches!(norm, "field" | "combobox" | "slider" | "checkbox" | "radio") {
            node.value = self
                .src
                .value(el)
                .map(|v| v.chars().take(MAX_VALUE).collect())
                .filter(|v: &String| !v.is_empty());
        }
        self.listed.push(Listed {
            role: node.role.clone(),
            title: node.title.clone(),
            label: node.label.clone(),
            rect,
            el: el.clone(),
        });
        for child in self.src.children(el) {
            if let Some(c) = self.node(&child, depth + 1) {
                node.children.push(c);
            }
        }
        Some(node)
    }
}

/// Walk the target's windows into nodes (rects in frame pixels), and the
/// elements behind every listable node.
pub fn read_tree<S: Source>(
    src: &mut S,
    target: TargetBinding,
    probe: &dyn ProcessProbe,
    region: [f64; 4],
    frame: [u32; 2],
) -> Result<Tree<S::El>, String> {
    if probe.start_time(target.pid) != Some(target.start_time) {
        return Err("stale_target".into());
    }
    let app = src
        .app(target.pid)
        .ok_or("no accessibility element for the target app")?;
    let windows = src.windows(&app);
    let mut w = Walk {
        src,
        target,
        region,
        frame,
        nodes: 0,
        listed: Vec::new(),
    };
    let roots = windows.iter().filter_map(|win| w.node(win, 0)).collect();
    Ok((roots, w.listed))
}

pub struct MacAx<S: Source> {
    pub src: S,
    probe: Box<dyn ProcessProbe>,
    /// Elements behind the last tree read (the session re-reads right before acting).
    listed: Vec<Listed<S::El>>,
    last_target: Option<TargetBinding>,
}

impl<S: Source> MacAx<S> {
    pub fn new(src: S, probe: Box<dyn ProcessProbe>) -> Self {
        MacAx {
            src,
            probe,
            listed: Vec::new(),
            last_target: None,
        }
    }
}

impl<S: Source> Accessibility for MacAx<S> {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        let (roots, listed) = read_tree(&mut self.src, target, self.probe.as_ref(), region, frame)?;
        self.listed = listed;
        self.last_target = Some(target);
        Ok(roots)
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        if self.last_target != Some(target) || self.probe.start_time(target.pid) != Some(target.start_time) {
            return Err("stale_target".into());
        }
        let rect = [element.x, element.y, element.w, element.h];
        let el = self
            .listed
            .iter()
            .find(|l| l.role == element.role && l.title == element.title && l.label == element.label && l.rect == rect)
            .ok_or("stale_target")?
            .el
            .clone();
        match action {
            AxAction::Press => {
                let mut last = String::from("ax: the element has no press action");
                for a in PRESS_ACTIONS {
                    match self.src.perform(&el, a) {
                        Ok(()) => return Ok("ax-press"),
                        Err(e) => last = e,
                    }
                }
                Err(last)
            }
            AxAction::Focus => self.src.set_focused(&el).map(|_| "ax-focus"),
            AxAction::Insert(text) => {
                // Insert at the caret; a field that does not take that gets its value set.
                let _ = self.src.set_focused(&el);
                match self.src.set_text(&el, "AXSelectedText", text) {
                    Ok(()) => Ok("ax-insert"),
                    Err(_) => self.src.set_text(&el, "AXValue", text).map(|_| "ax-value"),
                }
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use freefall_client_core::privacy::element_table;
    use std::collections::HashMap;

    pub struct Alive(pub HashMap<u32, u64>);
    impl ProcessProbe for Alive {
        fn start_time(&self, pid: u32) -> Option<u64> {
            self.0.get(&pid).copied()
        }
    }

    /// A scripted tree: element ids to info, value and children.
    #[derive(Default)]
    pub struct FakeTree {
        pub info: HashMap<u32, Info>,
        pub values: HashMap<u32, String>,
        pub children: HashMap<u32, Vec<u32>>,
        pub apps: HashMap<u32, u32>,
        pub windows: HashMap<u32, Vec<u32>>,
        pub reads: Vec<u32>,
        pub acted: Vec<String>,
        pub refuse_selected_text: bool,
    }

    impl Source for FakeTree {
        type El = u32;
        fn app(&mut self, pid: u32) -> Option<u32> {
            self.apps.get(&pid).copied()
        }
        fn windows(&mut self, app: &u32) -> Vec<u32> {
            self.windows.get(app).cloned().unwrap_or_default()
        }
        fn info(&mut self, el: &u32) -> Option<Info> {
            self.info.get(el).cloned()
        }
        fn value(&mut self, el: &u32) -> Option<String> {
            self.reads.push(*el);
            self.values.get(el).cloned()
        }
        fn children(&mut self, el: &u32) -> Vec<u32> {
            self.children.get(el).cloned().unwrap_or_default()
        }
        fn perform(&mut self, el: &u32, action: &str) -> Result<(), String> {
            if action != "AXPress" {
                return Err("unsupported".into());
            }
            self.acted.push(format!("{action} {el}"));
            Ok(())
        }
        fn set_text(&mut self, el: &u32, attribute: &str, text: &str) -> Result<(), String> {
            if attribute == "AXSelectedText" && self.refuse_selected_text {
                return Err("not settable".into());
            }
            self.acted.push(format!("{attribute}={text} {el}"));
            Ok(())
        }
        fn set_focused(&mut self, el: &u32) -> Result<(), String> {
            self.acted.push(format!("focus {el}"));
            Ok(())
        }
    }

    fn info(role: &str, subrole: &str, title: &str, frame: [f64; 4], pid: u32) -> Info {
        Info {
            role: role.into(),
            subrole: subrole.into(),
            title: title.into(),
            enabled: true,
            frame: Some(frame),
            pid: Some(pid),
            ..Default::default()
        }
    }

    /// pid 10: a window (1) with a name field (2), a password field (3)
    /// holding a child (4), a Go button (5), and a remote view of pid 20 (6)
    /// with a button (7).
    pub fn fixture() -> FakeTree {
        let mut t = FakeTree::default();
        t.apps.insert(10, 100);
        t.windows.insert(100, vec![1]);
        t.info.insert(
            1,
            info(
                "AXWindow",
                "AXStandardWindow",
                "Login",
                [100.0, 100.0, 400.0, 300.0],
                10,
            ),
        );
        t.info
            .insert(2, info("AXTextField", "", "Name", [110.0, 110.0, 200.0, 24.0], 10));
        t.info.insert(
            3,
            info(
                "AXTextField",
                "AXSecureTextField",
                "Password",
                [110.0, 140.0, 200.0, 24.0],
                10,
            ),
        );
        t.info
            .insert(4, info("AXStaticText", "", "hint", [110.0, 140.0, 20.0, 20.0], 10));
        t.info
            .insert(5, info("AXButton", "", "Go", [110.0, 170.0, 80.0, 24.0], 10));
        t.info
            .insert(6, info("AXGroup", "", "", [100.0, 200.0, 400.0, 100.0], 20));
        t.info
            .insert(7, info("AXButton", "", "Other", [110.0, 210.0, 80.0, 24.0], 20));
        t.values.insert(2, "Ann".into());
        t.values.insert(3, "secret".into());
        t.children.insert(1, vec![2, 3, 5, 6]);
        t.children.insert(3, vec![4]);
        t.children.insert(6, vec![7]);
        t
    }

    #[test]
    fn reads_only_the_target_and_never_a_password() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut ax = MacAx::new(fixture(), Box::new(Alive(HashMap::from([(10, 7)]))));
        let roots = ax.tree(target, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
        let (table, _) = element_table(&roots, target, [400, 300]);
        let titles: Vec<_> = table.iter().map(|e| e.title.clone().unwrap_or_default()).collect();
        assert_eq!(titles, ["Name", "Go"]);
        assert_eq!(table[0].value.as_deref(), Some("Ann"));
        assert_eq!(ax.src.reads, [2], "the password's value is never read");
        assert_eq!(table[1].x, 10);
        let stale = TargetBinding { pid: 10, start_time: 8 };
        assert_eq!(ax.tree(stale, [0.0; 4], [1, 1]).unwrap_err(), "stale_target");
    }

    #[test]
    fn acts_on_the_listed_element_and_refuses_stale_ones() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut ax = MacAx::new(fixture(), Box::new(Alive(HashMap::from([(10, 7)]))));
        let roots = ax.tree(target, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
        let (table, _) = element_table(&roots, target, [400, 300]);
        let (name, go) = (table[0].clone(), table[1].clone());
        assert_eq!(ax.act(target, &go, &AxAction::Press), Ok("ax-press"));
        assert_eq!(ax.act(target, &name, &AxAction::Focus), Ok("ax-focus"));
        assert_eq!(ax.act(target, &name, &AxAction::Insert("hi".into())), Ok("ax-insert"));
        ax.src.refuse_selected_text = true;
        assert_eq!(ax.act(target, &name, &AxAction::Insert("yo".into())), Ok("ax-value"));
        assert_eq!(
            ax.src.acted,
            [
                "AXPress 5",
                "focus 2",
                "focus 2",
                "AXSelectedText=hi 2",
                "focus 2",
                "AXValue=yo 2"
            ]
        );
        let mut moved = go.clone();
        moved.x += 5;
        assert_eq!(ax.act(target, &moved, &AxAction::Press), Err("stale_target".into()));
        let other = TargetBinding { pid: 20, start_time: 9 };
        assert_eq!(ax.act(other, &go, &AxAction::Press), Err("stale_target".into()));
        let pw = AxElement {
            role: "field".into(),
            title: Some("Password".into()),
            x: 10,
            y: 40,
            w: 200,
            h: 24,
            ..Default::default()
        };
        assert_eq!(
            ax.act(target, &pw, &AxAction::Insert("x".into())),
            Err("stale_target".into())
        );
    }

    #[test]
    fn roles_normalize() {
        assert_eq!(role("AXTextField", "AXSecureTextField"), ("field", true));
        assert_eq!(role("AXRadioButton", "AXTabButton"), ("tab", false));
        assert_eq!(role("AXRadioButton", ""), ("radio", false));
        assert_eq!(role("AXPopUpButton", ""), ("button", false));
        assert_eq!(role("AXSplitGroup", ""), ("group", false));
    }
}
