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

pub fn vouch_message(block: u64, candidate: &str, voucher: &str, bid_plancks: u128) -> String {
    format!(
        "**Vouched bid** (block {block})\n· Candidate: `{candidate}` — {} KSM\n· Voucher: `{voucher}`\n",
        format_ksm(bid_plancks)
    )
}

pub fn unvouch_message(block: u64, candidate: &str) -> String {
    format!("**Withdrawn vouch** (block {block})\n· `{candidate}`: the voucher withdrew this bid.\n")
}

pub fn auto_unbid_message(block: u64, candidate: &str) -> String {
    format!("**Automatically removed bid** (block {block})\n· `{candidate}`: the bid queue exceeded its limit.\n")
}

pub fn vote_summary_message(summary: &crate::models::VoteSummary, defender: bool) -> String {
    let tally = &summary.tally;
    let status = if !summary.active {
        "closed; remaining vote records may have been cleaned, so this is not a final result"
    } else if defender {
        if tally.approvals > tally.rejections {
            "passing"
        } else {
            "failing (ties, including 0–0, fail)"
        }
    } else if tally.clear_approval() {
        "clearly approved"
    } else if tally.clear_rejection() {
        "clearly rejected"
    } else {
        "undecided"
    };
    let label = if summary.active { "Finalized end-of-block tally" } else { "Remaining stored tally" };
    format!(
        "· {label}: {} approve / {} reject weighted points; {} distinct voters.\n\
         · Status: {status}. Vote weight is (rank + 1)²; weighted points are not a voter quorum.\n",
        tally.approvals, tally.rejections, summary.voters
    )
}

pub fn challenge_result_message(
    block: u64,
    defender: &str,
    summary: &crate::models::VoteSummary,
    suspended: bool,
) -> String {
    let outcome = if summary.tally.approvals > summary.tally.rejections {
        "passed"
    } else if suspended {
        "failed and was suspended"
    } else {
        "failed; no suspension recorded (the Head and Founder are exempt)"
    };
    format!(
        "**Challenge result** (rotation block {block})\n· `{defender}` {outcome}.\n\
         · Final tally: {} approve / {} reject weighted points; {} distinct voters.\n",
        summary.tally.approvals, summary.tally.rejections, summary.voters
    )
}

pub fn weekly_reminder_message(kind: &crate::reminders::ReminderKind, account: &str) -> String {
    use crate::reminders::ReminderKind;
    match kind {
        ReminderKind::ClaimOpen => format!(
            "**Claim open**\n`{account}`: voting has ended and your candidacy is clearly approved. \
             You can call `claim_membership`. There is no claim deadline; unclaimed approvals \
             will be reminded in the next round thread."
        ),
        ReminderKind::DefenderSelfVote => format!(
            "**Defender self-vote reminder — day 6**\n`{account}`: no self-vote is recorded for \
             this challenge. Cast your defender vote before rotation. A tie, including 0–0, \
             fails the challenge and can suspend your membership."
        ),
        ReminderKind::CandidateSkeptic => format!(
            "**Candidate skeptic reminder — day 4**\n`{account}`: a candidate vote is missing or \
             against a clear outcome. Review your votes before voting ends; either can earn a strike."
        ),
        ReminderKind::DefenderSkeptic => format!(
            "**Defender skeptic reminder — day 6**\n`{account}`: your defender vote is missing or \
             against the current majority. Review it before rotation; either can earn a strike."
        ),
        ReminderKind::DefenderPoi => defender_poi_reminder_message(account),
        ReminderKind::CandidateExpiry => candidate_expiry_reminder_message(account),
    }
}

pub fn challenge_thread_message(cycle: u64, prefix: &str) -> String {
    format!(
        "**Society challenge rotation {cycle}**\n\
         Updates for this challenge round belong in this thread until the next rotation.\n\
         This thread contains automatic bids, withdrawn bids, candidate and defender votes, \
         inductions, candidate removals, period updates, proof of ink (PoI) reminders, and candidate deadline reminders.\n\
         Defenders and candidates: post an image or video of your ink in this thread from your linked Matrix account.\n\
         For an account without a known Matrix handle, reply to its media with `{prefix}poi <address>`.\n\
         The bot records media posts; it does not judge the ink or verify manually attributed media ownership."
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

pub fn induction_message(block: u64, account: &str) -> String {
    format!("**Inducted** (observed at finalized block {block})\n· `{account}` joined the Society.\n")
}

pub fn candidate_removed_message(block: u64, account: &str) -> String {
    format!(
        "**Candidate removed without membership** (observed at finalized block {block})\n\
         · `{account}` is no longer a candidate or member. This can follow resignation, kicking, or dropping a rejected candidacy.\n"
    )
}

pub fn defender_poi_reminder_message(account: &str) -> String {
    format!(
        "**PoI reminder**\n\
         `{account}`: your challenge deadline is within approximately 24 hours. \
         Post an image or video of your proof of ink in this thread from your linked Matrix account. \
         For an account without a known handle, reply to the media with the PoI command in the root."
    )
}

pub fn candidate_poi_reminder_message(account: &str) -> String {
    format!("**Candidate PoI reminder**\n`{account}`: post an image or video of your proof of ink in this thread before claiming membership. Approval votes alone do not count as PoI.")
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
    fn challenge_root_explains_scope_and_prefixed_media_attribution() {
        let message = challenge_thread_message(7, "/society ");
        assert!(message.contains("challenge rotation 7"));
        assert!(message.contains("candidate and defender votes"));
        assert!(message.contains("candidate deadline reminders"));
        assert!(message.contains("`/society poi <address>`"));
        assert!(message.contains("linked Matrix account"));
        assert!(message.contains("image or video"));
        assert!(message.contains("does not judge the ink or verify manually attributed media ownership"));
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
        assert!(message.contains("proof of ink"));
        assert!(message.contains("image or video"));
        assert!(message.contains("PoI command in the root"));
        assert!(!message.contains("self-report"));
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

#[cfg(test)]
mod weekly_tests {
    use super::*;
    use crate::models::{Tally, VoteSummary};
    use crate::reminders::ReminderKind;

    #[test]
    fn bid_updates_explain_vouch_and_withdrawal_reasons() {
        let vouch = vouch_message(42, "candidate", "voucher", 1_500_000_000_000);
        assert!(vouch.contains("Candidate: `candidate` — 1.5 KSM"));
        assert!(vouch.contains("Voucher: `voucher`"));
        assert!(unvouch_message(42, "candidate").contains("voucher withdrew this bid"));
        assert!(auto_unbid_message(42, "candidate").contains("bid queue exceeded its limit"));
    }

    #[test]
    fn vote_status_uses_weighted_thresholds_without_claiming_quorum() {
        for (approvals, rejections, status) in [
            (0, 0, "undecided"), (7, 4, "undecided"),
            (8, 4, "clearly approved"), (4, 8, "clearly rejected"),
        ] {
            let summary = VoteSummary { tally: Tally { approvals, rejections }, voters: 3, active: true };
            let message = vote_summary_message(&summary, false);
            assert!(message.contains(&format!("Status: {status}")));
            assert!(message.contains("3 distinct voters"));
            assert!(message.contains("not a voter quorum"));
            assert!(message.contains(&format!("{approvals} approve / {rejections} reject weighted")));
        }
        for (approvals, rejections, status) in [(0, 0, "failing"), (4, 4, "failing"), (5, 4, "passing")] {
            let summary = VoteSummary { tally: Tally { approvals, rejections }, voters: 2, active: true };
            assert!(vote_summary_message(&summary, true).contains(&format!("Status: {status}")));
        }
    }

    #[test]
    fn challenge_result_reports_zero_vote_failure_and_actual_suspension() {
        let mut summary = VoteSummary { tally: Tally { approvals: 0, rejections: 0 }, voters: 0, active: true };
        let message = challenge_result_message(42, "defender", &summary, true);
        assert!(message.contains("rotation block 42"));
        assert!(message.contains("`defender` failed and was suspended"));
        assert!(message.contains("0 distinct voters"));
        assert!(challenge_result_message(42, "defender", &summary, false).contains("no suspension recorded"));
        summary.tally.approvals = 1;
        summary.voters = 1;
        assert!(challenge_result_message(42, "defender", &summary, false).contains("`defender` passed"));
    }

    #[test]
    fn ended_votes_never_report_cleaned_records_as_a_final_result() {
        let summary = VoteSummary {
            tally: Tally { approvals: 0, rejections: 0 }, voters: 0, active: false,
        };
        for defender in [false, true] {
            let message = vote_summary_message(&summary, defender);
            assert!(message.contains("Remaining stored tally"));
            assert!(message.contains("Status: closed"));
            assert!(message.contains("not a final result"));
            assert!(!message.contains("Status: failing"));
            assert!(!message.contains("Status: undecided"));
        }
    }

    #[test]
    fn reminders_explain_actions_and_claim_has_no_deadline() {
        let claim = weekly_reminder_message(&ReminderKind::ClaimOpen, "candidate");
        assert!(claim.contains("`candidate`"));
        assert!(claim.contains("`claim_membership`"));
        assert!(claim.contains("no claim deadline"));
        let defender = weekly_reminder_message(&ReminderKind::DefenderSelfVote, "defender");
        assert!(defender.contains("0–0"));
        assert!(defender.contains("suspend your membership"));
        for kind in [ReminderKind::CandidateSkeptic, ReminderKind::DefenderSkeptic] {
            let message = weekly_reminder_message(&kind, "skeptic");
            assert!(message.contains("`skeptic`"));
            assert!(message.contains("strike"));
        }
    }
}
