use crate::models::{Bid, Candidate, CandidatePeriod, CandidatePeriodKind, Defender, MemberInfo};
use std::time::Duration;

const KSM_DIVISOR: u128 = 1_000_000_000_000;

pub fn format_address_with_handle(address: &str, handle: Option<&str>) -> String {
    match handle {
        Some(handle) if handle != address => format!("{address} ({handle})"),
        _ => address.to_owned(),
    }
}

pub fn candidates_message(candidates: &[Candidate]) -> String {
    let mut message = String::from("**Candidates**\n");
    match candidates {
        [] => message.push_str("None."),
        candidates => {
            for candidate in candidates {
                message.push_str(&candidate_line(candidate));
            }
        }
    }
    message
}

pub fn period_message(
    candidate_period: &CandidatePeriod,
    defender_info: &Defender,
    candidates: &[Candidate],
    head: Option<&str>,
    candidate_skeptic: Option<&str>,
    new_period: bool,
) -> String {
    let mut message = String::new();
    if new_period {
        message.push_str(match candidate_period.kind {
            CandidatePeriodKind::Voting => "**New voting period started**\n\n",
            CandidatePeriodKind::Claim => "**New claim period started**\n\n",
        });
    }

    match candidate_period.kind {
        CandidatePeriodKind::Voting => {
            message.push_str(&format!(
                "**Voting**\nCandidates submit ink proofs. Members vote on candidates.\n{} blocks remaining ({}).\n\n",
                candidate_period.voting_blocks_left,
                format_duration(candidate_period.voting_time_left()),
            ));
            message.push_str(&candidates_message(candidates));
            message.push('\n');
            message.push_str(&head_message(head));
        }
        CandidatePeriodKind::Claim => {
            message.push_str(&format!(
                "**Claim period**\nCandidates with a clear majority may claim membership.\n{} blocks remaining ({}).\n\n",
                candidate_period.claim_blocks_left,
                format_duration(candidate_period.claim_time_left()),
            ));
        }
    }

    message.push_str(&format!(
        "\n**Candidate skeptic:** {}\n\n",
        format_account(candidate_skeptic)
    ));

    if candidate_period.kind == CandidatePeriodKind::Voting && new_period {
        message.push_str("**New challenge period started**\n\n");
    }

    message.push_str(&format!(
        "**Challenge**\n{} blocks until end ({}).\n\n",
        candidate_period.challenge_blocks_left(),
        format_duration(candidate_period.challenge_time_left()),
    ));

    message.push_str(&defender_message(defender_info, !new_period));
    message.push_str(&format!(
        "\n**Defender skeptic:** {}",
        format_account(defender_info.skeptic.as_deref())
    ));
    message
}

pub fn defender_message(defender: &Defender, include_tally: bool) -> String {
    let mut message = format!(
        "**Defender:** {}",
        format_account(defender.address_or_handle.as_deref())
    );
    if include_tally {
        message.push_str(&format!(
            "\n· {} approvals · {} rejections",
            defender.tally.approvals, defender.tally.rejections
        ));
    }
    message
}

pub fn head_message(head: Option<&str>) -> String {
    format!("**Head:** {}", format_account(head))
}

pub fn member_info_message(info: &MemberInfo, include_handle: bool) -> String {
    let address = if include_handle {
        format_address_with_handle(&info.address, info.element_handle.as_deref())
    } else {
        info.address.clone()
    };
    let mut lines = vec![
        "**Member**".to_owned(),
        format!("· Address: `{address}`"),
        format!("· Status: {}", info.state),
        format!("· Strikes: {}", info.strikes),
    ];

    if let Some(roles) = format_roles(info.is_founder, info.is_defender) {
        lines.push(format!("· Roles: {roles}"));
    }

    lines.join("\n")
}

pub fn intake_countdown_message(blocks_remaining: u64, next_intake_at: u64) -> String {
    if blocks_remaining == 0 {
        return format!("Next intake is due now (at block {next_intake_at})");
    }

    let duration = Duration::from_secs(blocks_remaining * CandidatePeriod::SECONDS_PER_BLOCK);
    format!(
        "Next intake in {} (at block {next_intake_at})",
        format_readable_countdown(duration)
    )
}

pub fn format_readable_countdown(duration: Duration) -> String {
    let total = duration.as_secs();
    let days = total / 86_400;
    let hours = total % 86_400 / 3_600;
    let minutes = total % 3_600 / 60;
    let seconds = total % 60;

    format!(
        "{}, {}, {} and {}",
        format_countdown_component(days, "day"),
        format_countdown_component(hours, "hour"),
        format_countdown_component(minutes, "minute"),
        format_countdown_component(seconds, "second"),
    )
}

fn format_countdown_component(value: u64, singular: &str) -> String {
    if value == 1 {
        format!("1 {singular}")
    } else {
        format!("{value} {singular}s")
    }
}

pub fn skeptics_message(defender_skeptic: Option<&str>, candidate_skeptic: Option<&str>) -> String {
    format!(
        "**Defender skeptic:** {}\n**Candidate skeptic:** {}",
        format_account(defender_skeptic),
        format_account(candidate_skeptic),
    )
}

pub fn candidate_not_found_message(address: &str) -> String {
    format!("No candidate matching `{address}`.")
}

pub fn new_bid_message(block_number: u64, bid: &Bid) -> String {
    format!(
        "**New bid** (block {block_number})\n· `{}` — {} KSM\n",
        bid.address_or_handle,
        format_ksm(bid.bid_plancks)
    )
}

pub fn unbid_message(block_number: u64, address_or_handle: &str) -> String {
    format!("**Withdrawn bid** (block {block_number})\n· `{address_or_handle}`\n")
}

pub fn challenge_thread_message(cycle: u64, prefix: &str) -> String {
    format!(
        "**Society challenge rotation {cycle}**\n\
         Updates for this challenge round belong in this thread until the next rotation.\n\
         This thread contains automatic bids, withdrawn bids, candidate and defender votes, \
         period updates, proof-of-individuality (PoI) reminders, and candidate deadline reminders.\n\
         Current defender: after completing PoI, send `{prefix}poi` in this rotation's thread \
         from your linked Matrix account to self-report completion for the current challenge cycle.\n\
         This stops your PoI reminder for that cycle; the bot does not verify PoI or wallet ownership."
    )
}

pub fn candidate_vote_message(block: u64, voter: &str, candidate: &str, approve: bool) -> String {
    let direction = if approve { "Approve" } else { "Reject" };
    format!(
        "**Candidate vote** (block {block})\n\
         · Voter: `{voter}`\n· Candidate: `{candidate}`\n· Vote: {direction}\n"
    )
}

pub fn defender_vote_message(
    block: u64,
    voter: &str,
    defender: Option<&str>,
    approve: bool,
) -> String {
    let direction = if approve { "Approve" } else { "Reject" };
    match defender {
        Some(defender) => format!(
            "**Defender vote** (block {block})\n\
             · Voter: `{voter}`\n· Defender: `{defender}`\n· Vote: {direction}\n"
        ),
        None => format!(
            "**Defender vote** (block {block})\n\
             · Voter: `{voter}`\n· Defender: unknown at this block\n· Vote: {direction}\n"
        ),
    }
}

pub fn defender_poi_reminder_message(account: &str) -> String {
    format!(
        "**PoI reminder**\n\
         `{account}`: your challenge deadline is within approximately 24 hours. \
         Complete your proof of individuality before the challenge ends. \
         If already complete, self-report it in this thread using the command in the rotation root. \
         The bot does not verify PoI."
    )
}

pub fn candidate_expiry_reminder_message(account: &str) -> String {
    format!(
        "**Candidate removal reminder**\n\
         `{account}`: your candidacy may become eligible for removal within approximately 24 hours \
         because of its rejection tally. \
         Review your candidacy status and voting outcome; \
         you are not currently eligible to claim membership."
    )
}

fn candidate_line(candidate: &Candidate) -> String {
    format!(
        "· `{}` — {} KSM · {} approvals · {} rejections\n",
        candidate.address_or_handle,
        format_ksm(candidate.bid_plancks),
        candidate.tally.approvals,
        candidate.tally.rejections,
    )
}

fn format_account(account: Option<&str>) -> String {
    match account {
        Some(account) => format!("`{account}`"),
        None => "none".to_owned(),
    }
}

fn format_roles(is_founder: bool, is_defender: bool) -> Option<String> {
    let mut roles = Vec::new();
    if is_founder {
        roles.push("founder");
    }
    if is_defender {
        roles.push("defender");
    }
    if roles.is_empty() {
        None
    } else {
        Some(roles.join(", "))
    }
}

fn format_ksm(plancks: u128) -> String {
    let whole = plancks / KSM_DIVISOR;
    let fraction = plancks % KSM_DIVISOR;
    if fraction == 0 {
        whole.to_string()
    } else {
        let fraction = format!("{fraction:012}");
        format!("{whole}.{}", fraction.trim_end_matches('0'))
    }
}

fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let days = seconds / 86_400;
    let hours = seconds % 86_400 / 3_600;
    let minutes = seconds % 3_600 / 60;
    let seconds = seconds % 60;
    format!("{days}d {hours}h {minutes}m {seconds}s")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{MemberState, Tally};

    #[test]
    fn challenge_root_explains_scope_and_prefixed_self_report() {
        let message = challenge_thread_message(7, "/society ");
        assert!(message.contains("challenge rotation 7"));
        assert!(message.contains("candidate and defender votes"));
        assert!(message.contains("candidate deadline reminders"));
        assert!(message.contains("`/society poi`"));
        assert!(message.contains("this rotation's thread"));
        assert!(message.contains("linked Matrix account"));
        assert!(message.contains("current challenge cycle"));
        assert!(message.contains("self-report"));
        assert!(message.contains("does not verify PoI or wallet ownership"));
        assert!(!message.contains("!poi"));
    }

    #[test]
    fn vote_messages_preserve_direction_and_participants() {
        for approve in [false, true] {
            let direction = if approve { "Approve" } else { "Reject" };
            let candidate = candidate_vote_message(123, "voter-a", "candidate-b", approve);
            let defender = defender_vote_message(123, "voter-a", Some("defender-b"), approve);
            for message in [&candidate, &defender] {
                assert!(message.contains("(block 123)"));
                assert!(message.contains("Voter: `voter-a`"));
                assert!(message.contains(&format!("Vote: {direction}")));
            }
            assert!(candidate.contains("Candidate: `candidate-b`"));
            assert!(defender.contains("Defender: `defender-b`"));
        }
    }

    #[test]
    fn missing_historical_defender_is_not_attributed() {
        let message = defender_vote_message(123, "voter-a", None, false);
        assert!(message.contains("Defender: unknown at this block"));
        assert!(message.contains("Vote: Reject"));
    }

    #[test]
    fn candidate_reminder_warns_of_removal_without_claim_urgency() {
        let risk = candidate_expiry_reminder_message("candidate-b");
        assert!(risk.contains("`candidate-b`"));
        assert!(risk.contains("may become eligible for removal"));
        assert!(risk.contains("Review your candidacy status"));
        assert!(risk.contains("not currently eligible"));
        assert!(!risk.contains("will be rejected"));
        assert!(!risk.contains("submit your claim"));
        assert!(!risk.contains("candidacy expires"));
    }

    #[test]
    fn poi_reminder_explains_action_without_claiming_verification() {
        let message = defender_poi_reminder_message("@defender:example.org");
        assert!(message.contains("`@defender:example.org`"));
        assert!(message.contains("Complete your proof of individuality"));
        assert!(message.contains("self-report"));
        assert!(message.contains("command in the rotation root"));
        assert!(message.contains("does not verify PoI"));
    }

    #[test]
    fn renders_no_candidates() {
        assert_eq!(candidates_message(&[]), "**Candidates**\nNone.");
    }

    #[test]
    fn renders_candidate_bid_in_ksm() {
        let message = candidates_message(&[Candidate {
            address_or_handle: "@candidate:matrix.org".to_owned(),
            bid_plancks: 1_500_000_000_000,
            tally: Tally {
                approvals: 3,
                rejections: 1,
            },
        }]);

        assert!(message.contains("· `@candidate:matrix.org` — 1.5 KSM"));
        assert!(message.contains("3 approvals · 1 rejections"));
    }

    #[test]
    fn renders_new_bid_message() {
        let message = new_bid_message(
            123,
            &Bid {
                address_or_handle: "candidate-a".to_owned(),
                bid_plancks: 1_500_000_000_000,
            },
        );

        assert_eq!(
            message,
            "**New bid** (block 123)\n· `candidate-a` — 1.5 KSM\n"
        );
    }

    #[test]
    fn renders_unbid_message() {
        assert_eq!(
            unbid_message(123, "candidate-a"),
            "**Withdrawn bid** (block 123)\n· `candidate-a`\n"
        );
    }

    #[test]
    fn renders_multiple_candidates_with_header() {
        let candidates = vec![
            Candidate {
                address_or_handle: "candidate-a".to_owned(),
                bid_plancks: 1_000_000_000_000,
                tally: Tally {
                    approvals: 1,
                    rejections: 0,
                },
            },
            Candidate {
                address_or_handle: "candidate-b".to_owned(),
                bid_plancks: 2_000_000_000_000,
                tally: Tally {
                    approvals: 2,
                    rejections: 1,
                },
            },
        ];

        let message = candidates_message(&candidates);
        assert!(message.starts_with("**Candidates**\n"));
        assert!(message.contains("· `candidate-a`"));
        assert!(message.contains("· `candidate-b`"));
    }

    #[test]
    fn renders_voting_period_with_new_period_text() {
        let period = CandidatePeriod::from_block(1);
        let defender = Defender {
            address_or_handle: Some("@defender:matrix.org".to_owned()),
            skeptic: Some("@skeptic:matrix.org".to_owned()),
            tally: Tally {
                approvals: 10,
                rejections: 3,
            },
        };
        let message = period_message(
            &period,
            &defender,
            &[],
            Some("@head:matrix.org"),
            Some("@candidate-skeptic:matrix.org"),
            true,
        );

        assert!(message.contains("**New voting period started**"));
        assert!(message.contains("**New challenge period started**"));
        assert!(message.contains("**Head:** `@head:matrix.org`"));
        assert!(!message.contains("approvals"));
    }

    #[test]
    fn renders_claim_period_and_defender_tally() {
        let period = CandidatePeriod::from_block(CandidatePeriod::VOTE_PERIOD_BLOCKS + 10);
        let defender = Defender {
            address_or_handle: None,
            skeptic: None,
            tally: Tally {
                approvals: 8,
                rejections: 6,
            },
        };
        let message = period_message(&period, &defender, &[], None, None, false);

        assert!(message.contains("**Claim period**"));
        assert!(message.contains("**Defender:** none"));
        assert!(message.contains("8 approvals · 6 rejections"));
        assert!(message.contains("**Candidate skeptic:** none"));
    }

    #[test]
    fn claim_digest_does_not_announce_voting_or_challenge_rotation() {
        let period = CandidatePeriod::from_block(CandidatePeriod::VOTE_PERIOD_BLOCKS);
        let defender = Defender {
            address_or_handle: None,
            skeptic: None,
            tally: Tally { approvals: 0, rejections: 0 },
        };
        let message = period_message(&period, &defender, &[], None, None, true);
        assert!(message.starts_with("**New claim period started**"));
        assert!(!message.contains("New voting period"));
        assert!(!message.contains("New challenge period"));
    }

    #[test]
    fn renders_readable_countdown() {
        assert_eq!(
            format_readable_countdown(Duration::from_secs(90_061)),
            "1 day, 1 hour, 1 minute and 1 second"
        );
        assert_eq!(
            format_readable_countdown(Duration::from_secs(0)),
            "0 days, 0 hours, 0 minutes and 0 seconds"
        );
    }

    #[test]
    fn renders_intake_countdown_message() {
        assert_eq!(
            intake_countdown_message(0, 1_234_567),
            "Next intake is due now (at block 1234567)"
        );
        assert_eq!(
            intake_countdown_message(10, 1_234_567),
            "Next intake in 0 days, 0 hours, 1 minute and 0 seconds (at block 1234567)"
        );
    }

    #[test]
    fn format_address_with_handle_shows_handle_in_parentheses() {
        assert_eq!(
            format_address_with_handle("addr", Some("@user:matrix.org")),
            "addr (@user:matrix.org)"
        );
        assert_eq!(format_address_with_handle("addr", None), "addr");
        assert_eq!(format_address_with_handle("addr", Some("addr")), "addr");
    }

    #[test]
    fn renders_member_info_and_roles() {
        let message = member_info_message(
            &MemberInfo {
                address: "addr".to_owned(),
                state: MemberState::Member,
                element_handle: Some("@member:matrix.org".to_owned()),
                strikes: 2,
                is_founder: true,
                is_defender: false,
            },
            true,
        );

        assert!(message.contains("**Member**"));
        assert!(message.contains("· Address: `addr (@member:matrix.org)`"));
        assert!(message.contains("· Status: member"));
        assert!(message.contains("· Roles: founder"));
    }

    #[test]
    fn omits_handle_for_me() {
        let message = member_info_message(
            &MemberInfo {
                address: "addr".to_owned(),
                state: MemberState::Member,
                element_handle: Some("@member:matrix.org".to_owned()),
                strikes: 0,
                is_founder: false,
                is_defender: false,
            },
            false,
        );

        assert!(message.contains("· Address: `addr`"));
        assert!(!message.contains("@member:matrix.org"));
    }

    #[test]
    fn omits_roles_when_none() {
        let message = member_info_message(
            &MemberInfo {
                address: "addr".to_owned(),
                state: MemberState::Member,
                element_handle: None,
                strikes: 0,
                is_founder: false,
                is_defender: false,
            },
            true,
        );

        assert!(message.contains("· Status: member"));
        assert!(!message.contains("Roles"));
    }
}
