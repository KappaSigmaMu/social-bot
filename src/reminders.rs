use crate::models::{ReminderSnapshot, WeeklySnapshot};

// ReminderSnapshot uses six-second relay-chain block numbers.
const REMINDER_WINDOW_BLOCKS: u64 = 24 * 60 * 60 / 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReminderKind {
    DefenderPoi,
    CandidateExpiry,
    ClaimOpen,
    DefenderSelfVote,
    CandidateSkeptic,
    DefenderSkeptic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reminder {
    pub key: String,
    pub address: String,
    pub kind: ReminderKind,
}

pub fn due_reminders(snapshot: &ReminderSnapshot, confirmed_defender: bool) -> Vec<Reminder> {
    let mut reminders = Vec::new();
    let due = |deadline: u64| {
        deadline > snapshot.block_number
            && deadline - snapshot.block_number <= REMINDER_WINDOW_BLOCKS
    };

    if !confirmed_defender && due(snapshot.defender_deadline_block) {
        if let Some(address) = &snapshot.defender {
            reminders.push(Reminder {
                key: format!("poi:{}:{address}", snapshot.cycle),
                address: address.clone(),
                kind: ReminderKind::DefenderPoi,
            });
        }
    }

    for candidate in &snapshot.candidates {
        if due(candidate.deadline_block) {
            reminders.push(Reminder {
                key: format!(
                    "candidate-expiry:{}:{}:{}",
                    snapshot.cycle, candidate.deadline_block, candidate.address
                ),
                address: candidate.address.clone(),
                kind: ReminderKind::CandidateExpiry,
            });
        }
    }

    reminders
}

pub fn due_weekly_reminders(snapshot: &WeeklySnapshot) -> Vec<Reminder> {
    let mut reminders = Vec::new();
    let rotation = snapshot.next_challenge.saturating_sub(snapshot.challenge_period);
    let on_day = |day: u64| {
        let offset = (u128::from(snapshot.challenge_period) * u128::from(day) / 7) as u64;
        snapshot.block_number.saturating_sub(rotation) >= offset
            && snapshot.block_number >= rotation
            && snapshot.block_number < snapshot.next_challenge
    };
    for candidate in &snapshot.candidates {
        if candidate.tally.clear_approval()
            && (candidate.round < snapshot.round || !snapshot.voting)
        {
            reminders.push(Reminder {
                key: format!("claim-open:{}:{}:{}", snapshot.cycle, candidate.round, candidate.address),
                address: candidate.address.clone(),
                kind: ReminderKind::ClaimOpen,
            });
        }
    }
    if on_day(4) && snapshot.voting
        && snapshot.candidates.iter().any(|candidate| {
            candidate.round == snapshot.round && !candidate.skeptic_struck
                && match candidate.skeptic_vote {
                    None => true,
                    Some(true) => candidate.tally.clear_rejection(),
                    Some(false) => candidate.tally.clear_approval(),
                }
        })
        && let Some(skeptic) = &snapshot.candidate_skeptic
    {
        reminders.push(Reminder {
            key: format!("candidate-skeptic:{}:{}:{skeptic}", snapshot.cycle, snapshot.round),
            address: skeptic.clone(),
            kind: ReminderKind::CandidateSkeptic,
        });
    }
    if on_day(6) && let Some(defender) = &snapshot.defender {
        if !defender.self_voted {
            reminders.push(Reminder {
                key: format!("defender-self-vote:{}:{}", snapshot.cycle, defender.address),
                address: defender.address.clone(),
                kind: ReminderKind::DefenderSelfVote,
            });
        }
        let skeptic_at_risk = match defender.skeptic_vote {
            None => true,
            Some(true) => defender.tally.rejections > defender.tally.approvals,
            Some(false) => defender.tally.approvals > defender.tally.rejections,
        };
        if skeptic_at_risk {
            reminders.push(Reminder {
                key: format!("defender-skeptic:{}:{}", snapshot.cycle, defender.skeptic),
                address: defender.skeptic.clone(),
                kind: ReminderKind::DefenderSkeptic,
            });
        }
    }
    reminders
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::models::ReminderCandidate;

    pub fn weekly_snapshot(block_number: u64) -> WeeklySnapshot {
        use crate::models::{Tally, WeeklyCandidate, WeeklyDefender};
        WeeklySnapshot {
            block_number,
            cycle: 7,
            round: 11,
            challenge_period: 700,
            next_challenge: 1_700,
            voting: true,
            candidate_skeptic: Some("candidate-skeptic".into()),
            candidates: vec![WeeklyCandidate {
                address: "candidate".into(),
                round: 11,
                tally: Tally { approvals: 9, rejections: 4 },
                skeptic_vote: None,
                skeptic_struck: false,
            }],
            defender: Some(WeeklyDefender {
                address: "defender".into(),
                skeptic: "defender-skeptic".into(),
                self_voted: false,
                skeptic_vote: None,
                tally: Tally { approvals: 0, rejections: 0 },
            }),
        }
    }

    #[test]
    fn skeptic_and_self_vote_days_follow_challenge_blocks() {
        for (block, expected) in [
            (1_399, vec![]),
            (1_400, vec![ReminderKind::CandidateSkeptic]),
            (1_599, vec![ReminderKind::CandidateSkeptic]),
            (1_600, vec![ReminderKind::CandidateSkeptic, ReminderKind::DefenderSelfVote, ReminderKind::DefenderSkeptic]),
            (1_699, vec![ReminderKind::CandidateSkeptic, ReminderKind::DefenderSelfVote, ReminderKind::DefenderSkeptic]),
            (1_700, vec![]),
        ] {
            let kinds: Vec<_> = due_weekly_reminders(&weekly_snapshot(block))
                .into_iter().map(|reminder| reminder.kind).collect();
            assert_eq!(kinds, expected, "block {block}");
        }
        let mut snapshot = weekly_snapshot(1_400);
        snapshot.challenge_period = 1_400;
        snapshot.next_challenge = 2_400;
        assert!(due_weekly_reminders(&snapshot).is_empty());
        snapshot.block_number = 1_800;
        assert_eq!(due_weekly_reminders(&snapshot)[0].kind, ReminderKind::CandidateSkeptic);
    }

    #[test]
    fn claim_opens_only_after_voting_for_clear_approvals_and_rolls_over() {
        let mut snapshot = weekly_snapshot(1_399);
        assert!(due_weekly_reminders(&snapshot).is_empty());
        snapshot.voting = false;
        let first = due_weekly_reminders(&snapshot);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].kind, ReminderKind::ClaimOpen);
        snapshot.block_number += 1;
        assert_eq!(first, due_weekly_reminders(&snapshot));
        snapshot.cycle += 1;
        snapshot.round += 1;
        snapshot.voting = true;
        let next = due_weekly_reminders(&snapshot);
        assert_eq!(next.len(), 1);
        assert_ne!(first[0].key, next[0].key);
        for (approvals, rejections) in [(0, 0), (1, 1), (7, 4), (0, 1)] {
            snapshot.candidates[0].tally = crate::models::Tally { approvals, rejections };
            assert!(due_weekly_reminders(&snapshot).is_empty());
        }
        snapshot.candidates[0].tally = crate::models::Tally { approvals: 8, rejections: 4 };
        assert_eq!(due_weekly_reminders(&snapshot)[0].kind, ReminderKind::ClaimOpen);
    }

    #[test]
    fn votes_suppress_reminders_unless_skeptic_is_against_outcome() {
        let mut snapshot = weekly_snapshot(1_600);
        snapshot.candidates[0].skeptic_vote = Some(true);
        let defender = snapshot.defender.as_mut().unwrap();
        defender.self_voted = true;
        defender.skeptic_vote = Some(false);
        assert!(due_weekly_reminders(&snapshot).is_empty());
        snapshot.candidates[0].skeptic_vote = Some(false);
        snapshot.defender.as_mut().unwrap().tally.approvals = 1;
        let reminders = due_weekly_reminders(&snapshot);
        assert_eq!(reminders.len(), 2);
        assert_eq!(reminders[0].kind, ReminderKind::CandidateSkeptic);
        assert_eq!(reminders[1].kind, ReminderKind::DefenderSkeptic);
        snapshot.candidates[0].skeptic_struck = true;
        assert_eq!(due_weekly_reminders(&snapshot).len(), 1);
        snapshot.defender = None;
        assert!(due_weekly_reminders(&snapshot).is_empty());
    }

    #[test]
    fn no_candidate_skeptic_warning_after_voting_or_without_current_candidates() {
        let mut snapshot = weekly_snapshot(1_400);
        snapshot.voting = false;
        assert!(due_weekly_reminders(&snapshot).iter().all(|r| r.kind != ReminderKind::CandidateSkeptic));
        snapshot.voting = true;
        snapshot.candidates.clear();
        assert!(due_weekly_reminders(&snapshot).is_empty());
    }

    fn snapshot(current: u64, deadline: u64) -> ReminderSnapshot {
        ReminderSnapshot {
            block_number: current,
            cycle: 7,
            period_cycle: 11,
            defender: Some("defender-a".to_owned()),
            defender_deadline_block: deadline,
            candidates: vec![ReminderCandidate {
                address: "candidate-a".to_owned(),
                deadline_block: deadline,
            }],
        }
    }

    #[test]
    fn final_day_includes_exact_boundary_and_last_block() {
        for remaining in [REMINDER_WINDOW_BLOCKS, 1] {
            let reminders = due_reminders(&snapshot(20_000, 20_000 + remaining), false);
            assert_eq!(reminders.len(), 2);
            assert_eq!(reminders[0].kind, ReminderKind::DefenderPoi);
            assert_eq!(reminders[1].kind, ReminderKind::CandidateExpiry);
        }
    }

    #[test]
    fn skips_not_yet_due_and_expired_deadlines() {
        for deadline in [20_000 + REMINDER_WINDOW_BLOCKS + 1, 20_000, 19_999, 0] {
            assert!(due_reminders(&snapshot(20_000, deadline), false).is_empty());
        }
    }

    #[test]
    fn deadline_arithmetic_does_not_overflow() {
        let reminders = due_reminders(&snapshot(u64::MAX - 1, u64::MAX), false);
        assert_eq!(reminders.len(), 2);
        assert!(due_reminders(&snapshot(u64::MAX, u64::MAX), false).is_empty());
        assert!(due_reminders(&snapshot(0, u64::MAX), false).is_empty());
    }

    #[test]
    fn confirmed_poi_suppresses_only_defender() {
        let reminders = due_reminders(&snapshot(20_000, 20_001), true);
        assert_eq!(reminders.len(), 1);
        assert_eq!(reminders[0].address, "candidate-a");
        assert_eq!(reminders[0].kind, ReminderKind::CandidateExpiry);
    }

    #[test]
    fn absent_accounts_do_not_receive_reminders() {
        let mut snapshot = snapshot(20_000, 20_001);
        snapshot.defender = None;
        snapshot.candidates.clear();
        assert!(due_reminders(&snapshot, false).is_empty());
    }

    #[test]
    fn expired_candidates_are_excluded_individually() {
        let mut snapshot = snapshot(20_000, 20_001);
        snapshot.candidates.push(ReminderCandidate {
            address: "expired-candidate".to_owned(),
            deadline_block: 19_999,
        });
        snapshot.candidates.push(ReminderCandidate {
            address: "due-candidate".to_owned(),
            deadline_block: 20_002,
        });
        let reminders = due_reminders(&snapshot, true);
        assert_eq!(reminders.len(), 2);
        assert_eq!(reminders[0].address, "candidate-a");
        assert_eq!(reminders[1].address, "due-candidate");
        assert_eq!(reminders[1].kind, ReminderKind::CandidateExpiry);
    }

    #[test]
    fn keys_track_cycle_account_and_candidacy_not_poll_block() {
        let mut snapshot = snapshot(20_000, 20_010);
        let first = due_reminders(&snapshot, false);
        assert_ne!(first[0].key, first[1].key);
        snapshot.block_number += 1;
        let next_poll = due_reminders(&snapshot, false);
        assert_eq!(first[0].key, next_poll[0].key);
        assert_eq!(first[1].key, next_poll[1].key);

        snapshot.candidates[0].deadline_block += 1;
        let next_candidacy = due_reminders(&snapshot, false);
        assert_ne!(first[1].key, next_candidacy[1].key);

        snapshot.cycle += 1;
        let next_cycle = due_reminders(&snapshot, false);
        assert_ne!(next_candidacy[0].key, next_cycle[0].key);
        assert_ne!(next_candidacy[1].key, next_cycle[1].key);

        snapshot.defender = Some("defender-b".to_owned());
        snapshot.candidates[0].address = "candidate-b".to_owned();
        let next_accounts = due_reminders(&snapshot, false);
        assert_ne!(next_cycle[0].key, next_accounts[0].key);
        assert_ne!(next_cycle[1].key, next_accounts[1].key);
    }
}
