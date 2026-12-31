//! Size-limit, page-length, conversation-role, and tool-output budget rules
//! in the `leanrust-core-1` fragment.

use leanrust::{ensures, input, noninterference, trusted, unhackable};

/// `1` iff `min_mib >= 1`, `min_mib <= max_mib`, and `mib` lies within
/// `[min_mib, max_mib]`.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(min_mib) < 1 || old(min_mib) > old(max_mib) -> result == 0")]
#[ensures("old(mib) < old(min_mib) || old(mib) > old(max_mib) -> result == 0")]
#[ensures(
    "old(min_mib) >= 1 && old(min_mib) <= old(max_mib) && old(mib) >= old(min_mib) && old(mib) <= old(max_mib) -> result == 1"
)]
#[input(mib, trusted)]
#[input(min_mib, trusted)]
#[input(max_mib, trusted)]
pub(crate) fn check_mib_bound(mib: u64, min_mib: u64, max_mib: u64) -> u64 {
    if min_mib < 1 {
        return 0;
    }
    if min_mib > max_mib {
        return 0;
    }
    if mib < min_mib {
        return 0;
    }
    if mib > max_mib {
        return 0;
    }
    1
}

/// Clamp a page text budget into `[min_chars, max_chars]`, failing closed to `0`
/// if `min_chars > max_chars`.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(min_chars) > old(max_chars) -> result == 0")]
#[ensures("old(min_chars) <= old(max_chars) -> result >= old(min_chars)")]
#[ensures("old(min_chars) <= old(max_chars) -> result <= old(max_chars)")]
#[ensures(
    "old(min_chars) <= old(max_chars) && old(requested) >= old(min_chars) && old(requested) <= old(max_chars) -> result == old(requested)"
)]
#[input(requested, trusted)]
#[input(min_chars, trusted)]
#[input(max_chars, trusted)]
pub(crate) fn clamp_page_chars(requested: u64, min_chars: u64, max_chars: u64) -> u64 {
    if min_chars > max_chars {
        return 0;
    }
    if requested < min_chars {
        return min_chars;
    }
    if requested > max_chars {
        return max_chars;
    }
    requested
}

/// Certifies strict `user` / `assistant` alternation starting with `user`.
/// Role codes: `0` start-of-chat, `1` user, `2` assistant.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(prev_role) == 0 && old(curr_role) == 1 -> result == 1")]
#[ensures("old(prev_role) == 1 && old(curr_role) == 2 -> result == 1")]
#[ensures("old(prev_role) == 2 && old(curr_role) == 1 -> result == 1")]
#[ensures("old(curr_role) < 1 || old(curr_role) > 2 -> result == 0")]
#[ensures("old(prev_role) == old(curr_role) -> result == 0")]
#[input(prev_role, trusted)]
#[input(curr_role, trusted)]
pub(crate) fn next_role_valid(prev_role: u64, curr_role: u64) -> u64 {
    if prev_role == 0 && curr_role == 1 {
        return 1;
    }
    if prev_role == 1 && curr_role == 2 {
        return 1;
    }
    if prev_role == 2 && curr_role == 1 {
        return 1;
    }
    0
}

/// Per-call tool output cap: returns `0` when below `min_usable`, otherwise
/// `min(remaining, cap)`.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(remaining) < old(min_usable) || old(cap) < old(min_usable) -> result == 0")]
#[ensures("result == 0 || result >= old(min_usable)")]
#[ensures("result <= old(remaining)")]
#[ensures("result <= old(cap)")]
#[input(remaining, trusted)]
#[input(cap, trusted)]
#[input(min_usable, trusted)]
pub(crate) fn tool_output_budget(remaining: u64, cap: u64, min_usable: u64) -> u64 {
    if remaining < min_usable {
        return 0;
    }
    if cap < min_usable {
        return 0;
    }
    if remaining > cap {
        return cap;
    }
    remaining
}

pub(crate) fn valid_mib(mib: u64, min_mib: u64, max_mib: u64) -> bool {
    check_mib_bound(mib, min_mib, max_mib) == 1
}

pub(crate) fn page_chars(requested: usize, min_chars: usize, max_chars: usize) -> usize {
    clamp_page_chars(requested as u64, min_chars as u64, max_chars as u64) as usize
}

pub(crate) fn output_budget(remaining: usize, cap: usize, min_usable: usize) -> Option<usize> {
    let budget = tool_output_budget(remaining as u64, cap as u64, min_usable as u64) as usize;
    (budget >= min_usable).then_some(budget)
}

pub(crate) fn validate_roles(messages: &[pitty_core::Message]) -> Result<(), &'static str> {
    let mut prev = 0u64;
    for message in messages {
        let curr = match message.role.as_str() {
            "user" => 1,
            "assistant" => 2,
            _ => 0,
        };
        if next_role_valid(prev, curr) != 1 {
            return Err("Messages must alternate between user and assistant, with nonempty text.");
        }
        prev = curr;
    }
    if prev != 1 {
        return Err("A conversation must end with a user message.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mib_and_page_bounds_match_limits() {
        assert!(valid_mib(16, 1, 64));
        assert!(!valid_mib(0, 1, 64));
        assert!(!valid_mib(65, 1, 64));
        assert!(!valid_mib(10, 20, 10));

        assert_eq!(page_chars(500, 1_000, 40_000), 1_000);
        assert_eq!(page_chars(12_000, 1_000, 40_000), 12_000);
        assert_eq!(page_chars(99_999, 1_000, 40_000), 40_000);
        assert_eq!(clamp_page_chars(10, 50, 10), 0);
    }

    #[test]
    fn role_alternation_and_tool_budget_enforce_invariants() {
        assert_eq!(next_role_valid(0, 1), 1);
        assert_eq!(next_role_valid(1, 2), 1);
        assert_eq!(next_role_valid(2, 1), 1);
        assert_eq!(next_role_valid(0, 2), 0);
        assert_eq!(next_role_valid(1, 1), 0);
        assert_eq!(next_role_valid(2, 2), 0);
        assert_eq!(next_role_valid(1, 3), 0);

        assert_eq!(output_budget(200, 65_536, 256), None);
        assert_eq!(output_budget(256, 65_536, 256), Some(256));
        assert_eq!(output_budget(100_000, 65_536, 256), Some(65_536));
    }
}
