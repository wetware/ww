//! Ordinary user admission binds the proof to a Host and a service.
//! The connection authenticates the peer independently. No connection ID
//! or transport key participates in this signing domain.

use crate::auth_capnp::signer;
use auth::SigningDomain;
use libp2p_core::SignedEnvelope;
use libp2p_identity::{Keypair, PeerId};
use std::cell::Cell;

/// Reserved outside the application vat and stream namespaces.
pub const USER_TERMINAL_PROTOCOL: &str = "/ww/0.2.0/terminal";

/// Use the authenticated Host pin on the client and the local Host identity
/// on the server. Never take either value from the challenge or credential.
pub fn user_terminal_domain(host: &PeerId) -> SigningDomain {
    SigningDomain::new(format!(
        "ww-user-login{USER_TERMINAL_PROTOCOL}/peer/{}",
        hex::encode(host.to_bytes())
    ))
}

/// Supply a fresh signer only after authenticating the pinned Host and
/// opening its user Terminal. Copies share the same single signing operation.
pub fn user_terminal_signer(host: &PeerId, key: Keypair) -> signer::Client {
    capnp_rpc::new_client(UserSigner {
        domain: user_terminal_domain(host),
        key: Cell::new(Some(key)),
    })
}

struct UserSigner {
    domain: SigningDomain,
    key: Cell<Option<Keypair>>,
}

impl signer::Server for UserSigner {
    async fn sign(
        self: capnp::capability::Rc<Self>,
        params: signer::SignParams,
        mut results: signer::SignResults,
    ) -> capnp::Result<()> {
        let key = self
            .key
            .take()
            .ok_or_else(|| capnp::Error::failed("user signer already used".into()))?;
        let p = params.get()?;
        let payload = [p.get_nonce().to_be_bytes(), p.get_epoch_seq().to_be_bytes()].concat();
        let envelope = SignedEnvelope::new(
            &key,
            self.domain.as_str().into(),
            self.domain.payload_type().to_vec(),
            payload,
        )
        .map_err(|e| capnp::Error::failed(e.to_string()))?;
        results.get().set_sig(&envelope.into_protobuf_encoding());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 8032 section 7.1, test 1. The second credential uses the same Host.
    const HOST: &str =
        "002408011220d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    // Independently encoded with Python cryptography Ed25519 and explicit
    // RFC 0002 framing. Protobuf fields 1, 2, 3 and 5 carry the libp2p
    // public key, payload type, payload and signature, respectively.
    const INPUT_0: &str = concat!(
        "7177772d757365722d6c6f67696e2f77772f302e322e302f7465726d696e616c2f706565722f3030",
        "32343038303131323230643735613938303138326231306162376435346266656433633936343037",
        "336130656531373266336461613632333235616630323161363866373037353131617c2f77772d75",
        "7365722d6c6f67696e2f77772f302e322e302f7465726d696e616c2f706565722f30303234303830",
        "31313232306437356139383031383262313061623764353462666564336339363430373361306565",
        "31373266336461613632333235616630323161363866373037353131612f6368616c6c656e676510",
        "0102030405060708000000000000002a",
    );
    const ENVELOPE_0: &str = concat!(
        "0a2408011220d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a127c",
        "2f77772d757365722d6c6f67696e2f77772f302e322e302f7465726d696e616c2f706565722f3030",
        "32343038303131323230643735613938303138326231306162376435346266656433633936343037",
        "336130656531373266336461613632333235616630323161363866373037353131612f6368616c6c",
        "656e67651a100102030405060708000000000000002a2a40bda2065b31f8d626cd388ae7d963e951",
        "3fedef01943f45422dfa39063f413225832776693a280d195beac8e30b502afaf3611482f5177d54",
        "2dc291173bf69504",
    );
    const INPUT_1: &str = concat!(
        "7177772d757365722d6c6f67696e2f77772f302e322e302f7465726d696e616c2f706565722f3030",
        "32343038303131323230643735613938303138326231306162376435346266656433633936343037",
        "336130656531373266336461613632333235616630323161363866373037353131617c2f77772d75",
        "7365722d6c6f67696e2f77772f302e322e302f7465726d696e616c2f706565722f30303234303830",
        "31313232306437356139383031383262313061623764353462666564336339363430373361306565",
        "31373266336461613632333235616630323161363866373037353131612f6368616c6c656e676510",
        "ffffffffffffffff0000000000000000",
    );
    const ENVELOPE_1: &str = concat!(
        "0a2408011220ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c127c",
        "2f77772d757365722d6c6f67696e2f77772f302e322e302f7465726d696e616c2f706565722f3030",
        "32343038303131323230643735613938303138326231306162376435346266656433633936343037",
        "336130656531373266336461613632333235616630323161363866373037353131612f6368616c6c",
        "656e67651a10ffffffffffffffff00000000000000002a40944526ab2ca96bc475047da059613a89",
        "01da8d7d7cc3944258e314ee62abea05f720f3b71a52659d081739b3e612f30324e02a25f972402a",
        "bd0287febcdfe90e",
    );

    #[tokio::test]
    async fn independent_user_login_vectors() -> capnp::Result<()> {
        let host = PeerId::from_bytes(&hex::decode(HOST).unwrap()).unwrap();
        let domain = user_terminal_domain(&host);
        let seed = hex::decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
            .unwrap();
        for (seed, nonce, epoch, input, envelope) in [
            (seed, 0x0102030405060708, 42u64, INPUT_0, ENVELOPE_0),
            (vec![7; 32], u64::MAX, 0, INPUT_1, ENVELOPE_1),
        ] {
            let key = Keypair::ed25519_from_bytes(seed).unwrap();
            let public = key.public();
            let payload = [nonce.to_be_bytes(), epoch.to_be_bytes()].concat();
            assert_eq!(domain.signing_buffer(&payload), hex::decode(input).unwrap());
            let expected = hex::decode(envelope).unwrap();
            let proof = SignedEnvelope::from_protobuf_encoding(&expected).unwrap();
            let (actual, signer) = proof
                .payload_and_signing_key(domain.as_str().into(), domain.payload_type())
                .unwrap();
            assert_eq!(actual, payload);
            assert_eq!(signer, &public);

            let signer = user_terminal_signer(&host, key);
            let copy = signer.clone();
            let mut request = signer.sign_request();
            request.get().set_nonce(nonce);
            request.get().set_epoch_seq(epoch);
            let response = request.send().promise.await?;
            assert_eq!(response.get()?.get_sig()?, expected);
            assert!(copy.sign_request().send().promise.await.is_err());
        }
        Ok(())
    }
}
