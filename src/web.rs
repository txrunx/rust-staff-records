//! Reading other websites.

use reqwest::{Client, ClientBuilder};

pub fn builder() -> ClientBuilder {
    Client::builder()
        .user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")))
        // Every check opens a new connection, or it would miss a server that stopped accepting them.
        .pool_max_idle_per_host(0)
}

/// Can reach any address, including ones inside the network.
pub fn open_client() -> std::result::Result<Client, String> {
    builder().build().map_err(|e| format!("cannot start the HTTP client: {e}"))
}
