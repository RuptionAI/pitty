//! Fail-closed tool approval and turn-budget rules in the `leanrust-core-1` fragment.
//!
//! `tool_gate`, `acp_decision`, and `turn_action` are the certified kernels:
//! - MCP never reads credential-like paths or external/unknown tools in any mode,
//!   and only permits safe reads under Ask.
//! - Interactive and ACP Ask mode requires explicit approval for every
//!   credential read, mutation/command, or external/unknown call.
//! - Unrecognized or unselected ACP permission responses fail closed to deny.
//! - Turn loops stop at `max_turns` and check in under Ask mode.

use leanrust::{ensures, input, noninterference, trusted, unhackable};

/// Channel codes: `1` interactive (TUI/CLI), `2` ACP, `3` MCP.
/// Mode codes: `1` ask, `2` auto, `3` off.
/// Tool class codes: `1` safe read, `2` credential read, `3` mutate/exec, `4` external/unknown.
///
/// Returns `0` refuse, `1` allow unreviewed, `2` require approval.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(channel) < 1 || old(channel) > 3 -> result == 0")]
#[ensures("old(mode) < 1 || old(mode) > 2 -> result == 0")]
#[ensures("old(tool_class) < 1 || old(tool_class) > 4 -> result == 0")]
#[ensures("old(channel) == 3 && old(tool_class) == 2 -> result == 0")]
#[ensures("old(channel) == 3 && old(tool_class) == 4 -> result == 0")]
#[ensures("old(channel) == 3 && old(mode) == 1 && old(tool_class) == 3 -> result == 0")]
#[ensures(
    "(old(channel) == 1 || old(channel) == 2) && old(mode) == 1 && old(tool_class) >= 2 && old(tool_class) <= 4 -> result == 2"
)]
#[ensures(
    "(old(channel) == 1 || old(channel) == 2 || old(channel) == 3) && (old(mode) == 1 || old(mode) == 2) && old(tool_class) == 1 -> result == 1"
)]
#[input(channel, trusted)]
#[input(mode, trusted)]
#[input(tool_class, trusted)]
pub(crate) fn tool_gate(channel: u64, mode: u64, tool_class: u64) -> u64 {
    if channel < 1 {
        return 0;
    }
    if channel > 3 {
        return 0;
    }
    if mode < 1 {
        return 0;
    }
    if mode > 2 {
        return 0;
    }
    if tool_class < 1 {
        return 0;
    }
    if tool_class > 4 {
        return 0;
    }
    if channel == 3 {
        if tool_class == 2 {
            return 0;
        }
        if tool_class == 4 {
            return 0;
        }
        if tool_class == 1 {
            return 1;
        }
        if mode == 2 {
            return 1;
        }
        return 0;
    }
    if tool_class == 1 {
        return 1;
    }
    if mode == 2 {
        return 1;
    }
    2
}

/// Certifies fail-closed parsing of an ACP host permission reply.
/// `selected`: `1` iff outcome == `"selected"`.
/// `option_code`: `1` allow-once, `2` allow-session, `3` reject-once, other = unknown.
/// Returns `0` deny, `1` allow once, `2` allow session.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(selected) < 1 || old(selected) > 1 -> result == 0")]
#[ensures("old(selected) == 1 && old(option_code) == 1 -> result == 1")]
#[ensures("old(selected) == 1 && old(option_code) == 2 -> result == 2")]
#[ensures("old(option_code) < 1 || old(option_code) > 2 -> result == 0")]
#[input(selected, trusted)]
#[input(option_code, trusted)]
pub(crate) fn acp_decision(selected: u64, option_code: u64) -> u64 {
    if selected < 1 {
        return 0;
    }
    if selected > 1 {
        return 0;
    }
    if option_code == 1 {
        return 1;
    }
    if option_code == 2 {
        return 2;
    }
    0
}

/// Certifies model-turn ceiling and Ask-mode check-in progression.
/// Returns `0` stop (limit or invalid mode), `1` continue, `2` ask check-in.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(max_turns) < 1 || old(turns) >= old(max_turns) -> result == 0")]
#[ensures("old(auto_mode) > 1 -> result == 0")]
#[ensures(
    "old(max_turns) >= 1 && old(turns) < old(max_turns) && old(auto_mode) == 1 -> result == 1"
)]
#[ensures(
    "old(max_turns) >= 1 && old(turns) < old(max_turns) && old(auto_mode) == 0 && old(check_in_interval) >= 1 && old(since_check_in) >= old(check_in_interval) -> result == 2"
)]
#[input(turns, trusted)]
#[input(max_turns, trusted)]
#[input(auto_mode, trusted)]
#[input(since_check_in, trusted)]
#[input(check_in_interval, trusted)]
pub(crate) fn turn_action(
    turns: u64,
    max_turns: u64,
    auto_mode: u64,
    since_check_in: u64,
    check_in_interval: u64,
) -> u64 {
    if max_turns < 1 {
        return 0;
    }
    if turns >= max_turns {
        return 0;
    }
    if auto_mode > 1 {
        return 0;
    }
    if auto_mode == 1 {
        return 1;
    }
    if check_in_interval >= 1 && since_check_in >= check_in_interval {
        return 2;
    }
    1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    Interactive,
    Acp,
    Mcp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolClass {
    SafeRead,
    CredentialRead,
    MutateOrExec,
    ExternalOrUnknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    Refuse,
    Allow,
    RequireApproval,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AcpVerdict {
    Deny,
    AllowOnce,
    AllowSession,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnStep {
    Stop,
    Continue,
    CheckIn,
}

pub(crate) fn gate(channel: Channel, mode: crate::ToolsSetting, class: ToolClass) -> Gate {
    let ch = match channel {
        Channel::Interactive => 1,
        Channel::Acp => 2,
        Channel::Mcp => 3,
    };
    let m = match mode {
        crate::ToolsSetting::Ask => 1,
        crate::ToolsSetting::Auto => 2,
        crate::ToolsSetting::Off => 3,
    };
    let tc = match class {
        ToolClass::SafeRead => 1,
        ToolClass::CredentialRead => 2,
        ToolClass::MutateOrExec => 3,
        ToolClass::ExternalOrUnknown => 4,
    };
    match tool_gate(ch, m, tc) {
        1 => Gate::Allow,
        2 => Gate::RequireApproval,
        _ => Gate::Refuse,
    }
}

pub(crate) fn classify_acp_reply(selected: bool, option_id: Option<&str>) -> AcpVerdict {
    let code = match option_id {
        Some("allow-once") => 1,
        Some("allow-session") => 2,
        Some("reject-once") => 3,
        _ => 0,
    };
    match acp_decision(u64::from(selected), code) {
        1 => AcpVerdict::AllowOnce,
        2 => AcpVerdict::AllowSession,
        _ => AcpVerdict::Deny,
    }
}

pub(crate) fn next_turn(
    turns: usize,
    max_turns: usize,
    auto: bool,
    since_check_in: usize,
    check_in_interval: usize,
) -> TurnStep {
    match turn_action(
        turns as u64,
        max_turns as u64,
        u64::from(auto),
        since_check_in as u64,
        check_in_interval as u64,
    ) {
        1 => TurnStep::Continue,
        2 => TurnStep::CheckIn,
        _ => TurnStep::Stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolsSetting;

    #[test]
    fn mcp_never_permits_credentials_or_external_and_ask_is_read_only() {
        for mode in [ToolsSetting::Ask, ToolsSetting::Auto, ToolsSetting::Off] {
            assert_eq!(
                gate(Channel::Mcp, mode, ToolClass::CredentialRead),
                Gate::Refuse
            );
            assert_eq!(
                gate(Channel::Mcp, mode, ToolClass::ExternalOrUnknown),
                Gate::Refuse
            );
        }
        assert_eq!(
            gate(Channel::Mcp, ToolsSetting::Ask, ToolClass::SafeRead),
            Gate::Allow
        );
        assert_eq!(
            gate(Channel::Mcp, ToolsSetting::Ask, ToolClass::MutateOrExec),
            Gate::Refuse
        );
        assert_eq!(
            gate(Channel::Mcp, ToolsSetting::Auto, ToolClass::MutateOrExec),
            Gate::Allow
        );
    }

    #[test]
    fn interactive_and_acp_ask_require_approval_for_every_gated_class() {
        for channel in [Channel::Interactive, Channel::Acp] {
            assert_eq!(
                gate(channel, ToolsSetting::Ask, ToolClass::SafeRead),
                Gate::Allow
            );
            for class in [
                ToolClass::CredentialRead,
                ToolClass::MutateOrExec,
                ToolClass::ExternalOrUnknown,
            ] {
                assert_eq!(
                    gate(channel, ToolsSetting::Ask, class),
                    Gate::RequireApproval
                );
                assert_eq!(gate(channel, ToolsSetting::Auto, class), Gate::Allow);
                assert_eq!(gate(channel, ToolsSetting::Off, class), Gate::Refuse);
            }
        }
        assert_eq!(tool_gate(0, 1, 1), 0);
        assert_eq!(tool_gate(4, 2, 1), 0);
        assert_eq!(tool_gate(1, 0, 1), 0);
        assert_eq!(tool_gate(1, 1, 5), 0);
    }

    #[test]
    fn acp_replies_fail_closed_unless_explicitly_selected_allow() {
        assert_eq!(
            classify_acp_reply(true, Some("allow-once")),
            AcpVerdict::AllowOnce
        );
        assert_eq!(
            classify_acp_reply(true, Some("allow-session")),
            AcpVerdict::AllowSession
        );
        assert_eq!(
            classify_acp_reply(true, Some("reject-once")),
            AcpVerdict::Deny
        );
        assert_eq!(
            classify_acp_reply(true, Some("allow-always")),
            AcpVerdict::Deny
        );
        assert_eq!(
            classify_acp_reply(false, Some("allow-once")),
            AcpVerdict::Deny
        );
        assert_eq!(classify_acp_reply(true, None), AcpVerdict::Deny);
        assert_eq!(acp_decision(2, 1), 0);
    }

    #[test]
    fn turn_budget_enforces_ceiling_and_ask_check_ins() {
        assert_eq!(next_turn(100, 100, true, 16, 16), TurnStep::Stop);
        assert_eq!(next_turn(16, 100, false, 16, 16), TurnStep::CheckIn);
        assert_eq!(next_turn(16, 100, true, 16, 16), TurnStep::Continue);
        assert_eq!(next_turn(15, 100, false, 15, 16), TurnStep::Continue);
        assert_eq!(turn_action(1, 10, 2, 0, 16), 0);
    }
}
