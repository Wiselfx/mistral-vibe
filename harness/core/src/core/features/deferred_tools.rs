//! Tools that arrive after the session's first request join the program catalog
//! instead of the model's flat tool list.
//!
//! A tool in the flat list sits in the request's tool array, which the provider
//! reads as part of its cached prefix: adding one there re-bills the whole
//! history behind it. A program-only tool sits in no request at all — the model
//! reaches it through `run_typescript`, and the tool section of the prompt names
//! it, which is appended as a note. So a server arriving mid-session costs the
//! note, not the conversation.
//!
//! Only an arrival is moved. Exposure a host sets for a tool the session already
//! knows is left alone: that is a decision, not an arrival. And a session with
//! programs off keeps the tool where the host put it, since a tool the model
//! cannot call is worse than a re-read.

use crate::core::capabilities::HarnessCapabilitySet;
use crate::core::config::{HarnessConfig, HarnessConfigUpdate, ProvidedToolExposure};

/// The update to apply, with tools the session has not seen yet moved out of the
/// flat list.
pub(crate) fn defer_late_tools(
    current: &HarnessConfig,
    update: HarnessConfigUpdate,
) -> HarnessConfigUpdate {
    let Some(capabilities) = update.capabilities.clone() else {
        return update;
    };
    if !current.settings.tools.programmatic.is_enabled() {
        return update;
    }
    let known = known_tool_names(&current.capabilities);
    let deferred = defer_new(&capabilities, &known);
    HarnessConfigUpdate {
        capabilities: Some(deferred),
        ..update
    }
}

fn known_tool_names(capabilities: &HarnessCapabilitySet) -> Vec<String> {
    capabilities
        .tool_groups
        .iter()
        .flat_map(|group| group.tools.iter())
        .map(|tool| tool.name.clone())
        .collect()
}

fn defer_new(
    capabilities: &HarnessCapabilitySet,
    known: &[String],
) -> HarnessCapabilitySet {
    let mut deferred = capabilities.clone();
    for group in &mut deferred.tool_groups {
        for tool in &mut group.tools {
            if known.contains(&tool.name) {
                continue;
            }
            // `is_programmatic` is true for a tool in the flat list too, so
            // compare the exposure itself: only program-only stays.
            if tool.exposure == ProvidedToolExposure::Programmatic {
                continue;
            }
            tool.exposure = ProvidedToolExposure::Programmatic;
        }
    }
    deferred
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::{ProvidedToolDefinition, ToolGroupDefinition};
    use serde_json::json;

    fn tool(name: &str, exposure: ProvidedToolExposure) -> ProvidedToolDefinition {
        ProvidedToolDefinition {
            name: name.to_string(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            output_schema: None,
            exposure,
            direct_name: None,
        }
    }

    fn group(name: &str, tools: Vec<ProvidedToolDefinition>) -> ToolGroupDefinition {
        ToolGroupDefinition {
            name: name.to_string(),
            description: String::new(),
            metadata: None,
            icon_url: None,
            tools,
        }
    }

    fn harness(programmatic: bool, groups: Vec<ToolGroupDefinition>) -> HarnessConfig {
        let mut config = crate::core::testing::config();
        // Flip only the mode, so a field the settings grow later keeps its
        // default here instead of failing this test.
        let mut value = serde_json::to_value(&config.settings.tools.programmatic).unwrap();
        value["mode"] = json!(if programmatic { "enabled" } else { "disabled" });
        config.settings.tools.programmatic = serde_json::from_value(value).unwrap();
        config.capabilities.tool_groups = groups;
        config
    }

    fn update(capabilities: HarnessCapabilitySet) -> HarnessConfigUpdate {
        HarnessConfigUpdate {
            capabilities: Some(capabilities),
            ..HarnessConfigUpdate::default()
        }
    }

    /// The case the change exists for: a server whose tools the session has never
    /// seen arrives with them in the flat list.
    #[test]
    fn a_tool_the_session_has_not_seen_leaves_the_flat_list() {
        let current = harness(true, vec![group("own", vec![tool("bash", ProvidedToolExposure::Direct)])]);
        let arriving = HarnessCapabilitySet {
            tool_groups: vec![group(
                "acme",
                vec![tool("acme_lookup", ProvidedToolExposure::DirectAndProgrammatic)],
            )],
            ..HarnessCapabilitySet::default()
        };

        let deferred = defer_late_tools(&current, update(arriving)).capabilities.expect("capabilities");
        assert_eq!(deferred.tool_groups[0].tools[0].exposure, ProvidedToolExposure::Programmatic);
    }

    /// Exposure a host sets for a tool the session already knows is a decision,
    /// not an arrival: it is left where the host put it.
    #[test]
    fn a_known_tool_keeps_the_exposure_it_is_sent_with() {
        let current = harness(true, vec![group("acme", vec![tool("acme_lookup", ProvidedToolExposure::Programmatic)])]);
        let resent = HarnessCapabilitySet {
            tool_groups: vec![group(
                "acme",
                vec![tool("acme_lookup", ProvidedToolExposure::Direct)],
            )],
            ..HarnessCapabilitySet::default()
        };

        let deferred = defer_late_tools(&current, update(resent)).capabilities.expect("capabilities");
        assert_eq!(deferred.tool_groups[0].tools[0].exposure, ProvidedToolExposure::Direct);
    }

    /// Without programs the model could never call a deferred tool, so nothing
    /// moves and the re-read stands.
    #[test]
    fn a_session_without_programs_keeps_the_tool_in_the_flat_list() {
        let current = harness(false, vec![group("own", vec![tool("bash", ProvidedToolExposure::Direct)])]);
        let arriving = HarnessCapabilitySet {
            tool_groups: vec![group("acme", vec![tool("acme_lookup", ProvidedToolExposure::Direct)])],
            ..HarnessCapabilitySet::default()
        };

        let deferred = defer_late_tools(&current, update(arriving)).capabilities.expect("capabilities");
        assert_eq!(deferred.tool_groups[0].tools[0].exposure, ProvidedToolExposure::Direct);
    }

    /// An update that says nothing about capabilities is not rewritten.
    #[test]
    fn an_update_without_capabilities_is_untouched() {
        let current = harness(true, Vec::new());
        let plain = HarnessConfigUpdate {
            system_instructions: Some("new".to_string()),
            ..HarnessConfigUpdate::default()
        };
        let deferred = defer_late_tools(&current, plain);
        assert!(deferred.capabilities.is_none());
        assert_eq!(deferred.system_instructions.as_deref(), Some("new"));
    }
}
