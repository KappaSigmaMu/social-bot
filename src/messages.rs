use crate::models::{
    Bid, CandidacyOutcome, Candidate, Defender, MemberInfo, SECONDS_PER_BLOCK, Tally,
};
use std::time::Duration;

const KSM_DIVISOR: u128 = 1_000_000_000_000;

pub fn format_address_with_handle(address: &str, handle: Option<&str>) -> String {
    match handle {
        Some(handle) if handle != address => format!("{address} ({handle})"),
        _ => address.to_owned(),
    }
}

pub fn candidates_message(candidates: &[Candidate]) -> String {
    let mut message = String::from("**Candidates**");
    if candidates.is_empty() {
        message.push_str("\nNone.");
    }
    for candidate in candidates {
        message.push_str(&format!(
            "\n· `{}` — {} KSM · {}",
            candidate.address_or_handle,
            format_ksm(candidate.bid_plancks),
            tally_dots(&candidate.tally),
        ));
    }
    message
}

pub fn defender_message(defender: &Defender) -> String {
    match &defender.address_or_handle {
        Some(address) => format!("**Defender:** `{address}`\n· {}", tally_dots(&defender.tally)),
        None => "**Defender:** none".to_owned(),
    }
}

pub fn head_message(head: Option<&str>) -> String {
    format!("**Head:** {}", format_account(head))
}

pub fn skeptics_message(defender_skeptic: Option<&str>, candidate_skeptic: Option<&str>) -> String {
    format!(
        "**Defender skeptic:** {}\n**Candidate skeptic:** {}",
        format_account(defender_skeptic),
        format_account(candidate_skeptic),
    )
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

pub fn round_countdown_message(round: u64, blocks_remaining: u64, round_end: u64) -> String {
    let end = format_block(round_end);
    if blocks_remaining == 0 {
        return format!("ROUND {round} ends now (at block {end})");
    }
    let duration = Duration::from_secs(blocks_remaining * SECONDS_PER_BLOCK);
    format!(
        "ROUND {round} ends in {} (at block {end})",
        format_readable_countdown(duration)
    )
}

pub fn format_readable_countdown(duration: Duration) -> String {
    let total = duration.as_secs();
    format!(
        "{}, {}, {} and {}",
        plural(total / 86_400, "day"),
        plural(total % 86_400 / 3_600, "hour"),
        plural(total % 3_600 / 60, "minute"),
        plural(total % 60, "second"),
    )
}

/// The round thread's root, edited in place as the round changes.
pub struct RoundHeader<'a> {
    pub round: u64,
    pub candidates: &'a [Candidate],
    pub head: Option<&'a str>,
    pub candidate_skeptic: Option<&'a str>,
    pub defender: &'a Defender,
    pub round_end: u64,
    pub blocks_left: u64,
}

pub fn round_header_message(header: &RoundHeader<'_>) -> String {
    format!(
        "**ROUND {}**\nEnds at block {} (in {}).\n\n{}\n\n{}\n**Candidate skeptic:** {}\n\n\
         {}\n**Defender skeptic:** {}\n\n\
         This message will be edited with updates for the current round. \
         Events for this round will be added to this thread.",
        header.round,
        format_block(header.round_end),
        format_short_duration(header.blocks_left),
        candidates_message(header.candidates),
        head_message(header.head),
        format_account(header.candidate_skeptic),
        defender_message(header.defender),
        format_account(header.defender.skeptic.as_deref()),
    )
}

pub fn round_header_footer(block: u64) -> String {
    format!("\n\n(Last updated at block {}).", format_block(block))
}

pub fn claim_open_message(round: u64, accounts: &[String]) -> String {
    let mut message = format!(
        "**ROUND {round} candidates can now claim membership**\n\
         These candidates have a clear approval and can call `claim_membership` now. \
         Votes can still change a tally before you claim."
    );
    for account in accounts {
        message.push_str(&format!("\n· `{account}`"));
    }
    message
}

pub fn new_bid_message(block_number: u64, bid: &Bid) -> String {
    format!(
        "**New bid** (block {block_number})\n· `{}` — {} KSM",
        bid.address_or_handle,
        format_ksm(bid.bid_plancks)
    )
}

pub fn unbid_message(block_number: u64, address_or_handle: &str) -> String {
    format!("**Withdrawn bid** (block {block_number})\n· `{address_or_handle}`")
}

pub fn vouch_message(block: u64, candidate: &str, voucher: &str, bid_plancks: u128) -> String {
    format!(
        "**Vouched bid** (block {block})\n· Candidate: `{candidate}` — {} KSM\n· Voucher: `{voucher}`",
        format_ksm(bid_plancks)
    )
}

pub fn unvouch_message(block: u64, candidate: &str) -> String {
    format!("**Withdrawn vouch** (block {block})\n· `{candidate}`: the voucher withdrew this bid.")
}

pub fn auto_unbid_message(block: u64, candidate: &str) -> String {
    format!("**Automatically removed bid** (block {block})\n· `{candidate}`: the bid queue exceeded its limit.")
}

pub fn candidate_vote_message(
    block: u64,
    voter: &str,
    candidate: &str,
    approve: bool,
    tally: &Tally,
) -> String {
    format!(
        "**Candidate vote** (block {block})\n· Voter: `{voter}`\n· Candidate: `{candidate}`\n\
         · Vote: {}\n· Current tally: {}",
        vote_direction(approve),
        tally_slash(tally),
    )
}

pub fn defender_vote_message(
    block: u64,
    voter: &str,
    defender: Option<&str>,
    approve: bool,
    tally: &Tally,
) -> String {
    let defender = defender
        .map(|defender| format!("\n· Defender: `{defender}`"))
        .unwrap_or_default();
    format!(
        "**Defender vote** (block {block})\n· Voter: `{voter}`{defender}\n· Vote: {}\n· Current tally: {}",
        vote_direction(approve),
        tally_slash(tally),
    )
}

pub fn challenge_result_message(block: u64, defender: &str, tally: &Tally) -> String {
    format!(
        "**Challenge result** (block {block})\n· Defender: `{defender}`\n· Tally: {}",
        tally_slash(tally)
    )
}

pub fn candidacy_ended_message(block: u64, account: &str, outcome: CandidacyOutcome) -> String {
    let label = match outcome {
        CandidacyOutcome::Claimed => "Claimed membership",
        CandidacyOutcome::Bestowed => "Membership bestowed by the Founder",
        CandidacyOutcome::Inducted => "Inducted",
        CandidacyOutcome::Resigned => "Resigned candidacy",
        CandidacyOutcome::Kicked => "Kicked",
        CandidacyOutcome::Dropped => "Dropped after rejection",
        CandidacyOutcome::Removed => "Candidate removed",
    };
    format!("**{label}** (block {block})\n· `{account}`")
}

pub fn defender_reminder_message(account: &str) -> String {
    format!(
        "**Defender reminder**\n`{account}`: your challenge ends in about 3 days. \
         Post a photo or video of your proof of ink in the Society room."
    )
}

pub fn defender_skeptic_reminder_message(account: &str) -> String {
    format!(
        "**Defender skeptic reminder**\n`{account}`: the challenge ends in about 3 days and you \
         haven't voted on the defender. Not voting, or voting against the majority, earns a strike \
         and makes you the next defender."
    )
}

pub fn candidate_removal_reminder_message(account: &str) -> String {
    format!(
        "**Candidate removal reminder**\n`{account}`: your candidacy is clearly rejected. \
         In about 3 days anyone can drop it."
    )
}

pub fn poi_recorded_message(address: &str) -> String {
    format!("`{address}`: Proof of ink media recorded for this address")
}

fn vote_direction(approve: bool) -> &'static str {
    if approve { "Approve" } else { "Reject" }
}

fn tally_dots(tally: &Tally) -> String {
    format!(
        "{} · {}",
        plural(tally.approvals, "approval"),
        plural(tally.rejections, "rejection")
    )
}

fn tally_slash(tally: &Tally) -> String {
    format!(
        "{} / {}",
        plural(tally.approvals, "approval"),
        plural(tally.rejections, "rejection")
    )
}

fn plural(value: u64, singular: &str) -> String {
    if value == 1 {
        format!("1 {singular}")
    } else {
        format!("{value} {singular}s")
    }
}

fn format_account(account: Option<&str>) -> String {
    match account {
        Some(account) => format!("`{account}`"),
        None => "none".to_owned(),
    }
}

fn format_roles(is_founder: bool, is_defender: bool) -> Option<String> {
    let roles: Vec<&str> = [(is_founder, "founder"), (is_defender, "defender")]
        .into_iter()
        .filter_map(|(has, role)| has.then_some(role))
        .collect();
    (!roles.is_empty()).then(|| roles.join(", "))
}

pub fn format_block(block: u64) -> String {
    let digits = block.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Whole days and hours, rounded down: "6d 3h".
fn format_short_duration(blocks: u64) -> String {
    let seconds = blocks * SECONDS_PER_BLOCK;
    format!("{}d {}h", seconds / 86_400, seconds % 86_400 / 3_600)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::MemberState;

    fn tally(approvals: u64, rejections: u64) -> Tally {
        Tally { approvals, rejections }
    }

    #[test]
    fn tallies_use_singular_for_one() {
        let candidate = candidate_vote_message(1, "v", "c", true, &tally(1, 1));
        assert!(candidate.ends_with("· Current tally: 1 approval / 1 rejection"));
        let defender = defender_message(&Defender {
            address_or_handle: Some("d".into()),
            skeptic: None,
            tally: tally(1, 2),
        });
        assert_eq!(defender, "**Defender:** `d`\n· 1 approval · 2 rejections");
    }

    #[test]
    fn vote_messages_keep_direction_participants_and_tally() {
        for approve in [false, true] {
            let direction = if approve { "Approve" } else { "Reject" };
            let candidate = candidate_vote_message(123, "voter-a", "candidate-b", approve, &tally(18, 4));
            assert_eq!(
                candidate,
                format!(
                    "**Candidate vote** (block 123)\n· Voter: `voter-a`\n· Candidate: `candidate-b`\n\
                     · Vote: {direction}\n· Current tally: 18 approvals / 4 rejections"
                )
            );
            let defender = defender_vote_message(123, "voter-a", Some("defender-b"), approve, &tally(0, 0));
            assert!(defender.contains("· Defender: `defender-b`\n"));
            assert!(defender.contains(&format!("· Vote: {direction}")));
        }
        let unknown = defender_vote_message(123, "voter-a", None, false, &tally(0, 1));
        assert!(!unknown.contains("Defender:"));
    }

    #[test]
    fn round_header_orders_the_info_block() {
        let candidates = [Candidate {
            address_or_handle: "cand (@c:x)".into(),
            bid_plancks: 120 * KSM_DIVISOR,
            tally: tally(18, 4),
        }];
        let defender = Defender {
            address_or_handle: Some("def".into()),
            skeptic: Some("dskep".into()),
            tally: tally(1, 0),
        };
        let message = round_header_message(&RoundHeader {
            round: 159,
            candidates: &candidates,
            head: Some("head"),
            candidate_skeptic: Some("cskep"),
            defender: &defender,
            round_end: 36_590_400,
            blocks_left: 88_200,
        });
        assert_eq!(
            message,
            "**ROUND 159**\nEnds at block 36,590,400 (in 6d 3h).\n\n\
             **Candidates**\n· `cand (@c:x)` — 120 KSM · 18 approvals · 4 rejections\n\n\
             **Head:** `head`\n**Candidate skeptic:** `cskep`\n\n\
             **Defender:** `def`\n· 1 approval · 0 rejections\n**Defender skeptic:** `dskep`\n\n\
             This message will be edited with updates for the current round. \
             Events for this round will be added to this thread."
        );
        assert!(!message.to_lowercase().contains("challenge round"));
    }

    #[test]
    fn countdown_uses_the_round_label() {
        assert_eq!(round_countdown_message(159, 0, 36_590_400), "ROUND 159 ends now (at block 36,590,400)");
        assert_eq!(
            round_countdown_message(159, 10, 1_000),
            "ROUND 159 ends in 0 days, 0 hours, 1 minute and 0 seconds (at block 1,000)"
        );
    }

    #[test]
    fn block_separators_group_thousands() {
        assert_eq!(format_block(0), "0");
        assert_eq!(format_block(999), "999");
        assert_eq!(format_block(1_000), "1,000");
        assert_eq!(format_block(36_590_400), "36,590,400");
        assert_eq!(format_block(u64::MAX), "18,446,744,073,709,551,615");
    }

    #[test]
    fn candidacy_outcomes_have_distinct_labels() {
        let outcomes = [
            CandidacyOutcome::Claimed,
            CandidacyOutcome::Bestowed,
            CandidacyOutcome::Inducted,
            CandidacyOutcome::Resigned,
            CandidacyOutcome::Kicked,
            CandidacyOutcome::Dropped,
            CandidacyOutcome::Removed,
        ];
        let labels: std::collections::HashSet<_> = outcomes
            .iter()
            .map(|outcome| candidacy_ended_message(7, "acct", *outcome))
            .collect();
        assert_eq!(labels.len(), outcomes.len());
        assert_eq!(candidacy_ended_message(7, "acct", CandidacyOutcome::Kicked), "**Kicked** (block 7)\n· `acct`");
    }

    #[test]
    fn renders_candidates_in_ksm_or_none() {
        assert_eq!(candidates_message(&[]), "**Candidates**\nNone.");
        let message = candidates_message(&[Candidate {
            address_or_handle: "@candidate:matrix.org".to_owned(),
            bid_plancks: 1_500_000_000_000,
            tally: tally(3, 1),
        }]);
        assert_eq!(message, "**Candidates**\n· `@candidate:matrix.org` — 1.5 KSM · 3 approvals · 1 rejection");
    }

    #[test]
    fn member_info_lists_roles_only_when_present() {
        let info = MemberInfo {
            address: "addr".into(),
            state: MemberState::Member,
            element_handle: Some("@m:x".into()),
            strikes: 1,
            is_founder: true,
            is_defender: true,
        };
        assert_eq!(
            member_info_message(&info, true),
            "**Member**\n· Address: `addr (@m:x)`\n· Status: member\n· Strikes: 1\n· Roles: founder, defender"
        );
        let plain = MemberInfo { is_founder: false, is_defender: false, ..info };
        assert!(!member_info_message(&plain, false).contains("Roles"));
    }
}
