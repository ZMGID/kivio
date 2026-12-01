use jsonc_parser::cst::{CstInputValue, CstObject, CstRootNode};
use jsonc_parser::ParseOptions;
use regex::Regex;
use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

type Grants = BTreeMap<String, &'static str>;

/// OpenCode applies global rules first, then agent-specific rules in source order.
/// The v1 "agent"/"mode" maps and v2 "agents" arrays both use the last matching rule.
pub(super) fn with_grants(raw: &str, grants: &Grants) -> Option<String> {
    if let Some(merged) = merge_jsonc(raw, grants) {
        return Some(merged);
    }
    // OpenCode substitutes before parsing, so an unquoted {env:RULES} need not be JSONC yet.
    // Numeric markers parse inside or outside quotes. Never resolve user variables or read files.
    static SUBSTITUTION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{(?:env|file):[^}]+\}").unwrap());
    if raw.contains(MARKER) || grants.keys().any(|action| action.contains(MARKER)) {
        return None;
    }
    let mut slots = Vec::new();
    let masked = SUBSTITUTION.replace_all(raw, |capture: &regex::Captures<'_>| {
        let marker = format!("{MARKER}{:016}", slots.len());
        slots.push((marker.clone(), capture[0].to_owned()));
        marker
    });
    if slots.is_empty() {
        return None;
    }
    let mut merged = merge_jsonc(&masked, grants)?;
    for (marker, original) in slots {
        merged = merged.replace(&marker, &original);
    }
    Some(merged)
}

const MARKER: &str = "947513670284153";

fn stable_keys(object: &CstObject) -> bool {
    let mut seen = HashSet::new();
    object.properties().iter().all(|property| {
        property.decoded_name().is_some_and(|key| {
            !key.contains("{env:")
                && !key.contains("{file:")
                && !key.contains(MARKER)
                && seen.insert(key)
        })
    })
}

fn merge_jsonc(raw: &str, grants: &Grants) -> Option<String> {
    let tree = CstRootNode::parse(
        raw,
        &ParseOptions {
            allow_loose_object_property_names: false,
            allow_missing_commas: false,
            ..Default::default()
        },
    )
    .ok()?;
    let root = tree.object_value()?;
    if !stable_keys(&root) {
        return None;
    }
    let sections = ["agents", "mode", "agent"];
    for key in sections {
        if root.get(key).is_some() && !stable_keys(&root.object_value(key)?) {
            return None;
        }
    }
    for mode in ["build", "plan"] {
        let mut configured = sections.into_iter().filter(|key| {
            root.object_value(key)
                .is_some_and(|modes| modes.get(mode).is_some())
        });
        let section = configured
            .next()
            .unwrap_or(if root.get("agents").is_some() {
                "agents"
            } else {
                "agent"
            });
        if configured.next().is_some() {
            return None;
        }
        let agent = root
            .object_value_or_create(section)?
            .object_value_or_create(mode)?;
        if !stable_keys(&agent) {
            return None;
        }
        append_grants(&agent, grants, section == "agents")?;
    }
    // Keep the original global grants for other agents where the document can represent them.
    append_grants(&root, grants, root.get("permissions").is_some());
    Some(tree.to_string())
}

fn append_grants(owner: &CstObject, grants: &Grants, native: bool) -> Option<()> {
    if native {
        let rules = owner.array_value_or_create("permissions")?;
        for action in grants.keys() {
            rules.append(CstInputValue::Object(vec![
                ("action".into(), action.as_str().into()),
                ("resource".into(), "*".into()),
                ("effect".into(), "allow".into()),
            ]));
        }
        return Some(());
    }
    // V1 accepts a scalar as shorthand for a wildcard rule.
    if let Some(property) = owner.get("permission") {
        if let Some(scalar) = property.value()?.as_string_lit() {
            let effect = scalar.decoded_value().ok()?;
            if !matches!(effect.as_str(), "allow" | "ask" | "deny") {
                return None;
            }
            property.set_value(CstInputValue::Object(vec![("*".into(), effect.into())]));
        }
    }
    let permissions = owner.object_value_or_create("permission")?;
    let tools = owner.object_value("tools");
    if !stable_keys(&permissions) || tools.as_ref().is_some_and(|map| !stable_keys(map)) {
        return None;
    }
    for action in grants.keys() {
        // V1 retains a key's first position even when a later value overwrites it.
        // Remove its previous position so a later wildcard cannot mask this grant.
        if let Some(property) = tools.as_ref().and_then(|tools| tools.get(action)) {
            property.remove();
        }
        if let Some(property) = permissions.get(action) {
            property.remove();
        }
        permissions.append(action, "allow".into());
    }
    Some(())
}
