# 0023 The prompt prefix is written once, and a change to it is content, not an edit

- Status: Accepted
- Supersedes: none
- Related: `harness/core/src/core/mod.rs` (`reconfigure_in_place`),
  `harness/core/src/core/features/instructions.rs`,
  `vibe/cli-rust/src/server/cache_stats.rs`

## Context

A provider reads its prompt cache from the start of a request. Everything the
previous request already sent at the same offset is served from cache and billed
at the cache-read price; the first byte that differs re-bills everything after
it at the input price. A session therefore pays for its prefix once per change,
and the whole history behind the change rides on that prefix.

The harness used to treat a mid-session prompt change as an edit: a changed
catalog (a server arriving, a connector toggled, a plugin reloaded, a skill
becoming loadable) or changed instructions rewrote the history's first message in
place. That invalidated the cache for the entire history, which is the most
expensive thing a harness can do to a long conversation, and it happened at a
moment — a configuration change — that says nothing about the conversation's
length.

Pi (`earendil-works/pi`) solves the same problem by never showing a provider a
different prefix: the initial prompt and tool loadout live in the transcript's
first system message, and later prompt and tool changes are appended as deltas
before the next request. On Anthropic it goes further, keeping the tools array
frozen (initial tools plus a deferred placeholder) and defining tools that arrive
mid-session inside `tool_addition` blocks, so the cached prefix survives even a
tool list change.

## Decision

**The first message is written once, when a session takes its first message, and
is never rewritten.**

- A prompt change reaches the model as an instruction note appended before the
  next Turn, under `core.system_prompt`, carrying only the lines the new prompt
  adds. The note is deduplicated against what is already noted and bounded; a
  change too large to carry as a note (`MAX_ADDED_CHARS`) still falls back to the
  in-place rewrite, which is the one case where the cache is knowingly lost.
- Instructions resent unchanged are not a change at all: the comparison is on the
  text, not on whether an update carried any.
- Compaction is exempt from the rule rather than from the principle: it replaces
  the context deliberately, everything after it re-bills once, and the note
  delivery resumes from the new prefix.
- The client reports what the rule is worth. `SessionStats` carries the cached
  share of the prompt for the session and for the last turn, and a turn that
  re-reads more than `MISS_NOISE_FLOOR_TOKENS` of what the turn before it had
  cached raises a notice naming the tokens and the extra cost.

**The tool array is written once per session, too.** A tool that arrives after
the session's first request joins the program catalog instead of the flat list
(`features/deferred_tools.rs`): the model reaches it through `run_typescript`,
`search_tool_functions` finds it, and the tool section's new line reaches the
model as the same kind of note. Exposure a host sets for a tool the session
already knows is left alone — that is a decision, not an arrival — and a session
with programs off keeps the tool where the host put it, since a tool the model
cannot call is worse than a re-read. Pi does the same thing with provider-native
deferred definitions and `tool_addition` blocks; Vibe's equivalent is the program
catalog it already had.

`skill` is the one built-in that can still appear mid-session, because
`skills.mode = when_configured` waits for a non-empty catalog. `enabled` now
offers it from the first request; the default stays as it was, because offering
a tool with nothing to load costs every session that has no skills.

Measured with `tests/prefix_diff.rs` (six scenarios, prefix compared byte for
byte against the previous request):

| scenario, second turn | before | after |
| --- | --- | --- |
| instructions edited | prompt rewritten, 4,142/18,873 bytes kept | prompt kept, 8,458/18,950 |
| skill arrives | prompt **and** tools changed, 51/21,553 | prompt kept, tools kept (8,458/18,917) |
| MCP tools arrive | prompt **and** tools changed, 4,196/18,887 | prompt kept, tools kept (8,458/18,917) |

## Consequences

- A conversation's prefix is stable for its whole life. A configuration change
  costs the tokens of its delta, not the history.
- The model can read text in its system prompt that a later note supersedes. That
  is the price of not rewriting the prefix, and the note says so.
- Instructions that shrink are not delivered as a delta; only added lines are.
  Removing a rule mid-session leaves the old text in place until the session
  restarts. Rewriting the prefix to say less would cost more than it saves.
- A miss notice reports tokens and money, not a cause: the client can tell that
  the cache missed, not why. Naming the cause (an idle gap past the provider's
  TTL, a model switch, a config change) needs the session's own record of those
  events and is left for a later change.
