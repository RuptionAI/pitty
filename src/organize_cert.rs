//! Decision rules for Organize, in the `leanrust-core-1` fragment.
//!
//! `runs_unreviewed`, `may_resend`, and `wait_seconds` are the certified
//! functions: what may reach Organize without a review, when a request may be
//! sent a second time, and how long to wait first. `leanrust prove` in the
//! LeanRust project checks this file with the kernel. The names of the tools,
//! the network, and the rest of Pitty are outside that proof.

use leanrust::{ensures, input, noninterference, trusted, unhackable};

/// `1` only for a call that Pitty knows as a read, that Organize also lists
/// as a read, and that marks nothing as received. Everything else is `0`: it
/// waits for a review.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(known_read) == 1 && old(listed_read) == 1 && old(marks) == 0 -> result == 1")]
#[ensures("old(known_read) < 1 || old(known_read) > 1 -> result == 0")]
#[ensures("old(listed_read) < 1 || old(listed_read) > 1 -> result == 0")]
#[ensures("old(marks) > 0 -> result == 0")]
#[input(known_read, trusted)]
#[input(listed_read, trusted)]
#[input(marks, trusted)]
pub(crate) fn runs_unreviewed(known_read: u64, listed_read: u64, marks: u64) -> u64 {
    if known_read < 1 {
        return 0;
    }
    if known_read > 1 {
        return 0;
    }
    if listed_read < 1 {
        return 0;
    }
    if listed_read > 1 {
        return 0;
    }
    if marks > 0 {
        return 0;
    }
    1
}

/// `1` when a request that was not confirmed may be sent again: it is safe to
/// repeat, and fewer than three attempts have been made.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(repeatable) == 1 && old(attempts) < 3 -> result == 1")]
#[ensures("old(repeatable) < 1 || old(repeatable) > 1 -> result == 0")]
#[ensures("old(attempts) >= 3 -> result == 0")]
#[input(repeatable, trusted)]
#[input(attempts, trusted)]
pub(crate) fn may_resend(repeatable: u64, attempts: u64) -> u64 {
    if repeatable < 1 {
        return 0;
    }
    if repeatable > 1 {
        return 0;
    }
    if attempts >= 3 {
        return 0;
    }
    1
}

/// Seconds to wait before sending again: what the server asked for, at least
/// one second and at most ten.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("result >= 1")]
#[ensures("result <= 10")]
#[ensures("old(asked) >= 1 && old(asked) <= 10 -> result == old(asked)")]
#[input(asked, trusted)]
pub(crate) fn wait_seconds(asked: u64) -> u64 {
    if asked < 1 {
        return 1;
    }
    if asked > 10 {
        return 10;
    }
    asked
}

pub(crate) fn unreviewed(known_read: bool, listed_read: bool, marks: usize) -> bool {
    runs_unreviewed(
        u64::from(known_read),
        u64::from(listed_read),
        u64::from(marks > 0),
    ) == 1
}

pub(crate) fn resend(repeatable: bool, attempts: u64) -> bool {
    may_resend(u64::from(repeatable), attempts) == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_listed_read_that_marks_nothing_skips_the_review() {
        assert!(unreviewed(true, true, 0));
        for (known, listed, marks) in [
            (false, true, 0),
            (true, false, 0),
            (true, true, 1),
            (true, true, 20),
            (false, false, 0),
        ] {
            assert!(
                !unreviewed(known, listed, marks),
                "{known} {listed} {marks}"
            );
        }
        // Values no caller passes fail closed.
        assert_eq!(runs_unreviewed(2, 1, 0), 0);
        assert_eq!(runs_unreviewed(1, 2, 0), 0);
    }

    #[test]
    fn a_request_is_repeated_only_when_that_is_safe_and_twice_at_most() {
        assert!(resend(true, 1) && resend(true, 2));
        assert!(!resend(true, 3) && !resend(true, 9));
        assert!(!resend(false, 0) && !resend(false, 1));
        assert_eq!(may_resend(2, 0), 0);
    }

    #[test]
    fn waits_stay_between_one_and_ten_seconds() {
        for (asked, waits) in [(0, 1), (1, 1), (7, 7), (10, 10), (11, 10), (u64::MAX, 10)] {
            assert_eq!(wait_seconds(asked), waits);
        }
    }
}
