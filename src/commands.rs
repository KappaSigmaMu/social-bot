use crate::chain::{ChainData, Society};
use crate::messages::{
    candidates_message, defender_message, head_message, member_info_message,
    round_countdown_message, skeptics_message,
};
use crate::store::LinkOutcome;
use anyhow::Result;
use std::time::{SystemTime, UNIX_EPOCH};

pub async fn handle_command<C>(
    society: &Society<C>,
    prefix: &str,
    sender: &str,
    text: &str,
    server_timestamp_ms: Option<u64>,
) -> Result<Option<String>>
where
    C: ChainData,
{
    let Some(command_text) = text.strip_prefix(prefix) else {
        return Ok(None);
    };
    let mut parts = command_text.split_whitespace();
    let Some(command) = parts.next() else {
        return Ok(None);
    };

    let response = match command {
        "ping" => ping_response(server_timestamp_ms),
        "defender" => defender_message(&society.get_defending().await?),
        "info" => {
            let Some(address) = parts.next() else {
                return Ok(Some(format!("Usage: `{prefix}info <address>`")));
            };
            member_info_message(&society.get_member_info(address).await?, true)
        }
        "candidates" => candidates_message(&society.get_candidates().await?),
        "head" => head_message(society.get_head_display().await?.as_deref()),
        "set_address" => set_address(society, prefix, sender, parts.next(), parts.next()).await?,
        "unset_address" => {
            if society.unset_matrix_handle(sender)? {
                format!("Removed address link for {sender}.")
            } else {
                format!("No address link to remove for {sender}.")
            }
        }
        "me" => match society.get_address_for_matrix_handle(sender)? {
            Some(address) => member_info_message(&society.get_member_info(&address).await?, false),
            None => format!("No address linked yet. Use `{prefix}set_address <address>`."),
        },
        "countdown" => {
            let (relay_block, round_end) = society.get_intake_countdown().await?;
            let round = society.round_count().await?;
            round_countdown_message(round, round_end.saturating_sub(relay_block), round_end)
        }
        "skeptics" | "skeptic" => {
            let defender = society.get_defending().await?;
            let candidate_skeptic = society.get_candidate_skeptic().await?;
            skeptics_message(defender.skeptic.as_deref(), candidate_skeptic.as_deref())
        }
        _ => return Ok(None),
    };
    Ok(Some(response))
}

async fn set_address<C: ChainData>(
    society: &Society<C>,
    prefix: &str,
    sender: &str,
    address: Option<&str>,
    extra: Option<&str>,
) -> Result<String> {
    let (Some(address), None) = (address, extra) else {
        return Ok(format!("Usage: `{prefix}set_address <address>`"));
    };
    let Some(account) = crate::ss58::decode_account_id(address) else {
        return Ok(format!("Could not link `{address}`: invalid SS58 address."));
    };
    let address = crate::ss58::encode_account_id(&account, 2);
    if society.get_founder().await?.as_deref() == Some(address.as_str()) {
        return Ok("This address is reserved and can't be linked.".to_owned());
    }
    Ok(match society.link_address(&address, sender)? {
        LinkOutcome::Linked => format!("Linked `{address}` to {sender}."),
        LinkOutcome::TakenByOther => {
            "This address is already linked to another account. Ping a moderator if this is a mix-up."
                .to_owned()
        }
    })
}

fn ping_response(server_timestamp_ms: Option<u64>) -> String {
    let Some(server_timestamp_ms) = server_timestamp_ms else {
        return "Pong!".to_owned();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default();
    format!("Pong! ({} ms)", now.saturating_sub(server_timestamp_ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::tests::{CANDIDATE, DEFENDER, FakeChain, MEMBER};
    use crate::models::{Candidate, Tally};
    use crate::store::OverrideStore;

    fn society(chain: FakeChain) -> Society<FakeChain> {
        Society::new(chain, OverrideStore::open(":memory:").unwrap())
    }

    async fn run(society: &Society<FakeChain>, sender: &str, text: &str) -> Option<String> {
        handle_command(society, "!", sender, text, None).await.unwrap()
    }

    #[tokio::test]
    async fn set_address_links_refuses_taken_and_reserved_addresses() {
        let mut chain = FakeChain::default();
        chain.members.insert(MEMBER.to_owned());
        chain.founder = Some(DEFENDER.to_owned());
        let society = society(chain);
        let alice = "@alice:matrix.org";
        assert_eq!(
            run(&society, alice, &format!("!set_address {MEMBER}")).await.unwrap(),
            format!("Linked `{MEMBER}` to {alice}.")
        );
        assert!(run(&society, alice, "!me").await.unwrap().contains("· Status: member"));
        assert_eq!(
            run(&society, "@bob:matrix.org", &format!("!set_address {MEMBER}")).await.unwrap(),
            "This address is already linked to another account. Ping a moderator if this is a mix-up."
        );
        assert_eq!(
            run(&society, "@bob:matrix.org", &format!("!set_address {DEFENDER}")).await.unwrap(),
            "This address is reserved and can't be linked."
        );
        run(&society, alice, &format!("!set_address {CANDIDATE}")).await.unwrap();
        assert_eq!(society.get_address_for_matrix_handle(alice).unwrap().as_deref(), Some(CANDIDATE));
        assert!(run(&society, "@bob:matrix.org", &format!("!set_address {MEMBER}")).await.unwrap().starts_with("Linked"));
    }

    #[tokio::test]
    async fn usage_and_failure_replies() {
        let society = society(FakeChain::default());
        let user = "@user:matrix.org";
        assert_eq!(run(&society, user, "!info").await.unwrap(), "Usage: `!info <address>`");
        assert_eq!(run(&society, user, "!set_address").await.unwrap(), "Usage: `!set_address <address>`");
        assert_eq!(run(&society, user, &format!("!set_address {MEMBER} 0xsig")).await.unwrap(), "Usage: `!set_address <address>`");
        assert!(run(&society, user, "!set_address nope").await.unwrap().contains("invalid SS58 address"));
        assert!(run(&society, user, "!unset_address").await.unwrap().contains("No address link to remove"));
        assert_eq!(run(&society, user, "!me").await.unwrap(), "No address linked yet. Use `!set_address <address>`.");
        for ignored in ["hello", "!", "!unknown", "!period"] {
            assert_eq!(run(&society, user, ignored).await, None, "{ignored}");
        }
    }

    #[tokio::test]
    async fn chain_backed_read_commands() {
        let mut chain = FakeChain::default();
        chain.members.insert(MEMBER.to_owned());
        chain.candidates.push(Candidate {
            address_or_handle: CANDIDATE.to_owned(),
            bid_plancks: 3_250_000_000_000,
            tally: Tally { approvals: 9, rejections: 4 },
        });
        chain.defender = Some(DEFENDER.to_owned());
        chain.defender_skeptic = Some(MEMBER.to_owned());
        chain.candidate_skeptic = Some(CANDIDATE.to_owned());
        chain.head = Some(MEMBER.to_owned());
        chain.strikes.insert(MEMBER.to_owned(), 5);
        chain.identities.insert(MEMBER.to_owned(), "@member:matrix.org".to_owned());
        let society = society(chain);
        let user = "@user:matrix.org";

        assert!(handle_command(&society, "!", user, "!ping", Some(0)).await.unwrap().unwrap().starts_with("Pong! ("));
        assert_eq!(
            run(&society, user, "!defender").await.unwrap(),
            format!("**Defender:** `{DEFENDER}`\n· 1 approval · 2 rejections")
        );
        assert_eq!(run(&society, user, "!head").await.unwrap(), format!("**Head:** `{MEMBER} (@member:matrix.org)`"));
        assert!(run(&society, user, &format!("!info {MEMBER}")).await.unwrap().contains("· Strikes: 5"));
        let all = run(&society, user, "!candidates").await.unwrap();
        assert!(all.contains("3.25 KSM · 9 approvals · 4 rejections"));
        assert_eq!(run(&society, user, &format!("!candidates {MEMBER}")).await.unwrap(), all);
        assert!(run(&society, user, "!skeptic").await.unwrap().contains("**Candidate skeptic:**"));
    }

    #[tokio::test]
    async fn countdown_runs_to_the_round_end_in_relay_blocks() {
        let chain = FakeChain {
            block_number: 999_999,
            relay_block_number: 1,
            next_intake_at: Some(1_005),
            round_count: 159,
            ..FakeChain::default()
        };
        let society = society(chain);
        assert_eq!(
            run(&society, "@user:matrix.org", "!countdown").await.unwrap(),
            "ROUND 159 ends in 0 days, 1 hour, 40 minutes and 24 seconds (at block 1,005)"
        );
    }

    #[tokio::test]
    async fn absent_chain_values() {
        let society = society(FakeChain::default());
        let user = "@user:matrix.org";
        assert_eq!(run(&society, user, "!defender").await.unwrap(), "**Defender:** none");
        assert_eq!(run(&society, user, "!head").await.unwrap(), "**Head:** none");
        assert_eq!(run(&society, user, "!candidates").await.unwrap(), "**Candidates**\nNone.");
    }
}
