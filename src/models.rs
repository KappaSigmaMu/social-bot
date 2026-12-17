use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberState {
    Member,
    Candidate,
    SuspendedMember,
    NonMember,
}

impl fmt::Display for MemberState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Member => write!(f, "member"),
            Self::Candidate => write!(f, "candidate"),
            Self::SuspendedMember => write!(f, "suspended member"),
            Self::NonMember => write!(f, "non-member"),
        }
    }
}

/// Kusama relay blocks, which drive Society timing on Asset Hub.
pub const SECONDS_PER_BLOCK: u64 = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tally {
    pub approvals: u64,
    pub rejections: u64,
}

impl Tally {
    pub fn clear_approval(&self) -> bool {
        u128::from(self.approvals) >= (2 * u128::from(self.rejections)).max(1)
    }

    pub fn clear_rejection(&self) -> bool {
        u128::from(self.rejections) >= (2 * u128::from(self.approvals)).max(1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub address_or_handle: String,
    pub bid_plancks: u128,
    pub tally: Tally,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Bid {
    pub address_or_handle: String,
    pub bid_plancks: u128,
}

/// How a candidacy left `Society::Candidates`. The pallet emits no event for
/// any of these, so the bot reads the calls in the blocks where it happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CandidacyOutcome {
    Claimed,
    Bestowed,
    /// Became a member through a call the bot could not identify.
    Inducted,
    Resigned,
    Kicked,
    Dropped,
    /// Removed through a call the bot could not identify.
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SocietyEventKind {
    Bid,
    Unbid,
    Vouch,
    Unvouch,
    AutoUnbid,
    ChallengeResult,
    CandidateVote,
    DefenderVote,
    CandidacyEnded,
    RoundStarted,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SocietyEventId {
    pub block_hash: [u8; 32],
    pub event_index: u32,
    pub kind: SocietyEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocietyEvent {
    Bid {
        id: SocietyEventId,
        block_number: u64,
        address: String,
        bid_plancks: u128,
    },
    Unbid {
        id: SocietyEventId,
        block_number: u64,
        address: String,
    },
    Vouch {
        id: SocietyEventId,
        block_number: u64,
        address: String,
        voucher: String,
        bid_plancks: u128,
    },
    Unvouch {
        id: SocietyEventId,
        block_number: u64,
        address: String,
    },
    AutoUnbid {
        id: SocietyEventId,
        block_number: u64,
        address: String,
    },
    ChallengeResult {
        id: SocietyEventId,
        block_number: u64,
        defender: String,
        tally: Tally,
    },
    CandidateVote {
        id: SocietyEventId,
        block_number: u64,
        voter: String,
        candidate: String,
        approve: bool,
    },
    DefenderVote {
        id: SocietyEventId,
        block_number: u64,
        voter: String,
        defender: Option<String>,
        approve: bool,
    },
    CandidacyEnded {
        id: SocietyEventId,
        block_number: u64,
        address: String,
        outcome: CandidacyOutcome,
    },
    /// `RoundCount` changed: a new round thread opens.
    RoundStarted {
        id: SocietyEventId,
        round: u64,
    },
}

impl SocietyEvent {
    pub fn id(&self) -> &SocietyEventId {
        match self {
            Self::Bid { id, .. }
            | Self::Unbid { id, .. }
            | Self::Vouch { id, .. }
            | Self::Unvouch { id, .. }
            | Self::AutoUnbid { id, .. }
            | Self::ChallengeResult { id, .. }
            | Self::CandidateVote { id, .. }
            | Self::DefenderVote { id, .. }
            | Self::CandidacyEnded { id, .. }
            | Self::RoundStarted { id, .. } => id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundCandidate {
    pub address: String,
    /// The intake round the candidate joined in.
    pub round: u64,
    pub bid_plancks: u128,
    pub tally: Tally,
    /// First relay block when anyone can `drop_candidate` this clearly rejected candidacy.
    pub drop_deadline: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundDefender {
    pub address: String,
    pub skeptic: String,
    pub skeptic_voted: bool,
    pub tally: Tally,
}

/// Society state at one block. Block numbers are Kusama relay blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundSnapshot {
    pub block_number: u64,
    /// `RoundCount`: the number shown as ROUND n.
    pub round: u64,
    pub next_intake: u64,
    pub next_challenge: u64,
    /// The current round's candidates cannot claim yet (the pallet's voting span).
    pub claims_locked: bool,
    pub head: Option<String>,
    pub candidate_skeptic: Option<String>,
    pub candidates: Vec<RoundCandidate>,
    pub defender: Option<RoundDefender>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Defender {
    pub address_or_handle: Option<String>,
    pub skeptic: Option<String>,
    pub tally: Tally,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberInfo {
    pub address: String,
    pub state: MemberState,
    pub element_handle: Option<String>,
    pub strikes: u64,
    pub is_founder: bool,
    pub is_defender: bool,
}
