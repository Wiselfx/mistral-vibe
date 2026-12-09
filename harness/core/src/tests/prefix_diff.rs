//! What a provider would re-read, scenario by scenario.
//!
//! Prints one `PREFIX|` line per request: the system prompt's fingerprint, the
//! tool catalog's, and how many bytes of the previous request in the same
//! scenario are still there at the same offset. Run with `--nocapture` and diff
//! two builds of the harness against each other.

use serde_json::Value;

use super::*;
use crate::core::testing::{
    Action, HarnessConfigUpdate, HarnessState, ModelMessageUpdate, Step, UserMessageMode, advance,
    advance_llm, advance_tool, assistant_text, assistant_tool, awaiting_action_id, config,
    initial_state, reconfigure, user_message,
};

/// One request, reduced to what decides a cache read.
struct Sent {
    system: String,
    tools: String,
    messages: Vec<String>,
}

impl Sent {
    fn bytes(&self) -> usize {
        self.system.len() + self.tools.len() + self.messages.iter().map(String::len).sum::<usize>()
    }
}

fn sent(step: &Step) -> Sent {
    for effect in &step.effects {
        if let Action::Completion { model_input, .. } = effect {
            let ModelMessageUpdate::Replace { messages, .. } = &model_input.messages else {
                panic!("a turn sends the whole message list");
            };
            let mut rendered: Vec<String> = messages
                .iter()
                .map(|message| serde_json::to_string(message).unwrap())
                .collect();
            let system = rendered.first().cloned().unwrap_or_default();
            return Sent {
                system,
                tools: serde_json::to_string(&model_input.tool_catalog).unwrap(),
                messages: std::mem::take(&mut rendered),
            };
        }
    }
    panic!("a turn asks the model");
}

/// Bytes of `before` still at the same offset in `after`: what a provider serves
/// from cache instead of re-reading. The first differing byte ends it.
fn shared_prefix_bytes(before: &Sent, after: &Sent) -> usize {
    let a = before.system.as_bytes();
    let b = after.system.as_bytes();
    let first = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    if first < a.len() {
        // A different system prompt re-bills everything behind it.
        return first;
    }
    let mut total = before.system.len();
    for (old, new) in before.messages.iter().zip(&after.messages) {
        if old != new {
            break;
        }
        total += old.len();
    }
    total.min(after.bytes())
}

/// FNV-1a: stable across builds and runs, unlike `DefaultHasher`.
fn fingerprint(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn before_len(before: &Option<Sent>) -> usize {
    before.as_ref().map_or(0, |sent| sent.messages.len())
}

struct Case {
    name: &'static str,
    run: fn(),
}

fn report(name: &str, turn: usize, before: Option<&Sent>, now: &Sent) {
    let (sys, tools, kept) = match before {
        Some(before) => (
            if before.system == now.system { "same" } else { "CHANGED" },
            if before.tools == now.tools { "same" } else { "CHANGED" },
            shared_prefix_bytes(before, now),
        ),
        None => ("first", "first", now.bytes()),
    };
    println!(
        "PREFIX|{name}|turn{turn}|sys={sys}|tools={tools}|kept={kept}/{}|sys_fp={}|tools_fp={}",
        now.bytes(),
        fingerprint(&now.system),
        fingerprint(&now.tools),
    );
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

fn drift(state: HarnessState, text: &str) -> HarnessState {
    reconfigure(state, update(json!({"system_instructions": text}))).expect("the change applies")
}

/// Straight conversation: nothing about the prefix should move.
fn plain() {
    let mut before: Option<Sent> = None;
    let mut state = start();
    for (index, text) in ["one", "two", "three"].iter().enumerate() {
        let step = turn(state, text);
        let now = sent(&step);
        report("plain", index + 1, before.as_ref(), &now);
        before = Some(now);
        state = reply(step, "ack");
    }
}

/// A tool round trip, the case that moves the tail furthest: the assistant calls,
/// the runtime answers, the model is asked again.
fn tool_roundtrip() {
    let mut before: Option<Sent> = None;
    let mut state = start();
    let step = turn(state, "list the files");
    let now = sent(&step);
    report("tool_roundtrip", 1, before.as_ref(), &now);
    before = Some(now);

    let step = advance_llm(step.state, assistant_tool("bash", json!({"command": "ls"})));
    let action_id = awaiting_action_id(&step.state);
    let step = advance_tool(step.state, action_id, json!({"stdout": "a\nb"}), None);
    let now = sent(&step);
    report("tool_roundtrip", 2, before.as_ref(), &now);
    before = Some(now);

    state = reply(step, "two files");
    let step = turn(state, "and now?");
    let now = sent(&step);
    report("tool_roundtrip", 3, before.as_ref(), &now);
}

/// AGENTS.md edited between turns: the case that used to rewrite the prefix.
fn instructions_edit() {
    let mut before: Option<Sent> = None;
    let step = turn(start(), "hello");
    let now = sent(&step);
    report("instructions_edit", 1, before.as_ref(), &now);
    before = Some(now);
    let state = drift(reply(step, "hi"), "system\n\n## Project instructions\n\nAlways rebase.");
    let step = turn(state, "again");
    let now = sent(&step);
    report("instructions_edit", 2, before.as_ref(), &now);
}

/// The same instructions resent: a host that re-composes its prompt every turn.
fn instructions_resend() {
    let mut before: Option<Sent> = None;
    let step = turn(start(), "hello");
    let now = sent(&step);
    report("instructions_resend", 1, before.as_ref(), &now);
    before = Some(now);
    let state = drift(reply(step, "hi"), "system");
    let step = turn(state, "again");
    let now = sent(&step);
    report("instructions_resend", 2, before.as_ref(), &now);
}

/// A skill becoming loadable: a catalog change, and the tool list with it.
fn skill_arrival() {
    let mut before: Option<Sent> = None;
    let step = turn(start(), "hello");
    let now = sent(&step);
    report("skill_arrival", 1, before.as_ref(), &now);
    before = Some(now);
    let state = reply(step, "hi");
    let state = reconfigure(
        state,
        update(json!({"capabilities": {"skills": [{
            "name": "review",
            "description": "Review a change",
            "path": "/skills/review/SKILL.md"
        }]}})),
    )
    .expect("the change applies");
    let step = turn(state, "again");
    let now = sent(&step);
    report("skill_arrival", 2, before.as_ref(), &now);
}

/// An MCP server's tools arriving mid-session as program-only: callable through
/// `run_typescript`, never in the model's flat tool list.
fn tool_arrival_programmatic() {
    let mut before: Option<Sent> = None;
    let step = turn(start(), "hello");
    let now = sent(&step);
    report("tool_arrival_programmatic", 1, before.as_ref(), &now);
    before = Some(now);
    let state = reply(step, "hi");
    let state = reconfigure(
        state,
        update(json!({"capabilities": {"tool_groups": [{
            "name": "acme",
            "description": "Acme",
            "tools": [{
                "name": "acme_lookup",
                "description": "Look something up",
                "input_schema": {"type": "object"},
                "exposure": "programmatic"
            }]
        }]}})),
    )
    .expect("the change applies");
    let step = turn(state, "again");
    let now = sent(&step);
    report("tool_arrival_programmatic", 2, before.as_ref(), &now);
}

/// An MCP server's tools arriving mid-session.
fn tool_arrival() {
    let mut before: Option<Sent> = None;
    let step = turn(start(), "hello");
    let now = sent(&step);
    report("tool_arrival", 1, before.as_ref(), &now);
    before = Some(now);
    let state = reply(step, "hi");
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
    let step = turn(state, "again");
    let now = sent(&step);
    report("tool_arrival", 2, before.as_ref(), &now);
    for message in now.messages.iter().skip(before_len(&before)) {
        println!("NOTE|tool_arrival|{message}");
    }
}

/// A skill arriving while the session offers `skill` from its first request:
/// the same catalog change, without a tool appearing.
fn skill_arrival_stable() {
    let mut base = config();
    let mut value = serde_json::to_value(&base.settings.tools.skills).unwrap();
    value["mode"] = json!("enabled");
    base.settings.tools.skills = serde_json::from_value(value).unwrap();
    let mut before: Option<Sent> = None;
    let step = advance(
        initial_state(base).expect("the session opens"),
        user_message("hello", UserMessageMode::Queue),
    )
    .expect("the turn starts");
    let now = sent(&step);
    report("skill_arrival_stable", 1, before.as_ref(), &now);
    before = Some(now);
    let state = reply(step, "hi");
    let state = reconfigure(
        state,
        update(json!({"capabilities": {"skills": [{
            "name": "review",
            "description": "Review a change",
            "path": "/skills/review/SKILL.md"
        }]}})),
    )
    .expect("the change applies");
    let step = turn(state, "again");
    let now = sent(&step);
    report("skill_arrival_stable", 2, before.as_ref(), &now);
}

const CASES: [Case; 5] = [
    Case { name: "plain", run: plain },
    Case { name: "tool_roundtrip", run: tool_roundtrip },
    Case { name: "instructions_edit", run: instructions_edit },
    Case { name: "instructions_resend", run: instructions_resend },
    Case { name: "skill_arrival", run: skill_arrival },
];

/// The scenario set, plus the MCP case kept out of `CASES` because it needs a
/// tool group the canonical config has none of.
#[test]
fn dump_prefix_per_scenario() {
    for case in CASES {
        (case.run)();
    }
    tool_arrival();
    tool_arrival_programmatic();
    skill_arrival_stable();
    println!("PREFIX|done");
}
