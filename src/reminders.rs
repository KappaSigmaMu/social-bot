use crate::models::RoundSnapshot;

/// Reminders go out 72 hours ahead, in six-second relay blocks.
const REMINDER_WINDOW_BLOCKS: u64 = 72 * 60 * 60 / 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderKind {
    Defender,
    DefenderSkeptic,
    CandidateRemoval,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reminder {
    pub key: String,
    pub address: String,
    pub kind: ReminderKind,
}

pub fn due_reminders(snapshot: &RoundSnapshot) -> Vec<Reminder> {
    let due = |deadline: u64| {
        deadline > snapshot.block_number && deadline - snapshot.block_number <= REMINDER_WINDOW_BLOCKS
    };
    let mut reminders = Vec::new();
    if let Some(defender) = &snapshot.defender
        && due(snapshot.next_challenge)
    {
        reminders.push(Reminder {
            key: format!("defender:{}:{}", snapshot.round, defender.address),
            address: defender.address.clone(),
            kind: ReminderKind::Defender,
        });
        if !defender.skeptic_voted {
            reminders.push(Reminder {
                key: format!("defender-skeptic:{}:{}", snapshot.round, defender.skeptic),
                address: defender.skeptic.clone(),
                kind: ReminderKind::DefenderSkeptic,
            });
        }
    }
    for candidate in &snapshot.candidates {
        if let Some(deadline) = candidate.drop_deadline
            && due(deadline)
        {
            reminders.push(Reminder {
                key: format!("candidate-removal:{deadline}:{}", candidate.address),
                address: candidate.address.clone(),
                kind: ReminderKind::CandidateRemoval,
            });
        }
    }
    reminders
}

/// Candidates who can call `claim_membership` right now, from any round.
pub fn claimable(snapshot: &RoundSnapshot) -> Vec<&str> {
    snapshot
        .candidates
        .iter()
        .filter(|candidate| {
            candidate.tally.clear_approval()
                && !(snapshot.claims_locked && candidate.round == snapshot.round)
        })
        .map(|candidate| candidate.address.as_str())
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::models::{RoundCandidate, RoundDefender, Tally};

    pub(crate) fn snapshot(block_number: u64) -> RoundSnapshot {
        RoundSnapshot {
            block_number,
            round: 159,
            next_intake: 100_800,
            next_challenge: 100_800,
            claims_locked: false,
            head: Some("head".into()),
            candidate_skeptic: Some("candidate-skeptic".into()),
            candidates: vec![
                RoundCandidate {
                    address: "approved".into(),
                    round: 159,
                    bid_plancks: 1,
                    tally: Tally { approvals: 4, rejections: 1 },
                    drop_deadline: None,
                },
                RoundCandidate {
                    address: "rejected".into(),
                    round: 157,
                    bid_plancks: 1,
                    tally: Tally { approvals: 0, rejections: 4 },
                    drop_deadline: Some(201_600),
                },
            ],
            defender: Some(RoundDefender {
                address: "defender".into(),
                skeptic: "defender-skeptic".into(),
                skeptic_voted: false,
                tally: Tally { approvals: 0, rejections: 0 },
            }),
        }
    }

    fn kinds(snapshot: &RoundSnapshot) -> Vec<(ReminderKind, String)> {
        due_reminders(snapshot).into_iter().map(|r| (r.kind, r.address)).collect()
    }

    #[test]
    fn defender_and_skeptic_are_warned_once_inside_the_last_72_hours() {
        let window_start = 100_800 - REMINDER_WINDOW_BLOCKS;
        assert!(kinds(&snapshot(window_start - 1)).is_empty());
        assert_eq!(
            kinds(&snapshot(window_start)),
            vec![
                (ReminderKind::Defender, "defender".to_owned()),
                (ReminderKind::DefenderSkeptic, "defender-skeptic".to_owned()),
            ]
        );
        assert!(kinds(&snapshot(100_800)).is_empty());
        let keys: Vec<_> = (window_start..100_800)
            .step_by(997)
            .flat_map(|block| due_reminders(&snapshot(block)))
            .map(|reminder| reminder.key)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        assert_eq!(keys, ["defender-skeptic:159:defender-skeptic", "defender:159:defender"]);
    }

    #[test]
    fn skeptic_who_voted_is_not_warned_and_no_defender_means_no_warning() {
        let mut voted = snapshot(90_000);
        voted.defender.as_mut().unwrap().skeptic_voted = true;
        assert_eq!(kinds(&voted), vec![(ReminderKind::Defender, "defender".to_owned())]);
        let mut none = snapshot(90_000);
        none.defender = None;
        assert!(kinds(&none).is_empty());
    }

    #[test]
    fn rejected_candidate_is_warned_72_hours_before_it_can_be_dropped() {
        let mut snapshot = snapshot(201_600 - REMINDER_WINDOW_BLOCKS);
        snapshot.defender = None;
        assert_eq!(kinds(&snapshot), vec![(ReminderKind::CandidateRemoval, "rejected".to_owned())]);
        snapshot.block_number -= 1;
        assert!(kinds(&snapshot).is_empty());
    }

    #[test]
    fn claims_lock_only_the_current_rounds_candidates() {
        let mut snapshot = snapshot(1);
        snapshot.candidates.push(RoundCandidate {
            address: "older".into(),
            round: 158,
            bid_plancks: 1,
            tally: Tally { approvals: 2, rejections: 1 },
            drop_deadline: None,
        });
        assert_eq!(claimable(&snapshot), ["approved", "older"]);
        snapshot.claims_locked = true;
        assert_eq!(claimable(&snapshot), ["older"]);
    }
}
