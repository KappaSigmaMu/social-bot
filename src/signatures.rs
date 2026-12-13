use crate::ss58::decode_account_id;
use schnorrkel::{PublicKey, Signature};

pub(crate) fn verify(address: &str, message: &str, signature: &str) -> bool {
    let Some(account) = decode_account_id(address) else { return false; };
    let Ok(public) = PublicKey::from_bytes(&account) else { return false; };
    let Ok(bytes) = hex::decode(signature.strip_prefix("0x").unwrap_or(signature)) else { return false; };
    let bytes = match bytes.as_slice() {
        [1, rest @ ..] if rest.len() == 64 => rest,
        bytes if bytes.len() == 64 => bytes,
        _ => return false,
    };
    let Ok(signature) = Signature::from_bytes(bytes) else { return false; };
    let valid = |payload: &[u8]| public.verify_simple(b"substrate", payload, &signature).is_ok();
    valid(message.as_bytes())
        || valid(format!("<Bytes>{message}</Bytes>").as_bytes())
        || valid(format!("<Bytes>0x{}</Bytes>", hex::encode(message)).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ss58::encode_account_id;
    use crate::store::OverrideStore;
    use schnorrkel::{ExpansionMode, MiniSecretKey};

    fn pair(seed: u8) -> schnorrkel::Keypair {
        MiniSecretKey::from_bytes(&[seed; 32]).unwrap().expand_to_keypair(ExpansionMode::Ed25519)
    }

    #[test]
    fn accepts_raw_and_wallet_wrapped_signatures() {
        let key = pair(7);
        let address = encode_account_id(&key.public.to_bytes(), 2);
        for payload in ["challenge".to_owned(), "<Bytes>challenge</Bytes>".to_owned(), format!("<Bytes>0x{}</Bytes>", hex::encode("challenge"))] {
            let signature = key.sign_simple(b"substrate", payload.as_bytes()).to_bytes();
            assert!(verify(&address, "challenge", &hex::encode(signature)));
            assert!(verify(&address, "challenge", &format!("0x01{}", hex::encode(signature))));
            assert!(!verify(&address, "wrong nonce", &hex::encode(signature)));
        }
        assert!(!verify(&address, "challenge", "0x123"));
        assert!(!verify(&address, "challenge", &"00".repeat(64)));
    }

    #[test]
    fn challenges_bind_account_user_nonce_expiry_and_are_single_use() {
        let store = OverrideStore::open(":memory:").unwrap();
        let key = pair(7);
        let other = pair(8);
        let address = encode_account_id(&key.public.to_bytes(), 2);
        let other_address = encode_account_id(&other.public.to_bytes(), 2);
        let user = "@alice:matrix.org";
        let challenge = store.issue_address_challenge(&address, user, 100).unwrap();
        let signature = hex::encode(key.sign_simple(b"substrate", challenge.as_bytes()).to_bytes());
        assert!(!store.verify_address_challenge(&other_address, user, &signature, 101).unwrap());
        assert!(!store.verify_address_challenge(&address, "@mallory:matrix.org", &signature, 101).unwrap());
        let wrong_account = hex::encode(other.sign_simple(b"substrate", challenge.as_bytes()).to_bytes());
        assert!(!store.verify_address_challenge(&address, user, &wrong_account, 101).unwrap());
        let fresh = store.issue_address_challenge(&address, user, 101).unwrap();
        assert!(!store.verify_address_challenge(&address, user, &signature, 102).unwrap());
        let signature = hex::encode(key.sign_simple(b"substrate", fresh.as_bytes()).to_bytes());
        assert!(!store.verify_address_challenge(&address, user, &signature, 701).unwrap());
        assert_eq!(store.address_for_matrix_handle(user).unwrap(), None);
        assert!(store.verify_address_challenge(&address, user, &signature, 102).unwrap());
        assert_eq!(store.address_for_matrix_handle(user).unwrap().as_deref(), Some(address.as_str()));
        assert!(!store.verify_address_challenge(&address, user, &signature, 103).unwrap());
        store.unset_by_matrix_handle(user).unwrap();
        assert!(!store.verify_address_challenge(&address, user, &signature, 104).unwrap());
    }

    #[test]
    fn unsigned_legacy_links_do_not_authorize_accounts() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let connection = rusqlite::Connection::open(file.path()).unwrap();
        connection.execute_batch("CREATE TABLE accounts (address TEXT PRIMARY KEY, matrix_handle TEXT NOT NULL); INSERT INTO accounts VALUES ('address', '@attacker:matrix.org');").unwrap();
        drop(connection);

        let store = OverrideStore::open(file.path()).unwrap();
        assert_eq!(store.matrix_handle_for_address("address").unwrap(), None);
        assert_eq!(store.address_for_matrix_handle("@attacker:matrix.org").unwrap(), None);
        assert_eq!(store.list_overrides().unwrap(), vec![("address".into(), "@attacker:matrix.org".into())]);
    }
    #[test]
    fn signed_links_and_consumed_challenges_survive_restart() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let key = pair(7);
        let address = encode_account_id(&key.public.to_bytes(), 2);
        let user = "@alice:matrix.org";
        let signature = {
            let store = OverrideStore::open(file.path()).unwrap();
            let challenge = store.issue_address_challenge(&address, user, 100).unwrap();
            hex::encode(key.sign_simple(b"substrate", challenge.as_bytes()).to_bytes())
        };
        {
            let store = OverrideStore::open(file.path()).unwrap();
            assert!(store.verify_address_challenge(&address, user, &signature, 101).unwrap());
        }
        let store = OverrideStore::open(file.path()).unwrap();
        assert!(!store.verify_address_challenge(&address, user, &signature, 102).unwrap());
        assert_eq!(store.address_for_matrix_handle(user).unwrap().as_deref(), Some(address.as_str()));
    }
}
