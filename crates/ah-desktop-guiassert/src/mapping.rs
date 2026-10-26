// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Translation between Agent Harbor's desktop vocabulary and the contract's.
//!
//! These are the per-row notes of the spec's verb-mapping table
//! (`specs/Computer-Use/GuiAssert-Substrate.md` § "Verb mapping"): names and
//! shapes only. They decide nothing about the desktop.

use ah_domain_types::desktop_protocol::AccessibilityNode;

use crate::contract::{Node, Rect};
use crate::requests::ElementAction;

/// A GuiAssert node as Agent Harbor's canonical [`AccessibilityNode`].
///
/// Paths and states are GuiAssert's own: a path read through the GuiAssert
/// substrate is only ever handed back to it, and GuiAssert's state names are
/// the AT-SPI ones Agent Harbor's shape already uses. The **role** is
/// translated into Agent Harbor's documented role vocabulary ([`ah_role`]).
/// A node with no name gets the empty name Agent Harbor's shape requires.
pub fn accessibility_node(node: &Node) -> AccessibilityNode {
    AccessibilityNode {
        path: node.path.clone(),
        role: ah_role(node),
        name: node.name.clone().unwrap_or_default(),
        states: node.states.clone(),
        value: node.value.clone(),
        text: node.text.clone(),
        bounds: node.bounds.map(|[x, y, w, h]| [x as f64, y as f64, w as f64, h as f64]),
        actions: node.actions.clone(),
        children: node.children.iter().map(accessibility_node).collect(),
    }
}

/// GuiAssert's normalized roles and Agent Harbor's spelling of each (see
/// [`ah_role`]). A protected `text-field` is `password text` instead.
const ROLES: &[(&str, &str)] = &[
    ("application", "application"),
    ("window", "frame"),
    ("dialog", "dialog"),
    ("button", "push button"),
    ("checkbox", "check box"),
    ("radio", "radio button"),
    ("text-field", "text"),
    ("text-area", "text"),
    ("label", "label"),
    ("link", "link"),
    ("menu", "menu"),
    ("menu-item", "menu item"),
    ("list", "list"),
    ("list-item", "list item"),
    ("table", "table"),
    ("row", "table row"),
    ("cell", "table cell"),
    ("tab", "page tab"),
    ("tab-list", "page tab list"),
    ("tree", "tree"),
    ("tree-item", "tree item"),
    ("combo-box", "combo box"),
    ("slider", "slider"),
    ("scroll-area", "scroll pane"),
    ("toolbar", "tool bar"),
    ("image", "image"),
    ("group", "panel"),
];

/// Agent Harbor's spelling of a protected text field.
const PASSWORD_TEXT: &str = "password text";

/// The role of a GuiAssert node in Agent Harbor's role vocabulary.
///
/// `ah desktop` documents its roles in the AT-SPI spellings (`push button`,
/// `text`, `frame`; `specs/Computer-Use/Computer-Use.md` § "macOS specifics",
/// and `ah desktop find --role`), and the native macOS reader translates
/// `AXRole`s into the same spellings (`desktop::macos_substrate::
/// normalize_role`), so scripts and assertions are portable across
/// platforms. GuiAssert reports its own normalized vocabulary (GuiAssert
/// `Desktop-Substrate.md` §7.5, "Accessibility"); translating it here keeps
/// `ah desktop`'s output the same on both substrates. The table ([`ROLES`])
/// follows the macOS translation where the two overlap. A protected text
/// field is `password text` (as on AT-SPI and on macOS); a role GuiAssert
/// calls `unknown`, or one this table does not know, keeps the platform's own
/// role name (`Node.nativeRole`), else GuiAssert's.
pub fn ah_role(node: &Node) -> String {
    if node.role == "text-field" && node.states.iter().any(|s| s == "protected") {
        return PASSWORD_TEXT.to_string();
    }
    match ROLES.iter().find(|(contract, _)| *contract == node.role) {
        Some((_, ah)) => (*ah).to_string(),
        None if !node.native_role.is_empty() => node.native_role.clone(),
        None => node.role.clone(),
    }
}

/// The GuiAssert roles whose nodes [`ah_role`] can spell `ah_role_name`
/// (case-insensitive), for passing an Agent Harbor `--role` filter to
/// GuiAssert's `find`. `text` is both `text-field` and `text-area`; `password
/// text` is `text-field` (the caller keeps only the protected ones). Empty
/// for a name that is not in Agent Harbor's vocabulary.
pub fn contract_roles(ah_role_name: &str) -> Vec<&'static str> {
    if ah_role_name.eq_ignore_ascii_case(PASSWORD_TEXT) {
        return vec!["text-field"];
    }
    ROLES
        .iter()
        .filter(|(_, ah)| ah.eq_ignore_ascii_case(ah_role_name))
        .map(|(contract, _)| *contract)
        .collect()
}

/// An Agent Harbor action name (`ah desktop action <path> <name>`,
/// `desktop_do_action`) as the contract action, plus the value it implies.
///
/// `click`/`activate` → `press`; `set_value` → `set-value`; `clear` →
/// `set-value` with the empty value (C16); `scroll` → `scroll-to-visible`;
/// contract spellings are accepted as themselves. `None` for a name the
/// mapping table does not list.
pub fn element_action(name: &str) -> Option<(ElementAction, Option<&'static str>)> {
    let normalized = name.trim().to_ascii_lowercase().replace('_', "-");
    let action = match normalized.as_str() {
        "click" | "activate" | "press" => ElementAction::Press,
        "focus" => ElementAction::Focus,
        "set-value" | "setvalue" => ElementAction::SetValue,
        "clear" => return Some((ElementAction::SetValue, Some(""))),
        "select" => ElementAction::Select,
        "expand" => ElementAction::Expand,
        "collapse" => ElementAction::Collapse,
        "increment" => ElementAction::Increment,
        "decrement" => ElementAction::Decrement,
        "show-menu" => ElementAction::ShowMenu,
        "scroll" | "scroll-to-visible" => ElementAction::ScrollToVisible,
        _ => return None,
    };
    Some((action, None))
}

/// An Agent Harbor key combination (`ctrl+s`, `alt+F4`, `Return`) in the
/// contract's key-table spellings.
///
/// The contract matches names case-insensitively and accepts its own aliases
/// (`control`, `option`, `command`, `meta`, `super`, `win`, `Enter`, `Esc`);
/// variants beyond those are the caller's to translate (§7.5 "The key
/// table"), which is what this does. Unknown names pass through unchanged so
/// GuiAssert can refuse them (`bad-args`), rather than being guessed here.
pub fn key_combo(combo: &str) -> String {
    // `+` written last names the plus key itself (`ctrl++`).
    let (body, plus_key) = match combo.strip_suffix("++") {
        Some(rest) => (rest, true),
        None if combo == "+" => ("", true),
        None => (combo, false),
    };
    let mut parts: Vec<String> = body
        .split('+')
        .filter(|p| !p.is_empty())
        .map(|part| translate_key_name(part.trim()))
        .collect();
    if plus_key {
        parts.push("+".to_string());
    }
    parts.join("+")
}

fn translate_key_name(name: &str) -> String {
    let lowered = name.to_ascii_lowercase().replace(['_', '-'], "");
    let canonical = match lowered.as_str() {
        "pageup" | "pgup" | "prior" => "PageUp",
        "pagedown" | "pgdn" | "next" => "PageDown",
        "arrowup" | "uparrow" => "Up",
        "arrowdown" | "downarrow" => "Down",
        "arrowleft" | "leftarrow" => "Left",
        "arrowright" | "rightarrow" => "Right",
        "backspace" => "BackSpace",
        "del" => "Delete",
        "ins" => "Insert",
        "return" | "enter" | "kpenter" => "Return",
        "escape" | "esc" => "Escape",
        "opt" | "alt" | "option" => "alt",
        "ctl" | "ctrl" | "control" => "ctrl",
        "spacebar" | "space" => "Space",
        _ => return name.to_string(),
    };
    canonical.to_string()
}

/// Agent Harbor's region syntax `x1,y1,x2,y2` (two corners) as the contract's
/// `[x, y, w, h]`. A degenerate or malformed region is rejected before any
/// verb runs.
pub fn region_from_corners(region: &str) -> Result<Rect, String> {
    let parts: Vec<&str> = region.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(format!("region `{region}` is not x1,y1,x2,y2"));
    }
    let mut values = [0i64; 4];
    for (slot, part) in values.iter_mut().zip(&parts) {
        // Accept integral floats (`10.0`) since the native path does.
        let value: f64 = part
            .parse()
            .map_err(|_| format!("region `{region}`: `{part}` is not a number"))?;
        if !value.is_finite() || value.fract() != 0.0 {
            return Err(format!("region `{region}`: `{part}` is not a whole number"));
        }
        *slot = value as i64;
    }
    let [x1, y1, x2, y2] = values;
    if x2 <= x1 || y2 <= y1 {
        return Err(format!(
            "region `{region}` is empty (x2 must exceed x1 and y2 y1)"
        ));
    }
    Ok([x1, y1, x2 - x1, y2 - y1])
}

/// A scroll direction in Agent Harbor's CLI vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

/// `(dx, dy)` for scrolling `amount` in `direction`: `up` / `left` negate the
/// amount on their axis (positive is down / right in desktop coordinates).
pub fn scroll_delta(direction: ScrollDirection, amount: i64) -> Result<(i64, i64), String> {
    let negated = amount
        .checked_neg()
        .ok_or_else(|| format!("scroll amount {amount} cannot be negated"))?;
    Ok(match direction {
        ScrollDirection::Up => (0, negated),
        ScrollDirection::Down => (0, amount),
        ScrollDirection::Left => (negated, 0),
        ScrollDirection::Right => (amount, 0),
    })
}

/// Round a desktop coordinate to the contract's integer point, refusing
/// non-finite or out-of-range values instead of saturating them.
pub fn desktop_point(x: f64, y: f64) -> Result<crate::contract::Point, String> {
    let round = |v: f64| -> Result<i64, String> {
        if !v.is_finite() || v.abs() > 9.0e15 {
            return Err(format!("coordinate {v} is out of range"));
        }
        Ok(v.round() as i64)
    };
    Ok([round(x)?, round(y)?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_follow_the_mapping_table() {
        assert_eq!(element_action("click"), Some((ElementAction::Press, None)));
        assert_eq!(
            element_action("activate"),
            Some((ElementAction::Press, None))
        );
        assert_eq!(
            element_action("set_value"),
            Some((ElementAction::SetValue, None))
        );
        assert_eq!(
            element_action("clear"),
            Some((ElementAction::SetValue, Some("")))
        );
        assert_eq!(
            element_action("scroll"),
            Some((ElementAction::ScrollToVisible, None))
        );
        assert_eq!(
            element_action("expand"),
            Some((ElementAction::Expand, None))
        );
        assert_eq!(element_action("teleport"), None);
    }

    #[test]
    fn key_names_are_translated_and_unknown_ones_pass_through() {
        assert_eq!(key_combo("ctrl+s"), "ctrl+s");
        assert_eq!(key_combo("control+shift+page_up"), "ctrl+shift+PageUp");
        assert_eq!(key_combo("alt+F4"), "alt+F4");
        assert_eq!(key_combo("ArrowLeft"), "Left");
        assert_eq!(key_combo("enter"), "Return");
        assert_eq!(key_combo("ctrl++"), "ctrl++");
        assert_eq!(key_combo("+"), "+");
        assert_eq!(key_combo("hyper+x"), "hyper+x");
    }

    #[test]
    fn regions_convert_corners_to_size_and_reject_degenerate_ones() {
        assert_eq!(region_from_corners("10,20,110,70"), Ok([10, 20, 100, 50]));
        assert_eq!(
            region_from_corners("10.0, 20, 110, 70"),
            Ok([10, 20, 100, 50])
        );
        assert!(region_from_corners("10,20,10,70").is_err());
        assert!(region_from_corners("10,20,5,70").is_err());
        assert!(region_from_corners("1,2,3").is_err());
        assert!(region_from_corners("1,2,3,x").is_err());
        assert!(region_from_corners("1.5,2,3,4").is_err());
    }

    #[test]
    fn scrolling_up_and_left_negate() {
        assert_eq!(scroll_delta(ScrollDirection::Up, 120), Ok((0, -120)));
        assert_eq!(scroll_delta(ScrollDirection::Down, 120), Ok((0, 120)));
        assert_eq!(scroll_delta(ScrollDirection::Left, 5), Ok((-5, 0)));
        assert_eq!(scroll_delta(ScrollDirection::Right, 5), Ok((5, 0)));
        assert!(scroll_delta(ScrollDirection::Up, i64::MIN).is_err());
    }

    #[test]
    fn nodes_keep_guiassert_paths_and_desktop_bounds() {
        let node: Node = serde_json::from_value(serde_json::json!({
            "path": "/app[1]/window[0]", "role": "window", "nativeRole": "AXWindow",
            "name": null, "value": null, "text": null, "description": null,
            "bounds": [1, 2, 3, 4], "states": ["visible"], "actions": [],
            "childCount": 1,
            "children": [{
                "path": "/app[1]/window[0]/label[0]", "role": "label",
                "nativeRole": "AXStaticText", "name": "Status", "value": null,
                "text": "Status", "description": null, "bounds": null,
                "states": [], "actions": [], "childCount": 0, "children": []
            }]
        }))
        .unwrap();
        let ah = accessibility_node(&node);
        assert_eq!(ah.path, "/app[1]/window[0]");
        assert_eq!(ah.role, "frame", "the role is Agent Harbor's");
        assert_eq!(ah.children[0].role, "label");
        assert_eq!(
            ah.children[0].path, "/app[1]/window[0]/label[0]",
            "the path keeps GuiAssert's roles"
        );
        assert_eq!(ah.name, "");
        assert_eq!(ah.bounds, Some([1.0, 2.0, 3.0, 4.0]));
        assert_eq!(ah.children[0].text.as_deref(), Some("Status"));
        assert_eq!(ah.children[0].bounds, None);
    }

    fn node_with(role: &str, native: &str, states: &[&str]) -> Node {
        serde_json::from_value(serde_json::json!({
            "path": "/app[1]/x[0]", "role": role, "nativeRole": native,
            "name": null, "value": null, "text": null, "description": null,
            "bounds": null, "states": states, "actions": [], "childCount": 0,
            "children": []
        }))
        .unwrap()
    }

    #[test]
    fn roles_are_translated_into_agent_harbors_atspi_vocabulary() {
        // The spellings `ah desktop` documents and its native readers emit
        // (Computer-Use.md; `macos_substrate::normalize_role`).
        for (contract, ah) in [
            ("application", "application"),
            ("window", "frame"),
            ("dialog", "dialog"),
            ("button", "push button"),
            ("checkbox", "check box"),
            ("radio", "radio button"),
            ("text-field", "text"),
            ("text-area", "text"),
            ("label", "label"),
            ("link", "link"),
            ("menu", "menu"),
            ("menu-item", "menu item"),
            ("list", "list"),
            ("list-item", "list item"),
            ("table", "table"),
            ("row", "table row"),
            ("cell", "table cell"),
            ("tab", "page tab"),
            ("tab-list", "page tab list"),
            ("tree", "tree"),
            ("tree-item", "tree item"),
            ("combo-box", "combo box"),
            ("slider", "slider"),
            ("scroll-area", "scroll pane"),
            ("toolbar", "tool bar"),
            ("image", "image"),
            ("group", "panel"),
        ] {
            assert_eq!(
                ah_role(&node_with(contract, "native", &[])),
                ah,
                "{contract}"
            );
        }
        assert_eq!(
            ah_role(&node_with("text-field", "password text", &["protected"])),
            "password text"
        );
        // `unknown` keeps the platform's name; a role of a later contract
        // minor with no native name stays as GuiAssert spelled it.
        assert_eq!(ah_role(&node_with("unknown", "terminal", &[])), "terminal");
        assert_eq!(ah_role(&node_with("meter", "", &[])), "meter");
    }

    #[test]
    fn agent_harbor_role_filters_name_the_guiassert_roles_they_match() {
        assert_eq!(contract_roles("push button"), vec!["button"]);
        assert_eq!(contract_roles("Push Button"), vec!["button"]);
        assert_eq!(contract_roles("text"), vec!["text-field", "text-area"]);
        assert_eq!(contract_roles("password text"), vec!["text-field"]);
        assert_eq!(contract_roles("frame"), vec!["window"]);
        assert_eq!(contract_roles("panel"), vec!["group"]);
        // Not Agent Harbor's vocabulary (GuiAssert's own spelling included).
        assert!(contract_roles("text-field").is_empty());
        assert!(contract_roles("teleporter").is_empty());
        // Every translation is invertible.
        for (contract, ah) in ROLES {
            assert!(contract_roles(ah).contains(contract), "{ah}");
        }
    }

    #[test]
    fn desktop_points_round_and_refuse_garbage() {
        assert_eq!(desktop_point(10.4, 20.6), Ok([10, 21]));
        assert!(desktop_point(f64::NAN, 0.0).is_err());
        assert!(desktop_point(f64::INFINITY, 0.0).is_err());
    }
}
