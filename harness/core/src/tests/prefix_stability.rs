//! A fake model driven turn by turn: whatever the provider already read as the
//! prompt prefix is never rewritten, so its KV cache keeps hitting however the
//! configuration churns between turns.

use serde_json::Value;

use super::*;
use crate::core::testing::{
    Action, HarnessConfigUpdate, HarnessState, ModelMessageUpdate, Step, UserMessageMode, advance,
    advance_llm, assistant_text, config, initial_state, reconfigure, user_message,
};

/// What a provider caches: the rendered messages and, separately, the tool
/// catalog (which the provider formats itself).
#[derive(Clone, Debug, PartialEq)]
struct Prefix {
    messages: Vec<Value>,
    tools: Value,
}

fn request_prefix(step: &Step) -> Prefix {
    for effect in &step.effects {
        if let Action::Completion { model_input, .. } = effect {
            let ModelMessageUpdate::Replace { messages, .. } = &model_input.messages else {
                panic!("a turn sends the whole message list");
            };
            return Prefix {
                messages: messages
                    .iter()
                    .map(|message| serde_json::to_value(message).unwrap())
                    .collect(),
                tools: serde_json::to_value(&model_input.tool_catalog).unwrap(),
            };
        }
    }
    panic!("a turn asks the model");
}

fn system_text(prefix: &Prefix) -> &Value {
    prefix.messages.first().expect("the system prompt leads")
}

/// Everything the provider cached for the earlier request is still there, in
/// the same place, byte for byte.
fn assert_prefix_kept(before: &Prefix, after: &Prefix, case: &str) {
    assert_messages_kept(before, after, case);
    assert_eq!(
        before.tools, after.tools,
        "{case}: the tool catalog changed under the cached prefix"
    );
}

/// The same, for a change that legitimately adds to the tool catalog: the
/// messages the provider already read must still be where it left them.
fn assert_messages_kept(before: &Prefix, after: &Prefix, case: &str) {
    assert_eq!(
        system_text(before),
        system_text(after),
        "{case}: the system prompt was rewritten"
    );
    let kept = after
        .messages
        .get(..before.messages.len())
        .unwrap_or_else(|| panic!("{case}: the history shrank"));
    assert_eq!(kept, before.messages.as_slice(), "{case}: the history moved");
}

fn start() -> HarnessState {
    initial_state(config()).expect("the session opens")
}

fn turn(state: HarnessState, text: &str) -> Step {
    advance(state, user_message(text, UserMessageMode::Queue)).expect("the turn starts")
}

fn reply(step: Step, text: &str) -> HarnessState {
    advance_llm(step.state, assistant_text(text)).state
}

fn update(changes: Value) -> HarnessConfigUpdate {
    serde_json::from_value(changes).expect("a valid configuration update")
}

/// The case the whole exercise is about: resent instructions that say
/// something new, and a catalog that changed, must not rewrite the prefix the
/// provider already cached for the turns before.
#[test]
fn a_configuration_change_between_turns_keeps_the_cached_prefix() {
    let first = turn(start(), "hello");
    let cached = request_prefix(&first);
    let state = reply(first, "hi");
    let state = reconfigure(
        state,
        update(json!({"system_instructions": "system\n\n## Project instructions\n\nNew rule."})),
    )
    .expect("the change applies");
    let second = turn(state, "again");
    let after = request_prefix(&second);

    assert_prefix_kept(&cached, &after, "instructions changed");
    // The fix is not "drop the change": the model still reads the new rule,
    // appended after the messages the provider already cached.
    let delivered = after.messages[cached.messages.len()..]
        .iter()
        .any(|message| message.to_string().contains("New rule."));
    assert!(delivered, "the new instructions never reached the model");
}

/// A skill arriving changes the catalog, and the tool list with it. The
/// messages the provider cached must not move.
#[test]
fn a_catalog_change_between_turns_keeps_the_cached_messages() {
    let first = turn(start(), "hello");
    let cached = request_prefix(&first);
    let state = reply(first, "hi");
    let state = reconfigure(
        state,
        update(json!({"capabilities": {"skills": [{
            "name": "review",
            "description": "Review a change",
            "path": "/skills/review/SKILL.md"
        }]}})),
    )
    .expect("the change applies");
    let second = turn(state, "again");

    assert_messages_kept(&cached, &request_prefix(&second), "catalog changed");
}

/// A server's tools arriving mid-session join the program catalog, so the tool
/// array the provider cached does not move, and the arrival is named after it.
#[test]
fn tools_arriving_between_turns_leave_the_cached_prefix_alone() {
    let first = turn(start(), "hello");
    let cached = request_prefix(&first);
    let state = reply(first, "hi");
    let state = reconfigure(
        state,
        update(json!({"capabilities": {"tool_groups": [{
            "name": "acme",
            "description": "Acme",
            "tools": [{
                "name": "acme_lookup",
                "description": "Look something up",
                "input_schema": {"type": "object"},
                "exposure": "direct_and_programmatic"
            }]
        }]}})),
    )
    .expect("the change applies");
    let second = turn(state, "again");
    let after = request_prefix(&second);

    assert_prefix_kept(&cached, &after, "tools arrived");
    // The arrival is named where the prompt names tool groups; the functions
    // themselves stay behind `search_tool_functions`.
    let named = after.messages[cached.messages.len()..]
        .iter()
        .any(|message| message.to_string().contains("acme"));
    assert!(named, "the model never learned the tool arrived");
}

#[test]
fn resent_identical_instructions_keep_the_cached_prefix() {
    let first = turn(start(), "hello");
    let cached = request_prefix(&first);
    let state = reply(first, "hi");
    let state = reconfigure(state, update(json!({"system_instructions": "system"})))
        .expect("the change applies");
    let second = turn(state, "again");

    assert_prefix_kept(&cached, &request_prefix(&second), "instructions resent");
}

/// Measure, do not assume: the drift the host produces between turns is a
/// section that appeared, so the run prints how much of the prefix each turn
/// still shares with the request before it.
#[test]
fn every_turn_shares_the_prefix_of_the_one_before() {
    let mut cached: Option<Prefix> = None;
    let mut state = start();
    for (index, text) in ["one", "two", "three"].iter().enumerate() {
        let step = turn(state, text);
        let prefix = request_prefix(&step);
        if let Some(before) = &cached {
            assert_prefix_kept(before, &prefix, &format!("turn {}", index + 1));
        }
        cached = Some(prefix);
        state = reply(step, "ack");
        state = reconfigure(
            state,
            update(json!({"system_instructions": format!("system\n\n## Turn {index}\n\nDrift.")})),
        )
        .expect("the change applies");
    }
}
