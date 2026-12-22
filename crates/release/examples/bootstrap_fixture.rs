// Local qualification only. No release key or routing service is used.
use libp2p_identity::Keypair;
fn main() -> anyhow::Result<()> {
    let signer = Keypair::ed25519_from_bytes([23u8; 32])?;
    if let Some(root) = std::env::args().nth(1) {
        let raw = rust_ipns::Record::new(
            &signer,
            format!("/ipfs/{root}"),
            chrono::Utc::now() + chrono::Duration::hours(2),
            1,
            std::time::Duration::from_secs(60),
        )?
        .encode()?;
        std::io::Write::write_all(&mut std::io::stdout(), &raw)?;
    } else {
        println!(
            "{}",
            ipfs::ipns::canonical_name(signer.public().to_peer_id())
        );
    }
    Ok(())
}
