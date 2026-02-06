use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::collections::{HashMap, HashSet};

/// A pool/edge in the token graph.
#[derive(Debug, Clone)]
pub struct PoolEdge {
    pub token_a: String,
    pub token_b: String,
    pub price_a_to_b: Decimal,
    pub price_b_to_a: Decimal,
    pub dex: String,
    pub pool_id: String,
}

/// A single hop in an arbitrage path.
#[derive(Debug, Clone)]
pub struct PathHop {
    pub from_token: String,
    pub to_token: String,
    pub price: Decimal,
    pub dex: String,
    pub pool_id: String,
}

/// A complete arbitrage cycle path (e.g. A -> B -> C -> A).
#[derive(Debug, Clone)]
pub struct ArbPath {
    pub hops: Vec<PathHop>,
    pub cycle_return: Decimal,
}

impl ArbPath {
    /// Calculate the multiplicative return of executing the full cycle.
    /// A return > 1.0 indicates a profitable cycle.
    pub fn calculate_return(hops: &[PathHop]) -> Decimal {
        if hops.is_empty() {
            return Decimal::ZERO;
        }
        hops.iter().fold(Decimal::ONE, |acc, hop| acc * hop.price)
    }

    /// Whether this cycle is profitable (return > 1.0).
    pub fn is_profitable(&self) -> bool {
        self.cycle_return > Decimal::ONE
    }

    /// Profit in basis points.
    pub fn profit_bps(&self) -> Decimal {
        (self.cycle_return - Decimal::ONE) * dec!(10000)
    }
}

/// Token graph for finding arbitrage cycles.
pub struct TokenGraph {
    /// Adjacency list: token -> [(neighbor_token, edge)]
    edges: HashMap<String, Vec<(String, PoolEdge)>>,
}

impl TokenGraph {
    /// Create an empty graph.
    pub fn new() -> Self {
        Self {
            edges: HashMap::new(),
        }
    }

    /// Add a pool/edge to the graph (bidirectional).
    pub fn add_pool(&mut self, edge: PoolEdge) {
        let a = edge.token_a.clone();
        let b = edge.token_b.clone();
        self.edges
            .entry(a.clone())
            .or_default()
            .push((b.clone(), edge.clone()));
        self.edges.entry(b).or_default().push((a, edge));
    }

    /// Find all profitable cycles of length 2-4 starting from a given token.
    /// Returns paths sorted by profit (highest first).
    pub fn find_cycles(&self, start_token: &str, max_hops: usize) -> Vec<ArbPath> {
        let mut results = Vec::new();
        let mut current_path: Vec<PathHop> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();

        visited.insert(start_token.to_string());
        self.dfs(
            start_token,
            start_token,
            &mut current_path,
            &mut visited,
            max_hops,
            &mut results,
        );

        // Sort by profit descending
        results.sort_by(|a, b| b.cycle_return.cmp(&a.cycle_return));
        results
    }

    fn dfs(
        &self,
        current: &str,
        start: &str,
        path: &mut Vec<PathHop>,
        visited: &mut HashSet<String>,
        max_hops: usize,
        results: &mut Vec<ArbPath>,
    ) {
        if path.len() >= max_hops {
            return;
        }

        let neighbors = match self.edges.get(current) {
            Some(n) => n,
            None => return,
        };

        for (neighbor, edge) in neighbors {
            let (price, from, to) = if edge.token_a == current {
                (edge.price_a_to_b, &edge.token_a, &edge.token_b)
            } else {
                (edge.price_b_to_a, &edge.token_b, &edge.token_a)
            };

            let hop = PathHop {
                from_token: from.clone(),
                to_token: to.clone(),
                price,
                dex: edge.dex.clone(),
                pool_id: edge.pool_id.clone(),
            };

            // Check if this completes a cycle (back to start)
            if neighbor == start && !path.is_empty() {
                let mut full_path = path.clone();
                full_path.push(hop);
                let cycle_return = ArbPath::calculate_return(&full_path);
                results.push(ArbPath {
                    hops: full_path,
                    cycle_return,
                });
                continue;
            }

            // Skip already visited (except start, handled above)
            if visited.contains(neighbor) {
                continue;
            }

            visited.insert(neighbor.clone());
            path.push(hop);
            self.dfs(neighbor, start, path, visited, max_hops, results);
            path.pop();
            visited.remove(neighbor);
        }
    }

    /// Get all tokens in the graph.
    pub fn tokens(&self) -> Vec<String> {
        self.edges.keys().cloned().collect()
    }
}

impl Default for TokenGraph {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_triangle_graph() -> TokenGraph {
        let mut graph = TokenGraph::new();

        // A -> B at 2.0, B -> A at 0.5
        graph.add_pool(PoolEdge {
            token_a: "A".into(),
            token_b: "B".into(),
            price_a_to_b: dec!(2.0),
            price_b_to_a: dec!(0.5),
            dex: "dex1".into(),
            pool_id: "pool1".into(),
        });

        // B -> C at 3.0, C -> B at 0.333...
        graph.add_pool(PoolEdge {
            token_a: "B".into(),
            token_b: "C".into(),
            price_a_to_b: dec!(3.0),
            price_b_to_a: dec!(0.34),
            dex: "dex2".into(),
            pool_id: "pool2".into(),
        });

        // C -> A at 0.2, A -> C at 5.0
        graph.add_pool(PoolEdge {
            token_a: "C".into(),
            token_b: "A".into(),
            price_a_to_b: dec!(0.2),
            price_b_to_a: dec!(5.0),
            dex: "dex3".into(),
            pool_id: "pool3".into(),
        });

        graph
    }

    #[test]
    fn test_find_cycles_triangle() {
        let graph = build_triangle_graph();
        let cycles = graph.find_cycles("A", 4);
        // Should find at least one cycle A -> B -> C -> A
        assert!(!cycles.is_empty());
        for cycle in &cycles {
            assert_eq!(cycle.hops.first().unwrap().from_token, "A");
            assert_eq!(cycle.hops.last().unwrap().to_token, "A");
        }
    }

    #[test]
    fn test_cycle_return_calculation() {
        let hops = vec![
            PathHop {
                from_token: "A".into(),
                to_token: "B".into(),
                price: dec!(2.0),
                dex: "d1".into(),
                pool_id: "p1".into(),
            },
            PathHop {
                from_token: "B".into(),
                to_token: "C".into(),
                price: dec!(3.0),
                dex: "d2".into(),
                pool_id: "p2".into(),
            },
            PathHop {
                from_token: "C".into(),
                to_token: "A".into(),
                price: dec!(0.2),
                dex: "d3".into(),
                pool_id: "p3".into(),
            },
        ];
        let ret = ArbPath::calculate_return(&hops);
        // 2.0 * 3.0 * 0.2 = 1.2
        assert_eq!(ret, dec!(1.2));
    }

    #[test]
    fn test_is_profitable() {
        let path = ArbPath {
            hops: vec![],
            cycle_return: dec!(1.05),
        };
        assert!(path.is_profitable());

        let path2 = ArbPath {
            hops: vec![],
            cycle_return: dec!(0.95),
        };
        assert!(!path2.is_profitable());
    }

    #[test]
    fn test_profit_bps() {
        let path = ArbPath {
            hops: vec![],
            cycle_return: dec!(1.01),
        };
        assert_eq!(path.profit_bps(), dec!(100));
    }

    #[test]
    fn test_empty_graph() {
        let graph = TokenGraph::new();
        let cycles = graph.find_cycles("A", 4);
        assert!(cycles.is_empty());
    }

    #[test]
    fn test_calculate_return_empty() {
        assert_eq!(ArbPath::calculate_return(&[]), Decimal::ZERO);
    }

    #[test]
    fn test_tokens() {
        let graph = build_triangle_graph();
        let tokens = graph.tokens();
        assert_eq!(tokens.len(), 3);
        assert!(tokens.contains(&"A".to_string()));
        assert!(tokens.contains(&"B".to_string()));
        assert!(tokens.contains(&"C".to_string()));
    }

    #[test]
    fn test_sorted_by_profit() {
        let graph = build_triangle_graph();
        let cycles = graph.find_cycles("A", 4);
        if cycles.len() >= 2 {
            assert!(cycles[0].cycle_return >= cycles[1].cycle_return);
        }
    }
}
