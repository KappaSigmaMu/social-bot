use std::fmt;
use std::time::Duration;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidatePeriodKind {
    Voting,
    Claim,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidatePeriod {
    pub kind: CandidatePeriodKind,
    pub voting_blocks_left: u64,
    pub claim_blocks_left: u64,
}

impl CandidatePeriod {
    pub const VOTE_PERIOD_BLOCKS: u64 = 72_000;
    pub const CLAIM_PERIOD_BLOCKS: u64 = 28_800;
    pub const SECONDS_PER_BLOCK: u64 = 6;

    pub fn from_block(block: u64) -> Self {
        let cycle = Self::VOTE_PERIOD_BLOCKS + Self::CLAIM_PERIOD_BLOCKS;
        let position = block % cycle;

        if position < Self::VOTE_PERIOD_BLOCKS {
            Self {
                kind: CandidatePeriodKind::Voting,
                voting_blocks_left: Self::VOTE_PERIOD_BLOCKS - position,
                claim_blocks_left: Self::CLAIM_PERIOD_BLOCKS,
            }
        } else {
            Self {
                kind: CandidatePeriodKind::Claim,
                voting_blocks_left: 0,
                claim_blocks_left: cycle - position,
            }
        }
    }

    pub fn voting_time_left(&self) -> Duration {
        Duration::from_secs(self.voting_blocks_left * Self::SECONDS_PER_BLOCK)
    }

    pub fn claim_time_left(&self) -> Duration {
        Duration::from_secs(self.claim_blocks_left * Self::SECONDS_PER_BLOCK)
    }

    pub fn challenge_blocks_left(&self) -> u64 {
        self.voting_blocks_left + self.claim_blocks_left
    }

    pub fn challenge_time_left(&self) -> Duration {
        Duration::from_secs(self.challenge_blocks_left() * Self::SECONDS_PER_BLOCK)
    }
}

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
pub struct VoteSummary {
    pub tally: Tally,
    pub voters: u64,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeeklyCandidate {
    pub address: String,
    pub round: u64,
    pub tally: Tally,
    pub skeptic_vote: Option<bool>,
    pub skeptic_struck: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeeklyDefender {
    pub address: String,
    pub skeptic: String,
    pub self_voted: bool,
    pub skeptic_vote: Option<bool>,
    pub tally: Tally,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeeklySnapshot {
    pub block_number: u64,
    pub cycle: u64,
    pub round: u64,
    pub challenge_period: u64,
    pub next_challenge: u64,
    pub voting: bool,
    pub candidate_skeptic: Option<String>,
    pub candidates: Vec<WeeklyCandidate>,
    pub defender: Option<WeeklyDefender>,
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
    Inducted,
    CandidateRemoved,
    Challenged,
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
        summary: VoteSummary,
        suspended: bool,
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
    Inducted {
        id: SocietyEventId,
        block_number: u64,
        address: String,
    },
    CandidateRemoved {
        id: SocietyEventId,
        block_number: u64,
        address: String,
    },
    Challenged {
        id: SocietyEventId,
        cycle: u64,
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
            | Self::Inducted { id, .. }
            | Self::CandidateRemoved { id, .. }
            | Self::Challenged { id, .. } => id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderCandidate {
    pub address: String,
    /// First block when a clearly rejected application can be publicly dropped.
    pub deadline_block: u64,
}

/// All block numbers use six-second Kusama relay blocks: System on the relay
/// runtime, RelaychainDataProvider on Asset Hub. No on-chain PoI is inferred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderSnapshot {
    pub block_number: u64,
    /// Society ChallengeRoundCount, independent of the calendar week.
    pub cycle: u64,
    /// Society RoundCount, independent of the challenge round.
    pub period_cycle: u64,
    pub defender: Option<String>,
    pub defender_deadline_block: u64,
    pub candidates: Vec<ReminderCandidate>,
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
