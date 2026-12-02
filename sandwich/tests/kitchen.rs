//! Port of `__tests__/kitchen.test.ts` (sandwich 1.1.1, commit 223a80a).
//!
//! Deliberate differences:
//! - `oneOf` is a requirement only (plan §9 Q3), so the three "oneOf orders
//!   after …" cases assert that `oneOf` does **not** reorder.
//! - `oneOf` cannot be nested in `required.before/after` (the Rust model keeps
//!   it as a top-level `Dependency::OneOf`), so those cases use `one_of`.
//! - "does not mutate the input array" is guaranteed by `&[S]` and is not
//!   tested at runtime.
//! - "throws AdjacencyError … and logs details": nothing is logged (plan §9 Q5);
//!   the details are in `CycleError`.
//! - `getDependencyInfos` → `deps::normalise`. "returns undefined when there
//!   are no dependencies" and "an empty dependency array yields a single empty
//!   required entry" both become "no infos".
//! - Not applicable (slices are compiled-in types, not imported JS values):
//!   every `buildToast` and `importAndCreateToast` case (plain object, clone,
//!   class, `buildSlice`, uuid ids, module paths, null/undefined slice data,
//!   throwing constructors/factories). Their Rust counterparts — a duplicate
//!   name fails the second slice, a panicking `register` fails that slice —
//!   are in `loaf.rs`.

mod common;

use common::v;
use sandwich::deps::{check_normalised, check_required, normalise, sort_by_dependency_info};
use sandwich::{Dependency, DependencyInfo, LoadError};

fn names(list: &[&str]) -> Vec<String> {
    v(list)
}

fn info(module: &str) -> DependencyInfo {
    Dependency::rules().module_name(module)
}

fn one_of(o: &[&str]) -> Vec<Vec<String>> {
    vec![v(o)]
}

fn sort(
    mods: &[&str],
    deps: &[DependencyInfo],
    event: Option<&str>,
) -> Result<Vec<String>, LoadError> {
    sort_by_dependency_info(&names(mods), deps, event)
}

fn err(r: Result<impl std::fmt::Debug, LoadError>) -> String {
    r.unwrap_err().to_string()
}

dual! {
    // ----- testForRequired ----------------------------------------------------

    async fn required_failure_string() {
        assert_eq!(
            err(check_required("x", &["test1", "test2", "test3"], &v(&["test4"]), &[])),
            "Missing required dependency - test4"
        );
    }

    async fn required_failure_one_of() {
        assert_eq!(
            err(check_required("x", &["test1", "test2", "test3"], &[], &one_of(&["test4", "test5"]))),
            "Missing at least one of the required dependencies - test4, test5"
        );
    }

    async fn required_success_string() {
        check_required("x", &["test1", "test2", "test3"], &v(&["test2"]), &[]).unwrap();
    }

    async fn required_success_one_of() {
        check_required("x", &["test1", "test2", "test3"], &[], &one_of(&["test2", "test5"])).unwrap();
    }

    async fn required_nothing_required() {
        check_required::<&str>("x", &[], &[], &[]).unwrap();
    }

    async fn required_every_module_present() {
        check_required("x", &["a", "b", "c"], &v(&["a", "c"]), &[]).unwrap();
    }

    async fn one_of_passes_when_all_present() {
        check_required("x", &["a", "b"], &[], &one_of(&["a", "b"])).unwrap();
    }

    async fn mixed_strings_and_one_of_pass() {
        check_required("x", &["a", "b", "c"], &v(&["a"]), &one_of(&["x", "c"])).unwrap();
    }

    async fn required_no_modules_at_all() {
        assert_eq!(
            err(check_required::<&str>("x", &[], &v(&["a"]), &[])),
            "Missing required dependency - a"
        );
    }

    async fn required_reports_first_missing() {
        assert_eq!(
            err(check_required("x", &["a"], &v(&["a", "b", "c"]), &[])),
            "Missing required dependency - b"
        );
    }

    async fn missing_string_even_when_one_of_satisfied() {
        assert_eq!(
            err(check_required("x", &["a"], &v(&["z"]), &one_of(&["a"]))),
            "Missing required dependency - z"
        );
    }

    async fn empty_one_of_fails() {
        assert_eq!(
            err(check_required("x", &["a"], &[], &one_of(&[]))),
            "Missing at least one of the required dependencies - "
        );
    }

    async fn required_is_case_sensitive() {
        assert_eq!(
            err(check_required("x", &["Test1"], &v(&["test1"]), &[])),
            "Missing required dependency - test1"
        );
    }

    // ----- sortArrayByDependencyInfo -----------------------------------------

    async fn sort_before_no_change() {
        let deps = [
            info("test2").required_before(["test1"]),
            info("test3").required_before(["test2"]),
        ];
        assert_eq!(sort(&["test1", "test2", "test3"], &deps, None).unwrap(), v(&["test1", "test2", "test3"]));
    }

    async fn sort_reverse_array() {
        let deps = [
            info("test2").required_before(["test3"]),
            info("test1").required_before(["test2"]),
        ];
        assert_eq!(sort(&["test1", "test2", "test3"], &deps, None).unwrap(), v(&["test3", "test2", "test1"]));
    }

    async fn sort_complex() {
        let deps = [
            info("test3").required_before(["test2", "test5"]).required_after(["test1"]),
            info("test4").required_before(["test1", "test5"]),
        ];
        let s = sort(&["test2", "test5", "test1", "test4", "test3"], &deps, None).unwrap();
        let at = |n| common::idx(&s, n);
        assert!(at("test3") > at("test2"));
        assert!(at("test3") > at("test5"));
        assert!(at("test3") < at("test1"));
        assert!(at("test4") > at("test1"));
        assert!(at("test4") > at("test5"));
    }

    async fn sort_string_array_reverse() {
        // TS `required: ["x"]` is shorthand for `required: { before: ["x"] }`
        let deps = [
            info("test2").required_before(["test3"]),
            info("test1").required_before(["test2"]),
        ];
        assert_eq!(sort(&["test1", "test2", "test3"], &deps, None).unwrap(), v(&["test3", "test2", "test1"]));
    }

    async fn sort_empty() {
        assert!(sort(&[], &[], None).unwrap().is_empty());
    }

    async fn sort_keeps_order_without_dependencies() {
        assert_eq!(sort(&["c", "a", "b"], &[], None).unwrap(), v(&["c", "a", "b"]));
    }

    async fn required_after_places_module_before_target() {
        let deps = [info("b").required_after(["a"])];
        assert_eq!(sort(&["a", "b"], &deps, None).unwrap(), v(&["b", "a"]));
    }

    async fn optional_before_orders_when_present() {
        let deps = [info("a").optional_before(["b"])];
        assert_eq!(sort(&["a", "b"], &deps, None).unwrap(), v(&["b", "a"]));
    }

    async fn optional_after_orders_when_present() {
        let deps = [info("b").optional_after(["a"])];
        assert_eq!(sort(&["a", "b"], &deps, None).unwrap(), v(&["b", "a"]));
    }

    async fn missing_optional_dependencies_are_ignored() {
        let deps = [info("a").optional_before(["missing"]).optional_after(["also-missing"])];
        assert_eq!(sort(&["a", "b"], &deps, None).unwrap(), v(&["a", "b"]));
    }

    async fn event_scoped_ignored_without_event() {
        let deps = [Dependency::on_name("custom").module_name("a").required_before(["b"])];
        assert_eq!(sort(&["a", "b"], &deps, None).unwrap(), v(&["a", "b"]));
    }

    async fn event_scoped_applies_to_matching_event() {
        let deps = [Dependency::on_name("custom").module_name("a").required_before(["b"])];
        assert_eq!(sort(&["a", "b"], &deps, Some("custom")).unwrap(), v(&["b", "a"]));
    }

    async fn event_scoped_ignored_for_other_event() {
        let deps = [Dependency::on_name("custom").module_name("a").required_before(["b"])];
        assert_eq!(sort(&["a", "b"], &deps, Some("other")).unwrap(), v(&["a", "b"]));
    }

    async fn one_of_does_not_order_present_option() {
        // TS: orders "a" after "b". Here oneOf is a requirement only (Q3).
        let n = normalise("a", vec![Dependency::one_of(["b", "missing"])]);
        check_normalised("a", &["a", "b"], &n).unwrap();
        assert_eq!(sort(&["a", "b"], &n.infos, None).unwrap(), v(&["a", "b"]));
    }

    async fn one_of_does_not_order_every_present_option() {
        let n = normalise("a", vec![Dependency::one_of(["b", "c"])]);
        check_normalised("a", &["a", "b", "c"], &n).unwrap();
        assert_eq!(sort(&["a", "b", "c"], &n.infos, None).unwrap(), v(&["a", "b", "c"]));
    }

    async fn one_of_in_after_position_does_not_order() {
        let n = normalise("b", vec![Dependency::one_of(["a", "missing"])]);
        check_normalised("b", &["a", "b"], &n).unwrap();
        assert_eq!(sort(&["a", "b"], &n.infos, None).unwrap(), v(&["a", "b"]));
    }

    async fn unscoped_dependencies_apply_with_event() {
        let deps = [info("a").required_before(["b"])];
        assert_eq!(sort(&["a", "b"], &deps, Some("custom")).unwrap(), v(&["b", "a"]));
    }

    async fn missing_required_before_errors() {
        let deps = [info("a").required_before(["b"])];
        assert_eq!(err(sort(&["a"], &deps, None)), "Missing required dependency - b");
    }

    async fn missing_required_after_errors() {
        let deps = [info("a").required_after(["b"])];
        assert_eq!(err(sort(&["a"], &deps, None)), "Missing required dependency - b");
    }

    async fn missing_requirement_scoped_to_other_event_errors() {
        let deps = [Dependency::on_name("custom").module_name("a").required_before(["b"])];
        assert_eq!(err(sort(&["a"], &deps, None)), "Missing required dependency - b");
    }

    async fn circular_dependency_is_a_cycle_error() {
        let deps = [info("a").required_before(["b"]), info("b").required_before(["a"])];
        match sort(&["a", "b"], &deps, None) {
            Err(LoadError::Cycle(c)) => {
                assert_eq!(c.unsorted, v(&["a", "b"]));
                assert!(c.to_string().starts_with("Graph has a cycle. Topological sorting is not possible."));
            }
            other => panic!("expected a cycle, got {other:?}"),
        }
    }

    async fn self_dependency_is_a_cycle_error() {
        let deps = [info("a").required_before(["a"])];
        assert!(matches!(sort(&["a"], &deps, None), Err(LoadError::Cycle(_))));
    }

    async fn no_one_of_option_present_errors() {
        let n = normalise("a", vec![Dependency::one_of(["b", "c"])]);
        assert_eq!(
            err(check_normalised("a", &["a"], &n)),
            "Missing at least one of the required dependencies - b, c"
        );
    }

    async fn before_after_conflict_is_a_cycle_error() {
        let deps = [info("a").required_before(["b"]).required_after(["b"])];
        assert!(matches!(sort(&["a", "b"], &deps, None), Err(LoadError::Cycle(_))));
    }

    // ----- getDependencyInfos -> normalise -------------------------------------

    async fn no_dependencies_yields_no_infos() {
        let n = normalise("a", vec![]);
        assert!(n.infos.is_empty() && n.one_of.is_empty());
    }

    async fn string_dependencies_become_trailing_required_before() {
        let n = normalise("a", vec!["b".into(), Dependency::one_of(["c", "d"])]);
        assert_eq!(n.infos, [info("a").required_before(["b"])]);
        assert_eq!(n.one_of, [v(&["c", "d"])]);
    }

    async fn module_name_defaults_to_slice() {
        let n = normalise("a", vec![Dependency::on_name("custom").required_before(["b"]).into()]);
        assert_eq!(n.infos, [Dependency::on_name("custom").module_name("a").required_before(["b"])]);
    }

    async fn explicit_module_name_is_kept() {
        let n = normalise("a", vec![info("other").required_before(["b"]).into()]);
        assert_eq!(n.infos[0].module_name.as_deref(), Some("other"));
    }
}
