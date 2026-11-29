//! Process-wide MCP client pool keyed by server name.
//!
//! Trace: RT-08. Parity: `framework/loader/mcp_connection_manager.py`.
//!
//! `acquire` reuses a live client and increments its refcount; the first
//! caller for a server wins a *transition latch* and connects while the
//! others wait on the latch and then re-check. `release` decrements and
//! disconnects on the last reference. `reconnect` swaps in a fresh client
//! without losing the refcount. Every state change is made under one async
//! mutex, so concurrent workers cannot interleave teardown and connect.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::sync::{Mutex, watch};

use crate::client::{ClientOptions, McpClient};
use crate::config::{McpServerConfig, McpTransport};
use crate::error::McpError;

/// How long a waiter tolerates a stuck transition before forcing it open.
pub const TRANSITION_TIMEOUT: Duration = Duration::from_secs(30);

/// One in-progress connect/disconnect/reconnect latch.
struct Latch {
    tx: watch::Sender<bool>,
}

impl Latch {
    fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { tx }
    }

    fn set(&self) {
        // `send_replace` updates the value even after every receiver was
        // dropped, so a latch set during a fast transition is still observed
        // by a waiter that subscribes afterwards.
        self.tx.send_replace(true);
    }

    /// Subscribe while the pool lock is held so a concurrent `set` cannot be
    /// missed.
    fn receiver(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }
}

#[derive(Default)]
struct PoolState {
    clients: HashMap<String, Arc<McpClient>>,
    refcounts: HashMap<String, usize>,
    configs: HashMap<String, McpServerConfig>,
    transitions: HashMap<String, Arc<Latch>>,
}

/// Shared MCP client pool.
pub struct ConnectionManager {
    state: Mutex<PoolState>,
    options: ClientOptions,
    transition_timeout: Duration,
}

impl Default for ConnectionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionManager {
    /// A pool using default client policy.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(PoolState::default()),
            options: ClientOptions::default(),
            transition_timeout: TRANSITION_TIMEOUT,
        }
    }

    /// A pool with explicit client policy (connect/call timeouts).
    pub fn with_options(options: ClientOptions) -> Self {
        Self {
            state: Mutex::new(PoolState::default()),
            options,
            transition_timeout: TRANSITION_TIMEOUT,
        }
    }

    /// Override how long waiters tolerate a stuck transition.
    pub fn with_transition_timeout(mut self, timeout: Duration) -> Self {
        self.transition_timeout = timeout;
        self
    }

    /// Whether a live pooled connection exists for `server`.
    pub async fn has_connection(&self, server: &str) -> bool {
        let state = self.state.lock().await;
        match state.clients.get(server) {
            Some(client) => client.is_connected_now(),
            None => false,
        }
    }

    /// Current refcount for `server` (test/diagnostics helper).
    pub async fn refcount(&self, server: &str) -> usize {
        let state = self.state.lock().await;
        state.refcounts.get(server).copied().unwrap_or(0)
    }

    /// Get or create a shared connection and increment its refcount.
    pub async fn acquire(&self, config: &McpServerConfig) -> Result<Arc<McpClient>, McpError> {
        let server = config.name.clone();
        loop {
            enum Next {
                Reuse(Arc<McpClient>),
                Wait(watch::Receiver<bool>),
                Connect(Arc<Latch>),
            }
            let next = {
                let mut state = self.state.lock().await;
                let reusable = state
                    .clients
                    .get(&server)
                    .filter(|client| client.is_connected_now())
                    .cloned();
                if let Some(client) = reusable {
                    if !state.transitions.contains_key(&server) {
                        let count = state.refcounts.entry(server.clone()).or_insert(0);
                        *count += 1;
                        state.configs.insert(server.clone(), config.clone());
                        Next::Reuse(client)
                    } else {
                        // A transition is in flight over a still-connected
                        // client: wait for it to settle.
                        let latch = state
                            .transitions
                            .get(&server)
                            .expect("transition present")
                            .clone();
                        Next::Wait(latch.receiver())
                    }
                } else if let Some(latch) = state.transitions.get(&server) {
                    Next::Wait(latch.receiver())
                } else {
                    let latch = Arc::new(Latch::new());
                    state.transitions.insert(server.clone(), latch.clone());
                    state.configs.insert(server.clone(), config.clone());
                    Next::Connect(latch)
                }
            };

            match next {
                Next::Reuse(client) => return Ok(client),
                Next::Wait(mut receiver) => {
                    if !wait_on(&mut receiver, self.transition_timeout).await {
                        let mut state = self.state.lock().await;
                        if let Some(stuck) = state.transitions.get(&server) {
                            let stuck = stuck.clone();
                            state.transitions.remove(&server);
                            stuck.set();
                        }
                    }
                }
                Next::Connect(latch) => {
                    let client = Arc::new(McpClient::new(config.clone(), self.options.clone()));
                    match client.connect().await {
                        Ok(()) => {
                            let mut state = self.state.lock().await;
                            let current = state.transitions.get(&server);
                            if current
                                .map(|current| Arc::ptr_eq(current, &latch))
                                .unwrap_or(false)
                            {
                                state.clients.insert(server.clone(), client.clone());
                                state.refcounts.insert(server.clone(), 1);
                                state.configs.insert(server.clone(), config.clone());
                                state.transitions.remove(&server);
                                latch.set();
                                return Ok(client);
                            }
                            drop(state);
                            // Lost the transition race: discard this client.
                            client.disconnect().await;
                        }
                        Err(error) => {
                            let mut state = self.state.lock().await;
                            let current = state.transitions.get(&server);
                            if current
                                .map(|current| Arc::ptr_eq(current, &latch))
                                .unwrap_or(false)
                            {
                                state.transitions.remove(&server);
                                if !state.clients.contains_key(&server)
                                    && state.refcounts.get(&server).copied().unwrap_or(0) == 0
                                {
                                    state.configs.remove(&server);
                                }
                                latch.set();
                            }
                            return Err(error);
                        }
                    }
                }
            }
        }
    }

    /// Decrement the refcount and disconnect when the last user releases.
    pub async fn release(&self, server: &str) {
        loop {
            enum Next {
                Return,
                Wait(watch::Receiver<bool>),
                Disconnect(Option<Arc<McpClient>>, Arc<Latch>),
            }
            let next = {
                let mut state = self.state.lock().await;
                if let Some(latch) = state.transitions.get(server) {
                    Next::Wait(latch.receiver())
                } else {
                    let refcount = state.refcounts.get(server).copied().unwrap_or(0);
                    if refcount == 0 {
                        Next::Return
                    } else if refcount > 1 {
                        state.refcounts.insert(server.to_string(), refcount - 1);
                        Next::Return
                    } else {
                        let client = state.clients.remove(server);
                        state.refcounts.remove(server);
                        state.configs.remove(server);
                        let latch = Arc::new(Latch::new());
                        state.transitions.insert(server.to_string(), latch.clone());
                        Next::Disconnect(client, latch)
                    }
                }
            };

            match next {
                Next::Return => return,
                Next::Wait(mut receiver) => {
                    if !wait_on(&mut receiver, self.transition_timeout).await {
                        let mut state = self.state.lock().await;
                        if let Some(stuck) = state.transitions.get(server) {
                            let stuck = stuck.clone();
                            state.transitions.remove(server);
                            stuck.set();
                        }
                    }
                }
                Next::Disconnect(client, latch) => {
                    if let Some(client) = client {
                        client.disconnect().await;
                    }
                    let mut state = self.state.lock().await;
                    let current = state.transitions.get(server);
                    if current
                        .map(|current| Arc::ptr_eq(current, &latch))
                        .unwrap_or(false)
                    {
                        state.transitions.remove(server);
                        latch.set();
                    }
                    return;
                }
            }
        }
    }

    /// Whether the pooled connection appears healthy.
    ///
    /// Parity: stdio/sse are probed through the cached tool list; http/unix
    /// through `/health`.
    pub async fn health_check(&self, server: &str) -> bool {
        let (client, config) = loop {
            #[allow(clippy::large_enum_variant)]
            enum Next {
                Ready(Option<Arc<McpClient>>, Option<McpServerConfig>),
                Wait(watch::Receiver<bool>),
            }
            let next = {
                let state = self.state.lock().await;
                if let Some(latch) = state.transitions.get(server) {
                    Next::Wait(latch.receiver())
                } else {
                    Next::Ready(
                        state.clients.get(server).cloned(),
                        state.configs.get(server).cloned(),
                    )
                }
            };
            match next {
                Next::Ready(client, config) => break (client, config),
                Next::Wait(mut receiver) => {
                    if !wait_on(&mut receiver, self.transition_timeout).await {
                        return false;
                    }
                }
            }
        };
        let (Some(client), Some(config)) = (client, config) else {
            return false;
        };
        match config.transport {
            McpTransport::Stdio | McpTransport::Sse | McpTransport::Harness => {
                client.health_check().await
            }
            McpTransport::Http => crate::http::probe_health(&config).await,
            McpTransport::Unix => false,
        }
    }

    /// Force a disconnect and replace the pooled client with a fresh one.
    pub async fn reconnect(&self, server: &str) -> Result<Arc<McpClient>, McpError> {
        loop {
            #[allow(clippy::large_enum_variant)]
            enum Next {
                Wait(watch::Receiver<bool>),
                Go(Option<Arc<McpClient>>, McpServerConfig, Arc<Latch>),
            }
            let next = {
                let mut state = self.state.lock().await;
                if let Some(latch) = state.transitions.get(server) {
                    Next::Wait(latch.receiver())
                } else {
                    let Some(config) = state.configs.get(server).cloned() else {
                        return Err(McpError::message(format!("Unknown MCP server: {server}")));
                    };
                    let old = state.clients.get(server).cloned();
                    let latch = Arc::new(Latch::new());
                    state.transitions.insert(server.to_string(), latch.clone());
                    Next::Go(old, config, latch)
                }
            };

            match next {
                Next::Wait(mut receiver) => {
                    if !wait_on(&mut receiver, self.transition_timeout).await {
                        let mut state = self.state.lock().await;
                        if let Some(stuck) = state.transitions.get(server) {
                            let stuck = stuck.clone();
                            state.transitions.remove(server);
                            stuck.set();
                        }
                    }
                }
                Next::Go(old, config, latch) => {
                    if let Some(old) = old {
                        old.disconnect().await;
                    }
                    let client = Arc::new(McpClient::new(config.clone(), self.options.clone()));
                    if let Err(error) = client.connect().await {
                        let mut state = self.state.lock().await;
                        let current = state.transitions.get(server);
                        if current
                            .map(|current| Arc::ptr_eq(current, &latch))
                            .unwrap_or(false)
                        {
                            state.clients.remove(server);
                            state.transitions.remove(server);
                            latch.set();
                        }
                        return Err(error);
                    }

                    let mut state = self.state.lock().await;
                    let current = state.transitions.get(server);
                    if current
                        .map(|current| Arc::ptr_eq(current, &latch))
                        .unwrap_or(false)
                    {
                        let refcount = state.refcounts.get(server).copied().unwrap_or(0);
                        if refcount == 0 {
                            // Everyone released during the reconnect: discard
                            // the new client instead of creating a phantom
                            // reference.
                            state.transitions.remove(server);
                            latch.set();
                            drop(state);
                            client.disconnect().await;
                            return Err(McpError::message(format!(
                                "MCP server '{server}' was fully released during reconnect"
                            )));
                        }
                        state.clients.insert(server.to_string(), client.clone());
                        state.configs.insert(server.to_string(), config);
                        state.transitions.remove(server);
                        latch.set();
                        return Ok(client);
                    }
                    drop(state);
                    client.disconnect().await;
                    // Lost the race; retry through the normal acquire path.
                    return self.acquire(&config).await;
                }
            }
        }
    }

    /// Disconnect all pooled clients and clear manager state.
    pub async fn cleanup_all(&self) {
        loop {
            let (pending, clients) = {
                let mut state = self.state.lock().await;
                if state.transitions.is_empty() {
                    let clients: Vec<(String, Arc<McpClient>)> = state.clients.drain().collect();
                    let latches: Vec<(String, Arc<Latch>)> = clients
                        .iter()
                        .map(|(name, _)| (name.clone(), Arc::new(Latch::new())))
                        .collect();
                    for (name, latch) in &latches {
                        state.transitions.insert(name.clone(), latch.clone());
                    }
                    state.refcounts.clear();
                    state.configs.clear();
                    (Vec::<Arc<Latch>>::new(), clients)
                } else {
                    (state.transitions.values().cloned().collect(), Vec::new())
                }
            };

            if !pending.is_empty() {
                let mut all_resolved = true;
                for latch in pending {
                    let mut receiver = latch.receiver();
                    if !wait_on(&mut receiver, self.transition_timeout).await {
                        all_resolved = false;
                    }
                }
                if !all_resolved {
                    let mut state = self.state.lock().await;
                    let stuck: Vec<(String, Arc<Latch>)> = state
                        .transitions
                        .iter()
                        .filter(|(_, latch)| !*latch.tx.borrow())
                        .map(|(name, latch)| (name.clone(), latch.clone()))
                        .collect();
                    for (name, latch) in stuck {
                        state.transitions.remove(&name);
                        latch.set();
                    }
                }
                continue;
            }

            // Drain the cleanup latches after disconnecting each client.
            let latches: Vec<(String, Arc<Latch>)> = {
                let state = self.state.lock().await;
                state
                    .transitions
                    .iter()
                    .map(|(name, latch)| (name.clone(), latch.clone()))
                    .collect()
            };
            for (_, client) in clients {
                client.disconnect().await;
            }
            let mut state = self.state.lock().await;
            for (name, latch) in latches {
                let current = state.transitions.get(&name);
                if current
                    .map(|current| Arc::ptr_eq(current, &latch))
                    .unwrap_or(false)
                {
                    state.transitions.remove(&name);
                    latch.set();
                }
            }
            return;
        }
    }
}

async fn wait_on(receiver: &mut watch::Receiver<bool>, timeout: Duration) -> bool {
    if *receiver.borrow_and_update() {
        return true;
    }
    matches!(
        tokio::time::timeout(timeout, receiver.changed()).await,
        Ok(Ok(()))
    )
}

/// Process-wide manager singleton (Python `MCPConnectionManager.get_instance`).
pub fn global_manager() -> Arc<ConnectionManager> {
    static MANAGER: OnceLock<Arc<ConnectionManager>> = OnceLock::new();
    MANAGER
        .get_or_init(|| Arc::new(ConnectionManager::new()))
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latch_set_is_observable() {
        let latch = Latch::new();
        let mut receiver = latch.receiver();
        assert!(!*receiver.borrow_and_update());
        latch.set();
        assert!(*receiver.borrow_and_update());
    }
}
