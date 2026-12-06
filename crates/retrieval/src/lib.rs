//! Query-scoped fusion. The petgraph value does not leave this module.

use std::collections::HashMap;

use petgraph::graph::Graph;
use petgraph::visit::Bfs;

pub const RRF_K: u32 = 60;
pub const MAX_NODES: usize = 5_000;
pub const MAX_EDGES: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphLimit {
    pub nodes: usize,
    pub edges: usize,
}

pub fn fuse(
    keyword: Vec<String>,
    semantic: Option<Vec<String>>,
    graph: Vec<String>,
) -> Vec<(String, f64)> {
    let mut lists = vec![keyword];
    if let Some(semantic) = semantic {
        lists.push(semantic);
    }
    lists.push(graph);
    reciprocal_rank_fusion(&lists, RRF_K)
}

pub fn reciprocal_rank_fusion(lists: &[Vec<String>], k: u32) -> Vec<(String, f64)> {
    let mut scores: HashMap<String, f64> = HashMap::new();
    for list in lists {
        for (index, id) in list.iter().enumerate() {
            let rank = index as f64 + 1.0;
            *scores.entry(id.clone()).or_insert(0.0) += 1.0 / (k as f64 + rank);
        }
    }
    let mut rows: Vec<_> = scores.into_iter().collect();
    rows.sort_by(|left, right| {
        right
            .1
            .partial_cmp(&left.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.0.cmp(&right.0))
    });
    rows
}

pub fn proximity(
    node_ids: &[String],
    edges: &[(usize, usize)],
    start: usize,
) -> Result<Vec<(String, f64)>, GraphLimit> {
    if node_ids.len() > MAX_NODES || edges.len() > MAX_EDGES {
        return Err(GraphLimit {
            nodes: node_ids.len(),
            edges: edges.len(),
        });
    }
    let scores = {
        let mut graph = Graph::<String, ()>::new();
        let nodes: Vec<_> = node_ids
            .iter()
            .map(|id| graph.add_node(id.clone()))
            .collect();
        for (from, to) in edges {
            if *from < nodes.len() && *to < nodes.len() {
                graph.add_edge(nodes[*from], nodes[*to], ());
            }
        }
        let mut bfs = Bfs::new(&graph, nodes[start]);
        let mut out = Vec::new();
        let mut rank = 0.0;
        while let Some(node) = bfs.next(&graph) {
            out.push((graph[node].clone(), 1.0 / (1.0 + rank)));
            rank += 1.0;
        }
        drop(bfs);
        drop(graph);
        out
    };
    Ok(scores)
}

pub fn mrr_at_10(ranking: &[String], relevant: &[String]) -> f64 {
    for (index, id) in ranking.iter().take(10).enumerate() {
        if relevant.iter().any(|item| item == id) {
            return 1.0 / (index as f64 + 1.0);
        }
    }
    0.0
}

pub fn recall_at_10(ranking: &[String], relevant: &[String]) -> f64 {
    if relevant.is_empty() {
        return 0.0;
    }
    let hits = relevant
        .iter()
        .filter(|item| ranking.iter().take(10).any(|id| id == *item))
        .count();
    hits as f64 / relevant.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_leg_can_be_skipped() {
        let fused = fuse(vec!["ada".into()], None, Vec::new());
        assert_eq!(fused[0].0, "ada");
    }

    #[test]
    fn oversized_subgraph_is_refused() {
        let nodes = vec!["n".into(); MAX_NODES + 1];
        let error = proximity(&nodes, &[], 0).expect_err("cap");
        assert_eq!(error.nodes, MAX_NODES + 1);
    }

    #[test]
    fn fixture_mrr_and_recall_at_10() {
        let ranking = vec!["ada".into(), "byron".into()];
        let relevant = vec!["ada".into()];
        assert_eq!(mrr_at_10(&ranking, &relevant), 1.0);
        assert_eq!(recall_at_10(&ranking, &relevant), 1.0);
        let graph = proximity(
            &["ada".into(), "byron".into()],
            &[(0, 1)],
            0,
        )
        .unwrap();
        assert_eq!(graph.len(), 2);
    }
}
