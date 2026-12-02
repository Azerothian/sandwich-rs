//! The dependency model, its normalisation and the per-crumb sort.
//! Ported from sandwich's `kitchen.ts`.

use std::any::TypeId;

use crate::error::{CycleError, LoadError};
use crate::event::Key;
use crate::graph::{GraphError, TopologicalGraph};

/// A dependency rule, declared with [`crate::Registrar::depends`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dependency {
    /// `"name"`: `name` must be loaded and runs **before** me, for every event.
    Name(String),
    /// `{ oneOf: [...] }`: at least one must be loaded. A requirement only; it
    /// does not order anything.
    OneOf(Vec<String>),
    /// A full rule set, optionally scoped to one event.
    Info(DependencyInfo),
    /// Like [`Dependency::Name`], but names the slice by its Rust type.
    /// `load()` resolves it to the name of the first loaded slice of that
    /// type. Build it with [`Dependency::slice`].
    Slice {
        type_id: TypeId,
        type_name: &'static str,
    },
}

/// Before / after / incompatible lists. `before: [X]` means X runs first;
/// `after: [X]` means X runs after me.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    pub before: Vec<String>,
    pub after: Vec<String>,
    /// Typed but not enforced (as in sandwich 1.1.1). Planned for Phase 4.
    pub incompatible: Vec<String>,
}

impl Rules {
    fn is_empty(&self) -> bool {
        self.before.is_empty() && self.after.is_empty() && self.incompatible.is_empty()
    }
}

/// sandwich's `DependencyInfo`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DependencyInfo {
    /// The slice the rules are for. Defaults to the declaring slice.
    pub module_name: Option<String>,
    /// Scope the rules to one crumb. `None` applies them to every crumb.
    pub event: Option<String>,
    /// Missing names are a load failure for the declaring slice.
    pub required: Rules,
    /// Missing names are dropped silently.
    pub optional: Rules,
}

fn names<I, S>(it: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    it.into_iter().map(Into::into).collect()
}

impl Dependency {
    /// `"name"` shorthand.
    pub fn name(name: impl Into<String>) -> Self {
        Dependency::Name(name.into())
    }

    /// `{ oneOf: [...] }`.
    pub fn one_of<I, S>(options: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Dependency::OneOf(names(options))
    }

    /// `name` shorthand, naming the slice by type: it must be loaded and runs
    /// before me, for every event.
    pub fn slice<S: crate::Slice>() -> Self {
        Dependency::Slice {
            type_id: TypeId::of::<S>(),
            type_name: std::any::type_name::<S>(),
        }
    }

    /// Rules that apply only to `event` (an `Event` or a `Signal`).
    pub fn on(event: impl Key) -> DependencyInfo {
        DependencyInfo {
            event: Some(event.name().to_string()),
            ..DependencyInfo::default()
        }
    }

    /// Rules that apply only to the crumb called `event`.
    pub fn on_name(event: impl Into<String>) -> DependencyInfo {
        DependencyInfo {
            event: Some(event.into()),
            ..DependencyInfo::default()
        }
    }

    /// Rules that apply to every crumb.
    pub fn rules() -> DependencyInfo {
        DependencyInfo::default()
    }
}

impl DependencyInfo {
    pub fn module_name(mut self, name: impl Into<String>) -> Self {
        self.module_name = Some(name.into());
        self
    }
    pub fn required_before<I: IntoIterator<Item = S>, S: Into<String>>(mut self, n: I) -> Self {
        self.required.before.extend(names(n));
        self
    }
    pub fn required_after<I: IntoIterator<Item = S>, S: Into<String>>(mut self, n: I) -> Self {
        self.required.after.extend(names(n));
        self
    }
    pub fn optional_before<I: IntoIterator<Item = S>, S: Into<String>>(mut self, n: I) -> Self {
        self.optional.before.extend(names(n));
        self
    }
    pub fn optional_after<I: IntoIterator<Item = S>, S: Into<String>>(mut self, n: I) -> Self {
        self.optional.after.extend(names(n));
        self
    }
}

impl From<DependencyInfo> for Dependency {
    fn from(i: DependencyInfo) -> Self {
        Dependency::Info(i)
    }
}
impl From<&str> for Dependency {
    fn from(s: &str) -> Self {
        Dependency::Name(s.to_string())
    }
}
impl From<String> for Dependency {
    fn from(s: String) -> Self {
        Dependency::Name(s)
    }
}

/// A slice's dependencies after normalisation (sandwich's
/// `getDependencyInfos`), with `module_name` always set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Normalised {
    /// Ordering + requirement rules.
    pub infos: Vec<DependencyInfo>,
    /// `oneOf` groups: requirements only.
    pub one_of: Vec<Vec<String>>,
}

/// Normalise a dependency list like sandwich's `getDependencyInfos`:
/// `DependencyInfo`s keep their order (with `module_name` defaulting to
/// `slice`), and every `"name"` is gathered into one trailing
/// `{ module_name: slice, required: { before: [...] } }` entry. Unlike TS,
/// `oneOf` groups are kept apart as requirements only (plan §9 Q3).
/// `Dependency::Slice` entries should be resolved to names first; any left
/// over are treated as names equal to their type name.
pub fn normalise(slice: &str, deps: Vec<Dependency>) -> Normalised {
    let mut out = Normalised::default();
    let mut plain = Vec::new();
    for d in deps {
        match d {
            Dependency::Name(n) => plain.push(n),
            // unresolved here: keep the type name, so it reads as missing
            Dependency::Slice { type_name, .. } => plain.push(type_name.to_string()),
            Dependency::OneOf(o) => out.one_of.push(o),
            Dependency::Info(mut i) => {
                i.module_name.get_or_insert_with(|| slice.to_string());
                out.infos.push(i);
            }
        }
    }
    if !plain.is_empty() {
        out.infos.push(DependencyInfo {
            module_name: Some(slice.to_string()),
            required: Rules {
                before: plain,
                ..Rules::default()
            },
            ..DependencyInfo::default()
        });
    }
    out.infos
        .retain(|i| !(i.required.is_empty() && i.optional.is_empty()));
    out
}

/// sandwich's `testForRequired`: every name must be loaded, and every `oneOf`
/// group must have at least one loaded member. Returns the first problem.
pub fn check_required<S: AsRef<str>>(
    slice: &str,
    loaded: &[S],
    required: &[String],
    one_of: &[Vec<String>],
) -> Result<(), LoadError> {
    let has = |n: &str| loaded.iter().any(|l| l.as_ref() == n);
    for r in required {
        if !has(r) {
            return Err(LoadError::MissingDependency {
                slice: slice.to_string(),
                dependency: r.clone(),
            });
        }
    }
    for group in one_of {
        if !group.iter().any(|o| has(o)) {
            return Err(LoadError::MissingOneOf {
                slice: slice.to_string(),
                options: group.clone(),
            });
        }
    }
    Ok(())
}

/// Check the requirements of one slice's normalised dependencies.
/// Event-scoped `required` rules are checked too, whatever crumb is sorted.
pub fn check_normalised<S: AsRef<str>>(
    slice: &str,
    loaded: &[S],
    deps: &Normalised,
) -> Result<(), LoadError> {
    for i in &deps.infos {
        check_required(slice, loaded, &i.required.before, &[])?;
        check_required(slice, loaded, &i.required.after, &[])?;
    }
    check_required(slice, loaded, &[], &deps.one_of)
}

/// sandwich's `sortArrayByDependencyInfo`.
///
/// Checks `required` names (for every info, whatever its event), then sorts
/// `module_names` with the infos that apply to `event` (unscoped infos always
/// apply; scoped ones only when `event` matches). Ties keep input order.
pub fn sort_by_dependency_info<S: AsRef<str>>(
    module_names: &[S],
    infos: &[DependencyInfo],
    event: Option<&str>,
) -> Result<Vec<String>, LoadError> {
    for i in infos {
        let slice = i.module_name.as_deref().unwrap_or("");
        check_required(slice, module_names, &i.required.before, &[])?;
        check_required(slice, module_names, &i.required.after, &[])?;
    }
    let index_of = |n: &str| module_names.iter().position(|m| m.as_ref() == n);

    let mut g = TopologicalGraph::new();
    for i in 0..module_names.len() {
        g.add_vertex(i);
    }
    for info in infos {
        let applies = match (&info.event, event) {
            (Some(e), Some(ev)) => e == ev,
            (Some(_), None) => false,
            (None, _) => true,
        };
        if !applies {
            continue;
        }
        let Some(me) = info.module_name.as_deref().and_then(index_of) else {
            continue;
        };
        let resolve = |a: &[String], b: &[String]| {
            let mut out: Vec<usize> = Vec::new();
            for n in a.iter().chain(b) {
                if let Some(i) = index_of(n) {
                    if !out.contains(&i) {
                        out.push(i);
                    }
                }
            }
            out
        };
        for b in resolve(&info.required.before, &info.optional.before) {
            g.add_edge(b, me).expect("vertex exists");
        }
        for a in resolve(&info.required.after, &info.optional.after) {
            g.add_edge(me, a).expect("vertex exists");
        }
    }
    let name = |i: &usize| module_names[*i].as_ref().to_string();
    match g.topological_sort() {
        Ok(order) => Ok(order.iter().map(name).collect()),
        Err(GraphError::Adjacency(e)) => Err(LoadError::Cycle(CycleError {
            event: event.map(str::to_string),
            sorted: e.result.iter().map(name).collect(),
            unsorted: e.missing_vertices.iter().map(name).collect(),
        })),
        Err(GraphError::UnknownVertex(v)) => unreachable!("vertex {v} was added above"),
    }
}
