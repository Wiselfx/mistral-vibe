//! What a session's prompt cache is worth, and when a turn paid for it again.
//!
//! The numbers are all already on the wire (`SessionStats`); this module only
//! reads them. Kept apart from the event loop so a future version of the CLI can
//! take the same rules without touching them, and so the thresholds have one
//! home.

use super::proto_stats::SessionStats;

/// Prompt tokens a single turn must re-read before a miss is a miss: below it a
/// cache breakpoint landing one message early explains the difference.
const MISS_NOISE_FLOOR_TOKENS: u64 = 1_024;

/// How long the miss notice stays up. Long enough to read the token count, short
/// enough not to sit over the transcript.
pub const MISS_NOTICE_SECS: u64 = 5;

/// A miss costs a notice once it is this big, in tokens, or this expensive.
const NOTICE_MIN_MISSED_TOKENS: u64 = 20_000;
const NOTICE_MIN_MISSED_COST: f64 = 0.1;

/// Prompt tokens a turn re-read that the turn before it had already cached.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CacheMiss {
    pub missed_tokens: u64,
    /// Extra dollars the miss cost, 0 when the session has no cached-input
    /// price to compare against.
    pub missed_cost: f64,
}

impl CacheMiss {
    /// Whether the miss is worth interrupting the user for. Small ones are the
    /// normal cost of a cache breakpoint sitting a message early.
    pub fn noticeworthy(&self) -> bool {
        self.missed_tokens >= NOTICE_MIN_MISSED_TOKENS
            || self.missed_cost >= NOTICE_MIN_MISSED_COST
    }

    pub fn message(&self) -> String {
        let tokens = format_tokens(self.missed_tokens);
        if self.missed_cost >= 0.01 {
            format!(
                "Prompt cache miss: {tokens} tokens re-read (~${:.2})",
                self.missed_cost
            )
        } else {
            format!("Prompt cache miss: {tokens} tokens re-read")
        }
    }
}

impl SessionStats {
    /// Share of the session's prompt tokens the provider served from its cache,
    /// or `None` before it ever reported any.
    pub fn session_cache_hit_rate(&self) -> Option<f64> {
        share(self.session_cached_tokens, self.session_prompt_tokens)
    }

    /// The same for the last turn alone, which is the one a change shows up in.
    pub fn last_turn_cache_hit_rate(&self) -> Option<f64> {
        share(self.last_turn_cached_tokens, self.last_turn_prompt_tokens)
    }

    /// What the turn behind `self` re-read although `previous` had cached it.
    ///
    /// `previous` is the snapshot taken before that turn ran. `None` when
    /// nothing is countable: no turn, a provider that never reported cache
    /// activity, or a context that legitimately became new content (compaction
    /// keeps less than half the prompt, so the next turn is not re-billing).
    pub fn cache_miss(&self, previous: &Self) -> Option<CacheMiss> {
        if self.last_turn_prompt_tokens == 0 {
            return None;
        }
        let reported = self.session_cached_tokens > 0 || previous.session_cached_tokens > 0;
        if !reported {
            return None;
        }
        if self.last_turn_prompt_tokens * 2 < previous.last_turn_prompt_tokens {
            return None;
        }
        let carried = previous.last_turn_prompt_tokens.min(self.last_turn_prompt_tokens);
        let missed = carried.saturating_sub(self.last_turn_cached_tokens);
        if missed <= MISS_NOISE_FLOOR_TOKENS {
            return None;
        }
        Some(CacheMiss {
            missed_tokens: missed,
            missed_cost: self.missed_cost(missed),
        })
    }

    /// The extra dollars `missed` tokens cost, at the price paid for input less
    /// the price the provider charges for a cache read.
    fn missed_cost(&self, missed: u64) -> f64 {
        let cached_price = self
            .cached_input_price_per_million
            .unwrap_or(self.input_price_per_million);
        let premium = (self.input_price_per_million - cached_price).max(0.0);
        missed as f64 * premium / 1_000_000.0
    }
}

fn share(cached: u64, prompt: u64) -> Option<f64> {
    (prompt > 0).then(|| cached.min(prompt) as f64 / prompt as f64)
}

/// Percent, to one decimal, as the footer has room for it.
pub fn format_rate(rate: f64) -> String {
    format!("{:.1}%", rate * 100.0)
}

fn format_tokens(tokens: u64) -> String {
    if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(prompt: u64, cached: u64, session_cached: u64) -> SessionStats {
        SessionStats {
            session_prompt_tokens: prompt,
            session_cached_tokens: session_cached,
            last_turn_prompt_tokens: prompt,
            last_turn_cached_tokens: cached,
            input_price_per_million: 2.0,
            cached_input_price_per_million: Some(0.2),
            ..SessionStats::default()
        }
    }

    #[test]
    fn a_rate_is_the_cached_share_of_the_prompt() {
        let session = stats(10_000, 9_000, 9_000);
        assert_eq!(session.session_cache_hit_rate(), Some(0.9));
        assert_eq!(session.last_turn_cache_hit_rate(), Some(0.9));
        assert_eq!(format_rate(0.9), "90.0%");
        assert_eq!(SessionStats::default().session_cache_hit_rate(), None);
    }

    #[test]
    fn a_rewritten_prompt_counts_as_a_miss() {
        let previous = stats(40_000, 38_000, 38_000);
        let now = stats(60_000, 0, 38_000);
        let miss = now.cache_miss(&previous).expect("a counted miss");
        assert_eq!(miss.missed_tokens, 40_000);
        assert!(miss.missed_cost > 0.0);
        assert!(miss.noticeworthy(), "40k re-read tokens is worth a notice");
        assert!(miss.message().contains("40.0k"));
    }

    /// A miss is reported from the first token it re-reads, but the user only
    /// hears about the ones past the noise floor: on a cheap model 10k tokens is
    /// a fraction of a cent.
    #[test]
    fn a_small_miss_is_counted_but_not_announced() {
        let previous = stats(10_000, 9_500, 9_500);
        let now = stats(20_000, 0, 9_500);
        let miss = now.cache_miss(&previous).expect("a counted miss");
        assert_eq!(miss.missed_tokens, 10_000);
        assert!(!miss.noticeworthy());
    }

    #[test]
    fn a_breakpoint_landing_early_is_not_a_miss() {
        let previous = stats(10_000, 9_500, 9_500);
        let now = stats(11_000, 10_500, 20_000);
        assert_eq!(now.cache_miss(&previous), None);
    }

    #[test]
    fn a_provider_that_never_reports_caching_is_not_a_miss() {
        let previous = stats(10_000, 0, 0);
        let now = stats(12_000, 0, 0);
        assert_eq!(now.cache_miss(&previous), None);
    }

    #[test]
    fn a_compacted_context_is_not_a_miss() {
        let previous = stats(100_000, 90_000, 90_000);
        let now = stats(20_000, 0, 90_000);
        assert_eq!(now.cache_miss(&previous), None, "the content is new, not re-billed");
    }

    #[test]
    fn a_miss_above_the_noise_floor_is_the_smallest_one_counted() {
        let previous = stats(10_000, 9_000, 9_000);
        let now = stats(12_000, 8_000, 17_000);
        let miss = now.cache_miss(&previous).expect("a counted miss");
        assert_eq!(miss.missed_tokens, 2_000);
        assert!(!miss.noticeworthy());
    }
}
