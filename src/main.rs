//! memory-mcp: an MCP server for self-learning prompt memory.
//!
//! Required environment variables:
//!   MEMORY_USER_ID            partition key value, identifies the memory owner
//!
//! Backend selection (default: dynamo):
//!   MEMORY_BACKEND=dynamo|duckdb
//!
//! Dynamo backend env:
//!   AWS_REGION                e.g. us-west-2
//!   AWS_ACCESS_KEY_ID         standard AWS creds
//!   AWS_SECRET_ACCESS_KEY
//!   AWS_SESSION_TOKEN         (optional, for STS / assumed roles)
//!   MEMORY_TABLE_NAME         DynamoDB table name (default: memory_entries)
//!
//! DuckDB backend env:
//!   MEMORY_DUCKDB_PATH        file path (default: ~/.local/share/memory-mcp/memory.duckdb)
//!
//! Display:
//!   MEMORY_DISPLAY_TZ         IANA zone for date rendering, e.g. "America/Los_Angeles".
//!                             Defaults to UTC. Storage is always UTC.
//!
//! Transport: stdio (the standard MCP transport for local hosts like Claude Desktop).

use anyhow::{anyhow, Context, Result};
use aws_config::BehaviorVersion;
use chrono_tz::Tz;
use memory_mcp::{
    backend::{duckdb::DuckdbBackend, dynamo::DynamoBackend, MemoryBackend},
    server::MemoryServer,
};
use rmcp::{transport::stdio, ServiceExt};
use std::path::PathBuf;
use std::sync::Arc;
use tracing_subscriber::{fmt, EnvFilter};

#[tokio::main]
async fn main() -> Result<()> {
    fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let user_id = std::env::var("MEMORY_USER_ID")
        .context("MEMORY_USER_ID env var is required (e.g. an email or stable user id)")?;

    let backend_kind = std::env::var("MEMORY_BACKEND").unwrap_or_else(|_| "dynamo".into());

    let store: Arc<dyn MemoryBackend> = match backend_kind.as_str() {
        "dynamo" => {
            let table =
                std::env::var("MEMORY_TABLE_NAME").unwrap_or_else(|_| "memory_entries".into());
            let aws_cfg = aws_config::defaults(BehaviorVersion::latest()).load().await;
            let ddb = aws_sdk_dynamodb::Client::new(&aws_cfg);
            tracing::info!(backend = "dynamo", table = %table, user_id = %user_id, "starting memory-mcp");
            Arc::new(DynamoBackend::new(ddb, table, user_id))
        }
        "duckdb" => {
            let path = std::env::var("MEMORY_DUCKDB_PATH")
                .map(PathBuf::from)
                .unwrap_or_else(|_| default_duckdb_path());
            tracing::info!(backend = "duckdb", path = %path.display(), user_id = %user_id, "starting memory-mcp");
            Arc::new(DuckdbBackend::open(path, user_id)?)
        }
        other => {
            return Err(anyhow!(
                "unknown MEMORY_BACKEND={other}; expected `dynamo` or `duckdb`"
            ))
        }
    };

    let display_tz: Tz = match std::env::var("MEMORY_DISPLAY_TZ") {
        Ok(s) => s
            .parse()
            .map_err(|e| anyhow!("MEMORY_DISPLAY_TZ={s} is not a valid IANA zone: {e}"))?,
        Err(_) => Tz::UTC,
    };
    tracing::info!(display_tz = %display_tz, "wire-format date column rendered in this zone");

    let server = MemoryServer::new(store, display_tz);

    let service = server
        .serve(stdio())
        .await
        .context("failed to start MCP service")?;

    service
        .waiting()
        .await
        .context("MCP service exited with error")?;

    Ok(())
}

fn default_duckdb_path() -> PathBuf {
    // ~/.local/share/memory-mcp/memory.duckdb on Linux/macOS;
    // falls back to ./memory.duckdb if HOME isn't set.
    if let Some(home) = dirs_home() {
        home.join(".local/share/memory-mcp/memory.duckdb")
    } else {
        PathBuf::from("memory.duckdb")
    }
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}
