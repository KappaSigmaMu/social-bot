#[cfg(test)]
mod tests {
    use crate::models::{MemberState, Tally};

    #[test]
    fn displays_member_states() {
        assert_eq!(MemberState::Member.to_string(), "member");
        assert_eq!(MemberState::Candidate.to_string(), "candidate");
        assert_eq!(MemberState::SuspendedMember.to_string(), "suspended member");
        assert_eq!(MemberState::NonMember.to_string(), "non-member");
    }

    #[test]
    fn clear_outcomes_need_a_two_to_one_margin() {
        let tally = |approvals, rejections| Tally { approvals, rejections };
        assert!(!tally(0, 0).clear_approval() && !tally(0, 0).clear_rejection());
        assert!(tally(2, 1).clear_approval() && !tally(3, 2).clear_approval());
        assert!(tally(0, 1).clear_rejection() && !tally(1, 1).clear_rejection());
    }
}
