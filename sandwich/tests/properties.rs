//! Randomized invariant tests. A small seeded xorshift generator (no extra
//! dependency) builds hundreds of graphs and slice configurations; every
//! failure message includes the seed, so a failing case can be replayed.

mod common;

use std::collections::{HashMap, HashSet};

use common::{load, Log, TestSlice};
use sandwich::graph::{GraphError, TopologicalGraph};
use sandwich::{events, Dependency, Jam, LoadError};

/// xorshift64*: deterministic, good enough for test-case generation.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            v.swap(i, self.below(i + 1));
        }
    }
}

// ----- the raw topological sort ------------------------------------------------

#[test]
fn random_dags_sort_into_a_valid_order() {
    for seed in 0..500 {
        let mut rng = Rng::new(seed);
        let n = 1 + rng.below(20);
        // random labels, edges only from a lower rank to a higher rank: a DAG
        let mut labels: Vec<usize> = (0..n).map(|i| i * 7 + 3).collect();
        rng.shuffle(&mut labels);
        let mut g = TopologicalGraph::new();
        let mut insertion: Vec<usize> = labels.clone();
        rng.shuffle(&mut insertion);
        for v in &insertion {
            g.add_vertex(*v);
        }
        let mut edges = Vec::new();
        for a in 0..n {
            for b in a + 1..n {
                if rng.chance(25) {
                    edges.push((labels[a], labels[b]));
                    g.add_edge(labels[a], labels[b]).unwrap();
                }
            }
        }
        let order = g
            .topological_sort()
            .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        let mut sorted = order.clone();
        sorted.sort_unstable();
        let mut expected = labels.clone();
        expected.sort_unstable();
        assert_eq!(sorted, expected, "seed {seed}: not a permutation");
        let pos: HashMap<usize, usize> = order.iter().enumerate().map(|(i, v)| (*v, i)).collect();
        for (a, b) in &edges {
            assert!(
                pos[a] < pos[b],
                "seed {seed}: edge {a}->{b} violated in {order:?}"
            );
        }
        assert_eq!(
            g.topological_sort().unwrap(),
            order,
            "seed {seed}: not deterministic"
        );
    }
}

#[test]
fn random_cycles_are_always_detected() {
    for seed in 0..500 {
        let mut rng = Rng::new(seed);
        let n = 2 + rng.below(15);
        let mut g = TopologicalGraph::new();
        for v in 0..n {
            g.add_vertex(v);
        }
        for a in 0..n {
            for b in a + 1..n {
                if rng.chance(20) {
                    g.add_edge(a, b).unwrap();
                }
            }
        }
        // close a cycle through a random chain a -> ... -> b -> a
        let a = rng.below(n - 1);
        let b = a + 1 + rng.below(n - a - 1);
        for v in a..b {
            g.add_edge(v, v + 1).unwrap();
        }
        g.add_edge(b, a).unwrap();
        match g.topological_sort() {
            Err(GraphError::Adjacency(e)) => {
                for v in a..=b {
                    assert!(
                        e.missing_vertices.contains(&v),
                        "seed {seed}: {v} not reported"
                    );
                }
                assert_eq!(e.result.len() + e.missing_vertices.len(), n, "seed {seed}");
            }
            other => panic!("seed {seed}: expected a cycle, got {other:?}"),
        }
    }
}

// ----- whole-loaf invariants ---------------------------------------------------

/// One generated slice.
#[derive(Clone, Debug)]
struct Spec {
    name: String,
    /// Required, unscoped: these run before me everywhere.
    required: Vec<String>,
    /// Optional, unscoped.
    optional: Vec<String>,
    /// Required, scoped to INITIALIZE only.
    init_only: Vec<String>,
    /// Names that are never loaded.
    ghosts: Vec<String>,
    handles_init: bool,
    handles_shutdown: bool,
}

/// Slices s0..sN in a shuffled input order. Every dependency points at a
/// lower-numbered slice, so the graph has no cycles.
fn generate(seed: u64) -> Vec<Spec> {
    let mut rng = Rng::new(seed);
    let n = 1 + rng.below(12);
    let mut specs: Vec<Spec> = (0..n)
        .map(|i| {
            let mut s = Spec {
                name: format!("s{i}"),
                required: vec![],
                optional: vec![],
                init_only: vec![],
                ghosts: vec![],
                handles_init: rng.chance(75),
                handles_shutdown: rng.chance(75),
            };
            for j in 0..i {
                let dep = format!("s{j}");
                match rng.below(10) {
                    0..=1 => s.required.push(dep),
                    2 => s.optional.push(dep),
                    3 => s.init_only.push(dep),
                    _ => {}
                }
            }
            if rng.chance(10) {
                s.ghosts.push(format!("ghost{i}"));
            }
            s
        })
        .collect();
    rng.shuffle(&mut specs);
    specs
}

fn jam(specs: &[Spec], log: &Log) -> Jam {
    let mut jam = Jam::new("prop");
    for s in specs {
        let mut t = TestSlice::new(&s.name);
        for d in s.required.iter().chain(&s.ghosts) {
            t = t.dep(Dependency::name(d.clone()));
        }
        if !s.optional.is_empty() {
            t = t.dep(Dependency::rules().optional_before(s.optional.clone()));
        }
        if !s.init_only.is_empty() {
            t = t.dep(Dependency::on(events::INITIALIZE).required_before(s.init_only.clone()));
        }
        if s.handles_init {
            t = t.log(events::INITIALIZE, log, &format!("init:{}", s.name));
        }
        if s.handles_shutdown {
            t = t.log(events::SHUTDOWN, log, &format!("down:{}", s.name));
        }
        jam = jam.slice(t);
    }
    jam
}

/// Whether a spec handles one lifecycle event.
type Handles = fn(&Spec) -> bool;

fn position(list: &[String], name: &str) -> Option<usize> {
    list.iter().position(|n| n == name)
}

dual! {
    async fn random_loafs_keep_every_invariant() {
        let (mut total_failed, mut total_edges) = (0, 0);
        for seed in 0..150 {
            let specs = generate(seed);
            let log = Log::new();
            let (loaf, report) = load(jam(&specs, &log)).await;
            let by_name: HashMap<&str, &Spec> = specs.iter().map(|s| (s.name.as_str(), s)).collect();

            // every slice is either loaded or failed, never both
            let loaded: HashSet<&str> = report.loaded.iter().map(String::as_str).collect();
            let failed: HashSet<&str> = report.failures.iter().map(|f| f.slice.as_str()).collect();
            total_failed += failed.len();
            assert!(loaded.is_disjoint(&failed), "seed {seed}");
            assert_eq!(loaded.len() + failed.len(), specs.len(), "seed {seed}");

            // a loaded slice has all its requirements; a failed one is missing one
            for s in &specs {
                let needs: Vec<&String> =
                    s.required.iter().chain(&s.init_only).chain(&s.ghosts).collect();
                let satisfied = needs.iter().all(|d| loaded.contains(d.as_str()));
                if loaded.contains(s.name.as_str()) {
                    assert!(satisfied, "seed {seed}: {} loaded without its deps", s.name);
                } else {
                    assert!(!satisfied, "seed {seed}: {} failed with all deps present", s.name);
                    assert!(
                        matches!(report.failure(&s.name), Some(LoadError::MissingDependency { .. })),
                        "seed {seed}"
                    );
                }
            }

            // crumbs hold exactly the loaded slices with the handler, in a valid order
            let init = loaf.crumb(events::INITIALIZE).unwrap_or_default();
            let down = loaf.crumb(events::SHUTDOWN).unwrap_or_default();
            let flags: [(&Vec<String>, Handles); 2] =
                [(&init, |s| s.handles_init), (&down, |s| s.handles_shutdown)];
            for (crumb, flag) in flags {
                let expected: HashSet<&str> = specs
                    .iter()
                    .filter(|s| loaded.contains(s.name.as_str()) && flag(s))
                    .map(|s| s.name.as_str())
                    .collect();
                let got: HashSet<&str> = crumb.iter().map(String::as_str).collect();
                assert_eq!(got, expected, "seed {seed}");
            }
            for s in specs.iter().filter(|s| loaded.contains(s.name.as_str())) {
                total_edges += s.required.len() + s.optional.len() + s.init_only.len();
                for dep in s.required.iter().chain(&s.optional) {
                    // INITIALIZE: the dependency runs first
                    if let (Some(d), Some(me)) = (position(&init, dep), position(&init, &s.name)) {
                        assert!(d < me, "seed {seed}: init {dep} !< {}", s.name);
                    }
                    // SHUTDOWN: reversed, so the dependent stops first
                    if let (Some(d), Some(me)) = (position(&down, dep), position(&down, &s.name)) {
                        assert!(me < d, "seed {seed}: shutdown {} !< {dep}", s.name);
                    }
                }
                for dep in &s.init_only {
                    if let (Some(d), Some(me)) = (position(&init, dep), position(&init, &s.name)) {
                        assert!(d < me, "seed {seed}: scoped init {dep} !< {}", s.name);
                    }
                }
                assert!(by_name.contains_key(s.name.as_str()));
            }

            // running the lifecycle follows the crumbs exactly
            loaf.start().await.unwrap();
            loaf.shutdown().await.unwrap();
            let expected: Vec<String> = init
                .iter()
                .map(|n| format!("init:{n}"))
                .chain(down.iter().map(|n| format!("down:{n}")))
                .collect();
            assert_eq!(log.get(), expected, "seed {seed}");

            // loading the same configuration again gives the same result
            let (again, report2) = load(jam(&specs, &Log::new())).await;
            assert_eq!(again.crumbs(), loaf.crumbs(), "seed {seed}");
            assert_eq!(again.sorted_slice_names(), loaf.sorted_slice_names(), "seed {seed}");
            assert_eq!(report2.loaded, report.loaded, "seed {seed}");
        }
        // guard against a generator that stops exercising the interesting cases
        assert!(total_failed > 10, "only {total_failed} failures generated");
        assert!(total_edges > 100, "only {total_edges} edges generated");
    }
}
