//! Runs the test server by hand, for trying Oxihaul without the internet.

use clap::Parser;
use oxihaul_test_server::{Behaviour, TestServer};

/// Serves one made-up file and misbehaves as asked.
#[derive(Parser)]
struct Options {
    #[arg(long, default_value_t = 8080)]
    port: u16,
    /// File size in bytes
    #[arg(long, default_value_t = 100 * 1024 * 1024)]
    size: u64,
    /// Bytes per second for each connection
    #[arg(long)]
    speed: Option<u64>,
    /// Refuse range requests
    #[arg(long)]
    no_ranges: bool,
    /// Drop every connection after this many bytes
    #[arg(long)]
    drop_after: Option<u64>,
    /// Answer 429 beyond this many connections
    #[arg(long)]
    max_connections: Option<usize>,
    /// Retry-After value for the 429 answers
    #[arg(long)]
    retry_after: Option<String>,
    /// Claim this size instead of the real one
    #[arg(long)]
    claimed_size: Option<u64>,
    /// Expire the link after this many requests
    #[arg(long)]
    requests: Option<u32>,
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let options = Options::parse();
    let file = Behaviour {
        ranges: !options.no_ranges,
        speed: options.speed,
        drop_after: options.drop_after,
        max_connections: options.max_connections,
        retry_after: options.retry_after,
        claimed_size: options.claimed_size,
        requests_left: options.requests,
        ..Behaviour::new(options.size)
    };
    println!("SHA-256: {}", file.sha256());
    let server = TestServer::start_on(options.port).await?;
    println!("Link:    {}", server.add("/file.bin", file));
    println!("Press Ctrl+C to stop.");
    tokio::signal::ctrl_c().await
}
