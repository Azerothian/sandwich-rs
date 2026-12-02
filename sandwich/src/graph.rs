//! Kahn's topological sort, ported from sandwich's `utils/topo-graph.ts`.
//!
//! Tie-breaking matches the TS version exactly: the initial queue is seeded in
//! the insertion order of the indegree map. In TS that map gains a key the
//! first time a vertex is seen, either as a vertex or as the target of an
//! edge, so a vertex that is an edge target is ordered as soon as it is
//! reached. The queue is FIFO.

use std::collections::HashMap;
use std::fmt;

/// A directed graph over integer vertices.
#[derive(Debug, Clone, Default)]
pub struct TopologicalGraph {
    /// Vertices in insertion order, with their outgoing edges.
    adjacency: Vec<(usize, Vec<usize>)>,
    index: HashMap<usize, usize>,
}

/// Errors from [`TopologicalGraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphError {
    /// `add_edge` from a vertex that was never added.
    UnknownVertex(usize),
    /// The graph has a cycle. Mirrors sandwich's `AdjacencyError`.
    Adjacency(AdjacencyError),
}

/// A cycle: `result` holds what was sorted before the sort got stuck,
/// `missing_vertices` what was left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjacencyError {
    pub result: Vec<usize>,
    pub missing_vertices: Vec<usize>,
    pub adjacency_list: Vec<(usize, Vec<usize>)>,
}

impl AdjacencyError {
    pub const MESSAGE: &'static str = "Graph has a cycle. Topological sorting is not possible.";

    /// The outgoing edges of `vertex`.
    pub fn edges(&self, vertex: usize) -> Option<&[usize]> {
        self.adjacency_list
            .iter()
            .find(|(v, _)| *v == vertex)
            .map(|(_, e)| e.as_slice())
    }
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphError::UnknownVertex(v) => write!(f, "Vertex {v} does not exist in the graph."),
            GraphError::Adjacency(_) => f.write_str(AdjacencyError::MESSAGE),
        }
    }
}
impl std::error::Error for GraphError {}

impl TopologicalGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a vertex. Adding an existing vertex keeps its edges.
    pub fn add_vertex(&mut self, vertex: usize) {
        if !self.index.contains_key(&vertex) {
            self.index.insert(vertex, self.adjacency.len());
            self.adjacency.push((vertex, Vec::new()));
        }
    }

    /// Add the edge `from → to` (`from` sorts first). Like TS, only `from` has
    /// to exist.
    pub fn add_edge(&mut self, from: usize, to: usize) -> Result<(), GraphError> {
        let i = *self
            .index
            .get(&from)
            .ok_or(GraphError::UnknownVertex(from))?;
        self.adjacency[i].1.push(to);
        Ok(())
    }

    /// Kahn's algorithm with a FIFO queue.
    pub fn topological_sort(&self) -> Result<Vec<usize>, GraphError> {
        // indegree map with TS `Map` insertion-order semantics
        let mut order: Vec<usize> = Vec::new();
        let mut indegree: HashMap<usize, usize> = HashMap::new();
        for (vertex, neighbors) in &self.adjacency {
            if !indegree.contains_key(vertex) {
                indegree.insert(*vertex, 0);
                order.push(*vertex);
            }
            for n in neighbors {
                match indegree.get_mut(n) {
                    Some(d) => *d += 1,
                    None => {
                        indegree.insert(*n, 1);
                        order.push(*n);
                    }
                }
            }
        }

        let mut queue: std::collections::VecDeque<usize> =
            order.iter().copied().filter(|v| indegree[v] == 0).collect();
        let mut result = Vec::with_capacity(self.adjacency.len());
        while let Some(vertex) = queue.pop_front() {
            result.push(vertex);
            if let Some(&i) = self.index.get(&vertex) {
                for n in &self.adjacency[i].1 {
                    let d = indegree
                        .get_mut(n)
                        .expect("edge target is in the indegree map");
                    *d -= 1;
                    if *d == 0 {
                        queue.push_back(*n);
                    }
                }
            }
        }

        if result.len() != self.adjacency.len() {
            let missing_vertices = self
                .adjacency
                .iter()
                .map(|(v, _)| *v)
                .filter(|v| !result.contains(v))
                .collect();
            return Err(GraphError::Adjacency(AdjacencyError {
                result,
                missing_vertices,
                adjacency_list: self.adjacency.clone(),
            }));
        }
        Ok(result)
    }
}
