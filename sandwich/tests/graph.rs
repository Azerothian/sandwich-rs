//! Port of `__tests__/utils/topo-graph.test.ts` (sandwich 1.1.1, commit 223a80a).
//!
//! Not applicable: "should be defined" / "should be a class" (no runtime class
//! objects in Rust; the type existing is checked by the compiler).

mod common;

use sandwich::graph::{AdjacencyError, GraphError, TopologicalGraph};

fn graph(vertices: &[usize], edges: &[(usize, usize)]) -> TopologicalGraph {
    let mut g = TopologicalGraph::new();
    for v in vertices {
        g.add_vertex(*v);
    }
    for (a, b) in edges {
        g.add_edge(*a, *b).unwrap();
    }
    g
}

fn adjacency(g: &TopologicalGraph) -> AdjacencyError {
    match g.topological_sort() {
        Err(GraphError::Adjacency(e)) => e,
        other => panic!("expected AdjacencyError, got {other:?}"),
    }
}

dual! {
    async fn basic_sort() {
        let g = graph(&[1, 2, 3, 4], &[(1, 2), (1, 3), (2, 4), (3, 4)]);
        assert_eq!(g.topological_sort().unwrap(), [1, 2, 3, 4]);
    }

    async fn sort_complex() {
        let g = graph(&[1, 2, 3, 4, 5], &[(4, 3), (3, 2), (4, 2), (3, 5)]);
        assert_eq!(g.topological_sort().unwrap(), [1, 4, 3, 2, 5]);
    }

    async fn sort_complex_v2() {
        let g = graph(&[1, 2, 3, 4, 5], &[(3, 2), (3, 5), (1, 3), (5, 4)]);
        assert_eq!(g.topological_sort().unwrap(), [1, 3, 2, 5, 4]);
    }

    async fn empty_graph_sorts_to_empty() {
        assert!(TopologicalGraph::new().topological_sort().unwrap().is_empty());
    }

    async fn vertices_without_edges_keep_insertion_order() {
        let g = graph(&[3, 1, 2], &[]);
        assert_eq!(g.topological_sort().unwrap(), [3, 1, 2]);
    }

    async fn add_vertex_is_idempotent_and_keeps_edges() {
        let mut g = graph(&[1, 2], &[(2, 1)]);
        g.add_vertex(2);
        assert_eq!(g.topological_sort().unwrap(), [2, 1]);
    }

    async fn duplicate_edges_do_not_break_the_sort() {
        let g = graph(&[1, 2], &[(2, 1), (2, 1)]);
        assert_eq!(g.topological_sort().unwrap(), [2, 1]);
    }

    async fn sorts_disconnected_components() {
        let g = graph(&[1, 2, 3, 4], &[(2, 1), (4, 3)]);
        let r = g.topological_sort().unwrap();
        assert_eq!(r.len(), 4);
        let at = |x| r.iter().position(|v| *v == x).unwrap();
        assert!(at(2) < at(1));
        assert!(at(4) < at(3));
    }

    async fn add_edge_from_unknown_vertex_errors() {
        let mut g = graph(&[1], &[]);
        let e = g.add_edge(2, 1).unwrap_err();
        assert_eq!(e, GraphError::UnknownVertex(2));
        assert_eq!(e.to_string(), "Vertex 2 does not exist in the graph.");
    }

    async fn two_node_cycle_reports_details() {
        let g = graph(&[1, 2, 3], &[(3, 1), (1, 2), (2, 1)]);
        assert_eq!(
            g.topological_sort().unwrap_err().to_string(),
            "Graph has a cycle. Topological sorting is not possible."
        );
        let e = adjacency(&g);
        assert_eq!(e.result, [3]);
        assert_eq!(e.missing_vertices, [1, 2]);
        assert_eq!(e.edges(1), Some(&[2][..]));
    }

    async fn self_loop_is_a_cycle() {
        adjacency(&graph(&[1], &[(1, 1)]));
    }

    async fn longer_cycle_is_a_cycle() {
        adjacency(&graph(&[1, 2, 3], &[(1, 2), (2, 3), (3, 1)]));
    }
}
