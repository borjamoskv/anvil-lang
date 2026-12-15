use crate::engine::exergy;
use clap::Subcommand;
use colored::Colorize;

#[derive(Subcommand)]
pub enum KeyAction {
    /// Add a new exergy key
    Add {
        /// Secret key (if omitted, generate a random key and show it once)
        #[arg(short, long)]
        key: Option<String>,
        /// Owner identifier (e.g. username)
        #[arg(short, long)]
        owner: String,
        /// Tier (SOVEREIGN, COMMERCIAL, DEVELOPER)
        #[arg(short, long, default_value = "SOVEREIGN")]
        tier: String,
    },
    /// List all exergy keys
    List,
    /// Revoke an exergy key
    Revoke {
        /// Key fingerprint from keys list, or the original secret
        key: String,
    },
}

pub async fn cmd_keys(action: KeyAction) {
    let pool = exergy::connect(None)
        .await
        .expect("Failed to initialize key database");

    match action {
        KeyAction::Add { key, owner, tier } => {
            let generated = key.is_none();
            let key = key.unwrap_or_else(exergy::generate);
            if let Err(e) = exergy::add(&pool, &key, &owner, &tier).await {
                eprintln!("  {} Failed to add key: {}", "✗".bright_red(), e);
                std::process::exit(1);
            }
            println!(
                "  {} Added key: {} (Owner: {}, Tier: {})",
                "✓".bright_green(),
                if generated {
                    key
                } else {
                    exergy::fingerprint(&key)
                },
                owner,
                tier
            );
        }
        KeyAction::List => {
            let rows =
                sqlx::query_as::<_, (Option<String>, String, Option<String>, Option<String>)>(
                    "SELECT key_id, owner_id, tier, status FROM exergy_keys",
                )
                .fetch_all(&pool)
                .await
                .expect("Failed to fetch keys");

            println!(
                "  {:<71} {:<15} {:<15} {:<10}",
                "KEY ID", "OWNER", "TIER", "STATUS"
            );
            println!("  {}", "-".repeat(116));
            for (key_id, owner_id, tier, status) in rows {
                println!(
                    "  {:<71} {:<15} {:<15} {:<10}",
                    key_id
                        .as_deref()
                        .filter(|id| exergy::is_fingerprint(id))
                        .unwrap_or("LEGACY (use original key to revoke)"),
                    owner_id,
                    tier.as_deref().unwrap_or("SOVEREIGN"),
                    status.as_deref().unwrap_or("ACTIVE")
                );
            }
        }
        KeyAction::Revoke { key } => {
            if let Err(e) = exergy::revoke(&pool, &key).await {
                eprintln!("  {} Failed to revoke key: {}", "✗".bright_red(), e);
                std::process::exit(1);
            }
            println!("  {} Revoked key", "✓".bright_green());
        }
    }
}
