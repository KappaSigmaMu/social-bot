use crate::models::ReminderSnapshot;

// ReminderSnapshot uses six-second relay-chain block numbers.
const REMINDER_WINDOW_BLOCKS: u64 = 24 * 60 * 60 / 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReminderKind {
    DefenderPoi,
    CandidateExpiry,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ReminderCandidate;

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
