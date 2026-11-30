//! The session's options that the agent lets the user choose (model, reasoning effort, mode…),
//! as ACP's config options, and their pickers.

use std::collections::BTreeMap;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Sizable};
use gpui_kit::*;
use tex_agent::acp;

use super::AgentPanel;

/// One value of a select option.
pub(super) struct Choice<'a> {
    pub value: &'a acp::SessionConfigValueId,
    pub name: &'a str,
    /// The name of its group, if the agent groups them.
    pub group: Option<&'a str>,
}

/// The current value of a select option and its choices (`None`: another kind of option, which
/// TeXoria does not show; agents only send selects to clients that do not say otherwise).
pub(super) fn select(
    o: &acp::SessionConfigOption,
) -> Option<(&acp::SessionConfigValueId, Vec<Choice<'_>>)> {
    let acp::SessionConfigKind::Select(s) = &o.kind else {
        return None;
    };
    fn choice<'a>(c: &'a acp::SessionConfigSelectOption, group: Option<&'a str>) -> Choice<'a> {
        Choice {
            value: &c.value,
            name: &c.name,
            group,
        }
    }
    let choices = match &s.options {
        acp::SessionConfigSelectOptions::Ungrouped(cs) => {
            cs.iter().map(|c| choice(c, None)).collect()
        }
        acp::SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|g| g.options.iter().map(|c| choice(c, Some(g.name.as_str()))))
            .collect(),
        _ => Vec::new(),
    };
    Some((&s.current_value, choices))
}

/// Whether the option is how the agent works (what it may do without asking): never chosen
/// again on its own in a new session.
pub(super) fn is_mode(o: &acp::SessionConfigOption) -> bool {
    matches!(o.category, Some(acp::SessionConfigOptionCategory::Mode))
}

/// The order of the pickers under the message box, for the options TeXoria shows: the mode,
/// then the model, whose choice may change the others. Others (Claude Code's agent persona,
/// say, which lists the user's own subagents) are left as the agent has them.
fn rank(o: &acp::SessionConfigOption) -> Option<u8> {
    match o.category.as_ref()? {
        acp::SessionConfigOptionCategory::Mode => Some(0),
        acp::SessionConfigOptionCategory::Model => Some(1),
        acp::SessionConfigOptionCategory::ThoughtLevel => Some(2),
        acp::SessionConfigOptionCategory::ModelConfig => Some(3),
        _ => None,
    }
}

/// The options shown under the message box, in order.
pub(super) fn shown_options(
    options: &[acp::SessionConfigOption],
) -> Vec<&acp::SessionConfigOption> {
    let mut shown: Vec<_> = options
        .iter()
        .filter(|o| rank(o).is_some() && select(o).is_some_and(|(_, cs)| cs.len() > 1))
        .collect();
    shown.sort_by_key(|o| rank(o));
    shown
}

/// Whether a choice of `o` is kept for the agent's next sessions: shown, and not the mode.
pub(super) fn is_remembered(o: &acp::SessionConfigOption) -> bool {
    rank(o).is_some() && !is_mode(o)
}

/// The remembered choices to apply to a new session, in the order to apply them.
pub(super) fn remembered_order(
    options: &[acp::SessionConfigOption],
    remembered: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut out: Vec<(u8, String, String)> = remembered
        .iter()
        .filter_map(|(config, value)| {
            let o = options.iter().find(|o| o.id.to_string() == *config)?;
            Some((
                rank(o).filter(|_| is_remembered(o))?,
                config.clone(),
                value.clone(),
            ))
        })
        .collect();
    out.sort();
    out.into_iter().map(|(_, c, v)| (c, v)).collect()
}

/// Whether choosing `value` for `config` changes something the agent offers now (an option or
/// a value it no longer has is left alone).
pub(super) fn applies(options: &[acp::SessionConfigOption], config: &str, value: &str) -> bool {
    options
        .iter()
        .find(|o| o.id.to_string() == config && is_remembered(o))
        .and_then(select)
        .is_some_and(|(current, choices)| {
            current.to_string() != value && choices.iter().any(|c| c.value.to_string() == value)
        })
}

/// A button showing the option's value, with a menu of the others; its tooltip is `tooltip`,
/// else the option's description or name.
pub(super) fn picker(
    id: impl Into<ElementId>,
    o: &acp::SessionConfigOption,
    weak: WeakEntity<AgentPanel>,
    tooltip: Option<&'static str>,
    small: bool,
    disabled: bool,
) -> Option<AnyElement> {
    let (current, choices) = select(o)?;
    let value = choices
        .iter()
        .find(|c| c.value == current)
        .map(|c| c.name.to_string())
        .unwrap_or_else(|| current.to_string());
    // A mode or a model says what it is; "High" or "Off" alone would not.
    let label = match o.category {
        Some(acp::SessionConfigOptionCategory::Mode | acp::SessionConfigOptionCategory::Model) => {
            value
        }
        _ => format!("{}: {value}", o.name),
    };
    let items: Vec<(Option<String>, String, String, bool)> = choices
        .iter()
        .map(|c| {
            (
                c.group.map(str::to_string),
                c.name.to_string(),
                c.value.to_string(),
                c.value == current,
            )
        })
        .collect();
    let config = o.id.to_string();
    let tooltip: SharedString = match tooltip {
        Some(t) => t.into(),
        None => o
            .description
            .clone()
            .unwrap_or_else(|| o.name.clone())
            .into(),
    };
    let button = Button::new(id)
        .ghost()
        .label(label)
        .tooltip(tooltip)
        .disabled(disabled);
    let button = if small { button.small() } else { button };
    Some(
        button
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                let mut group = None;
                for (g, name, value, checked) in &items {
                    if g.is_some() && *g != group {
                        if group.is_some() {
                            menu = menu.separator();
                        }
                        menu = menu.label(g.clone().unwrap_or_default());
                        group = g.clone();
                    }
                    let (weak, config, value) = (weak.clone(), config.clone(), value.clone());
                    menu = menu.item(PopupMenuItem::new(name.clone()).checked(*checked).on_click(
                        move |_, _, cx| {
                            let (config, value) = (config.clone(), value.clone());
                            weak.update(cx, |this, cx| this.set_config_option(config, value, cx))
                                .ok();
                        },
                    ));
                }
                menu.max_h(px(360.)).scrollable(true)
            })
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    // gpui-kit's prelude brings gpui's `test` attribute, which would shadow the standard one.
    use core::prelude::v1::test;
    use serde_json::json;

    fn options() -> Vec<acp::SessionConfigOption> {
        serde_json::from_value(json!([
            { "id": "mode", "name": "Mode", "category": "mode", "type": "select",
              "currentValue": "ask",
              "options": [{ "value": "ask", "name": "Ask" }, { "value": "full", "name": "Full" }] },
            { "id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
              "currentValue": "low",
              "options": [{ "value": "low", "name": "Low" }, { "value": "high", "name": "High" }] },
            { "id": "model", "name": "Model", "category": "model", "type": "select",
              "currentValue": "m1",
              "options": [
                { "group": "a", "name": "Fast", "options": [{ "value": "m1", "name": "One" }] },
                { "group": "b", "name": "Smart", "options": [{ "value": "m2", "name": "Two" }] },
              ] },
            { "id": "only", "name": "Only", "category": "model_config", "type": "select",
              "currentValue": "x", "options": [{ "value": "x", "name": "X" }] },
            { "id": "agent", "name": "Agent", "type": "select", "currentValue": "default",
              "options": [{ "value": "default", "name": "Default" },
                          { "value": "web-fetch", "name": "web-fetch" }] },
        ]))
        .unwrap()
    }

    #[test]
    fn the_mode_and_the_model_come_first() {
        let options = options();
        let shown: Vec<String> = shown_options(&options)
            .iter()
            .map(|o| o.id.to_string())
            .collect();
        // A select with one value has nothing to choose, nor one of an unknown kind.
        assert_eq!(shown, ["mode", "model", "effort"]);
        let (current, choices) = select(&options[2]).unwrap();
        assert_eq!(current.to_string(), "m1");
        let groups: Vec<_> = choices.iter().map(|c| (c.group, c.name)).collect();
        assert_eq!(groups, [(Some("Fast"), "One"), (Some("Smart"), "Two")]);
        assert!(is_mode(&options[0]));
    }

    #[test]
    fn remembered_choices_apply_when_still_offered() {
        let options = options();
        let remembered: BTreeMap<String, String> = [
            ("effort", "high"),
            ("model", "m2"),
            ("gone", "x"),
            ("mode", "full"),
            ("agent", "web-fetch"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let order = remembered_order(&options, &remembered);
        let ids: Vec<&str> = order.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(ids, ["model", "effort"]);
        assert!(applies(&options, "model", "m2"));
        assert!(applies(&options, "effort", "high"));
        // Already chosen, no longer offered, or a mode: left alone.
        assert!(!applies(&options, "model", "m1"));
        assert!(!applies(&options, "model", "m9"));
        assert!(!applies(&options, "gone", "x"));
        assert!(!applies(&options, "mode", "full"));
        assert!(!applies(&options, "agent", "web-fetch"));
    }
}
