//! DEX registry for managing multiple DEX adapters.
//!
//! The [`DexRegistry`] provides a central point for:
//! - Registering and managing DEX adapters
//! - Querying quotes from multiple DEXs in parallel
//! - Finding the best execution price across all DEXs
//! - Discovering pools across all registered protocols

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::join_all;
use solana_sdk::pubkey::Pubkey;
use tracing::{debug, warn};

use flowpilot_core::FlowpilotError;

use super::{DexAdapter, DexProtocol, DexQuote, PoolInfo};

/// Registry for managing multiple DEX adapters.
///
/// Provides unified access to multiple DEXs for quoting, pool discovery,
/// and best-price execution.
pub struct DexRegistry {
    adapters: HashMap<DexProtocol, Arc<dyn DexAdapter>>,
}

impl DexRegistry {
    /// Create a new empty registry.
    pub fn new() -> Self {
        Self {
            adapters: HashMap::new(),
        }
    }

    /// Register a DEX adapter.
    ///
    /// If an adapter for the same protocol already exists, it will be replaced.
    pub fn register(&mut self, adapter: Arc<dyn DexAdapter>) {
        let protocol = adapter.protocol();
        debug!(?protocol, "registering dex adapter");
        self.adapters.insert(protocol, adapter);
    }

    /// Unregister a DEX adapter by protocol.
    ///
    /// Returns the removed adapter if it existed.
    pub fn unregister(&mut self, protocol: DexProtocol) -> Option<Arc<dyn DexAdapter>> {
        self.adapters.remove(&protocol)
    }

    /// Get an adapter by protocol.
    pub fn get(&self, protocol: DexProtocol) -> Option<&Arc<dyn DexAdapter>> {
        self.adapters.get(&protocol)
    }

    /// Get all registered protocols.
    pub fn protocols(&self) -> Vec<DexProtocol> {
        self.adapters.keys().copied().collect()
    }

    /// Check if a protocol is registered.
    pub fn has(&self, protocol: DexProtocol) -> bool {
        self.adapters.contains_key(&protocol)
    }

    /// Get the number of registered adapters.
    pub fn len(&self) -> usize {
        self.adapters.len()
    }

    /// Check if the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.adapters.is_empty()
    }

    /// Get quotes from all registered DEXs in parallel.
    ///
    /// Returns all successful quotes. Failed quotes are logged but not returned.
    pub async fn get_all_quotes(
        &self,
        input_mint: &Pubkey,
        output_mint: &Pubkey,
        amount: u64,
        slippage_bps: Option<u32>,
    ) -> Vec<DexQuote> {
        let futures: Vec<_> = self
            .adapters
            .values()
            .map(|adapter| {
                let adapter = adapter.clone();
                let input = *input_mint;
                let output = *output_mint;
                async move {
                    let result = adapter
                        .get_quote(&input, &output, amount, slippage_bps)
                        .await;
                    (adapter.protocol(), result)
                }
            })
            .collect();

        let results = join_all(futures).await;

        let mut quotes = Vec::with_capacity(results.len());
        for (protocol, result) in results {
            match result {
                Ok(quote) => {
                    debug!(?protocol, out_amount = quote.out_amount, "got quote");
                    quotes.push(quote);
                }
                Err(e) => {
                    warn!(?protocol, error = %e, "failed to get quote");
                }
            }
        }

        quotes
    }

    /// Get the best quote across all registered DEXs.
    ///
    /// Returns the quote with the highest output amount, or None if no quotes
    /// are available.
    pub async fn get_best_quote(
        &self,
        input_mint: &Pubkey,
        output_mint: &Pubkey,
        amount: u64,
        slippage_bps: Option<u32>,
    ) -> Result<Option<DexQuote>, FlowpilotError> {
        let quotes = self
            .get_all_quotes(input_mint, output_mint, amount, slippage_bps)
            .await;

        if quotes.is_empty() {
            return Ok(None);
        }

        let best = quotes.into_iter().max_by_key(|q| q.out_amount);

        Ok(best)
    }

    /// Get quotes from specific protocols only.
    pub async fn get_quotes_from(
        &self,
        protocols: &[DexProtocol],
        input_mint: &Pubkey,
        output_mint: &Pubkey,
        amount: u64,
        slippage_bps: Option<u32>,
    ) -> Vec<DexQuote> {
        let futures: Vec<_> = protocols
            .iter()
            .filter_map(|p| self.adapters.get(p))
            .map(|adapter| {
                let adapter = adapter.clone();
                let input = *input_mint;
                let output = *output_mint;
                async move {
                    let result = adapter
                        .get_quote(&input, &output, amount, slippage_bps)
                        .await;
                    (adapter.protocol(), result)
                }
            })
            .collect();

        let results = join_all(futures).await;

        let mut quotes = Vec::with_capacity(results.len());
        for (protocol, result) in results {
            match result {
                Ok(quote) => quotes.push(quote),
                Err(e) => {
                    warn!(?protocol, error = %e, "failed to get quote");
                }
            }
        }

        quotes
    }

    /// Find pools for a token pair across all registered DEXs.
    pub async fn find_all_pools(&self, token_a: &Pubkey, token_b: &Pubkey) -> Vec<PoolInfo> {
        let futures: Vec<_> = self
            .adapters
            .values()
            .map(|adapter| {
                let adapter = adapter.clone();
                let a = *token_a;
                let b = *token_b;
                async move {
                    let result = adapter.find_pools(&a, &b).await;
                    (adapter.protocol(), result)
                }
            })
            .collect();

        let results = join_all(futures).await;

        let mut pools = Vec::new();
        for (protocol, result) in results {
            match result {
                Ok(found) => {
                    debug!(?protocol, count = found.len(), "found pools");
                    pools.extend(found);
                }
                Err(e) => {
                    warn!(?protocol, error = %e, "failed to find pools");
                }
            }
        }

        pools
    }
}

impl Default for DexRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::Utc;
    use rust_decimal::Decimal;
    use solana_sdk::instruction::Instruction;

    /// Mock adapter for testing
    struct MockAdapter {
        protocol: DexProtocol,
        out_amount: u64,
        should_fail: bool,
    }

    impl MockAdapter {
        fn new(protocol: DexProtocol, out_amount: u64) -> Self {
            Self {
                protocol,
                out_amount,
                should_fail: false,
            }
        }

        fn failing(protocol: DexProtocol) -> Self {
            Self {
                protocol,
                out_amount: 0,
                should_fail: true,
            }
        }
    }

    #[async_trait]
    impl DexAdapter for MockAdapter {
        fn protocol(&self) -> DexProtocol {
            self.protocol
        }

        async fn get_quote(
            &self,
            input_mint: &Pubkey,
            output_mint: &Pubkey,
            amount: u64,
            slippage_bps: Option<u32>,
        ) -> Result<DexQuote, FlowpilotError> {
            if self.should_fail {
                return Err(FlowpilotError::NoOpportunity);
            }

            Ok(DexQuote {
                protocol: self.protocol,
                input_mint: *input_mint,
                output_mint: *output_mint,
                in_amount: amount,
                out_amount: self.out_amount,
                price: Decimal::from(self.out_amount) / Decimal::from(amount),
                price_impact_bps: Decimal::ZERO,
                fee_amount: 0,
                fee_bps: Decimal::ZERO,
                slippage_bps: slippage_bps.unwrap_or(50),
                timestamp: Utc::now(),
                pool_address: None,
                quote_data: vec![],
            })
        }

        async fn build_swap_ix(
            &self,
            _quote: &DexQuote,
            _user_pubkey: &Pubkey,
        ) -> Result<Vec<Instruction>, FlowpilotError> {
            Ok(vec![])
        }

        async fn get_pool_state(
            &self,
            _pool_address: &Pubkey,
        ) -> Result<super::super::PoolState, FlowpilotError> {
            unimplemented!()
        }

        async fn find_pools(
            &self,
            _token_a: &Pubkey,
            _token_b: &Pubkey,
        ) -> Result<Vec<PoolInfo>, FlowpilotError> {
            Ok(vec![])
        }
    }

    #[test]
    fn test_registry_new() {
        let registry = DexRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn test_registry_register() {
        let mut registry = DexRegistry::new();
        let adapter = Arc::new(MockAdapter::new(DexProtocol::Jupiter, 100));
        registry.register(adapter);

        assert_eq!(registry.len(), 1);
        assert!(registry.has(DexProtocol::Jupiter));
        assert!(!registry.has(DexProtocol::Orca));
    }

    #[test]
    fn test_registry_unregister() {
        let mut registry = DexRegistry::new();
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Jupiter, 100)));
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Orca, 200)));

        assert_eq!(registry.len(), 2);
        let removed = registry.unregister(DexProtocol::Jupiter);
        assert!(removed.is_some());
        assert_eq!(registry.len(), 1);
        assert!(!registry.has(DexProtocol::Jupiter));
    }

    #[test]
    fn test_registry_protocols() {
        let mut registry = DexRegistry::new();
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Jupiter, 100)));
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Orca, 200)));

        let protocols = registry.protocols();
        assert_eq!(protocols.len(), 2);
        assert!(protocols.contains(&DexProtocol::Jupiter));
        assert!(protocols.contains(&DexProtocol::Orca));
    }

    #[tokio::test]
    async fn test_get_all_quotes() {
        let mut registry = DexRegistry::new();
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Jupiter, 100)));
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Orca, 200)));
        registry.register(Arc::new(MockAdapter::failing(DexProtocol::Raydium)));

        let input = Pubkey::new_unique();
        let output = Pubkey::new_unique();
        let quotes = registry.get_all_quotes(&input, &output, 1000, None).await;

        // Only 2 quotes because Raydium fails
        assert_eq!(quotes.len(), 2);
    }

    #[tokio::test]
    async fn test_get_best_quote() {
        let mut registry = DexRegistry::new();
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Jupiter, 100)));
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Orca, 200)));
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Raydium, 150)));

        let input = Pubkey::new_unique();
        let output = Pubkey::new_unique();
        let best = registry
            .get_best_quote(&input, &output, 1000, None)
            .await
            .unwrap();

        assert!(best.is_some());
        let best = best.unwrap();
        assert_eq!(best.protocol, DexProtocol::Orca);
        assert_eq!(best.out_amount, 200);
    }

    #[tokio::test]
    async fn test_get_best_quote_empty_registry() {
        let registry = DexRegistry::new();
        let input = Pubkey::new_unique();
        let output = Pubkey::new_unique();
        let best = registry
            .get_best_quote(&input, &output, 1000, None)
            .await
            .unwrap();

        assert!(best.is_none());
    }

    #[tokio::test]
    async fn test_get_quotes_from_specific() {
        let mut registry = DexRegistry::new();
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Jupiter, 100)));
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Orca, 200)));
        registry.register(Arc::new(MockAdapter::new(DexProtocol::Raydium, 150)));

        let input = Pubkey::new_unique();
        let output = Pubkey::new_unique();
        let quotes = registry
            .get_quotes_from(
                &[DexProtocol::Jupiter, DexProtocol::Raydium],
                &input,
                &output,
                1000,
                None,
            )
            .await;

        assert_eq!(quotes.len(), 2);
        let protocols: Vec<_> = quotes.iter().map(|q| q.protocol).collect();
        assert!(protocols.contains(&DexProtocol::Jupiter));
        assert!(protocols.contains(&DexProtocol::Raydium));
        assert!(!protocols.contains(&DexProtocol::Orca));
    }
}
