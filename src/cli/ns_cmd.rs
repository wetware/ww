use anyhow::{bail, Context, Result};

/// List configured namespaces from ~/.ww/etc/ns/.
#[allow(clippy::unused_async)]
pub(super) async fn ns_list() -> Result<()> {
    let home = dirs::home_dir().context("Cannot determine home directory")?;
    let ns_dir = home.join(".ww/etc/ns");
    let configs = ww::ns::list_configs(&ns_dir)?;
    if configs.is_empty() {
        println!("No namespaces configured.");
        println!("  Add one: ww ns add <name> --ipns <key>");
        return Ok(());
    }
    println!("{:<12} {:<24} {:<24} PATH", "NAME", "IPNS", "BOOTSTRAP");
    println!("{:<12} {:<24} {:<24} ----", "----", "----", "---------");
    for config in &configs {
        let ipns = if config.ipns.is_empty() {
            "-".to_string()
        } else {
            config.ipns.clone()
        };
        let bootstrap = if config.bootstrap.is_empty() {
            "-".to_string()
        } else {
            config.bootstrap.clone()
        };
        let path = config.ipfs_path()?.unwrap_or_else(|| "-".to_string());
        println!("{:<12} {:<24} {:<24} {path}", config.name, ipns, bootstrap);
    }
    Ok(())
}

/// Add or update a namespace config.
#[allow(clippy::unused_async)]
pub(super) async fn ns_add(
    name: String,
    ipns: Option<String>,
    bootstrap: Option<String>,
) -> Result<()> {
    ww::ns::validate_name(&name)?;
    let home = dirs::home_dir().context("Cannot determine home directory")?;
    let ns_dir = home.join(".ww/etc/ns");
    std::fs::create_dir_all(&ns_dir)?;
    let ns_path = ns_dir.join(&name);

    // Read existing config if present, then overlay provided values.
    let mut config = if ns_path.exists() {
        let content = std::fs::read_to_string(&ns_path)?;
        ww::ns::NamespaceConfig::parse(&name, &content)
    } else {
        ww::ns::NamespaceConfig {
            name: name.clone(),
            ipns: String::new(),
            bootstrap: String::new(),
        }
    };

    if let Some(key) = ipns {
        config.ipns = key;
    }
    if let Some(cid) = bootstrap {
        config.bootstrap = cid;
    }

    if config.ipns.is_empty() && config.bootstrap.is_empty() {
        bail!("At least one of --ipns or --bootstrap is required");
    }

    config.validate()?;
    config.write_to(&ns_path)?;
    println!("Namespace '{name}' configured at {}", ns_path.display());
    Ok(())
}

/// Remove a namespace config.
#[allow(clippy::unused_async)]
pub(super) async fn ns_remove(name: String) -> Result<()> {
    ww::ns::validate_name(&name)?;
    let home = dirs::home_dir().context("Cannot determine home directory")?;
    let ns_path = home.join(".ww/etc/ns").join(&name);
    if ns_path.exists() {
        std::fs::remove_file(&ns_path)?;
        println!("Namespace '{name}' removed.");
    } else {
        println!("Namespace '{name}' not found.");
    }
    Ok(())
}

/// Resolve a namespace to its current IPFS CID.
pub(super) async fn ns_resolve(name: String, ipns_routing_url: String) -> Result<()> {
    ww::ns::validate_name(&name)?;
    let home = dirs::home_dir().context("Cannot determine home directory")?;
    let ns_path = home.join(".ww/etc/ns").join(&name);
    if !ns_path.exists() {
        bail!("Namespace '{name}' not configured. Run: ww ns add {name} --ipns <key>");
    }
    let content = std::fs::read_to_string(&ns_path)?;
    let config = ww::ns::NamespaceConfig::parse(&name, &content);
    let client = ww::ipns::PrivilegedHistory::Inspect.configure(
        ww::ipfs::BootClient::one_attempt(
            ww::ipfs::HttpClient::new("http://localhost:5001".into()),
            ww::ipns::ROUTING_REQUEST_TIMEOUT,
        ),
        &ipns_routing_url,
    )?;
    let status = ww::metrics::RuntimeStatus::starting();
    let resolved = ww::ns::resolve_namespaces(&[config], &client, &status).await?;
    let (_, path) = resolved
        .first()
        .context("namespace has no available authenticated root")?;
    if status.is_degraded() {
        eprintln!(
            "Namespace '{name}' used its configured bootstrap after a temporary routing failure"
        );
    }
    println!("{path}");
    Ok(())
}
