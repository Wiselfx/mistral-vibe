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

**Not yet done, and the next step if prefix churn matters more: deferred tool
definitions.** A new tool still changes the request's tool array, which sits in
the prefix. Pi avoids it by keeping the array fixed and describing arriving tools
as content. Vibe has the ingredients (`CatalogPlacement::Instructions` already
carries catalogs as notes, and `run_typescript` already hides most tools behind
`search_tool_functions`), so the work is a protocol for deferred definitions in
the adapters, not a redesign.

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
