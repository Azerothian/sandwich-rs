//! Port of `__tests__/utils/chains.test.ts` and `__tests__/utils/waterfall.test.ts`
//! (sandwich 1.1.1, commit 223a80a).
//!
//! The chains live inside the `Loaf`, so these tests use a `Loaf` with no
//! slices and its `push` / `unshift` / `clear` / `lock` API.
//!
//! Not applicable:
//! - every `sync` case (`sync` is dropped: an async engine has nothing to be
//!   synchronous against, plan §4.4), including "Cannot use sync with async
//!   functions";
//! - "condition rejects when the condition function throws": the predicate is
//!   a plain `FnMut(&T) -> bool` and cannot fail;
//! - "push accepts an array of functions": ported as two pushes;
//! - waterfall: "passes the current index", "undefined array defaults to
//!   empty", "non-array input is wrapped" (no Rust counterpart), and "break
//!   stops further iterations" (that is `condition`, tested here).

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sandwich::{ChainOptions, Error, Event, Jam, Loaf};

const TEST: Event<String> = Event::new("test");
const ONE: Event<String> = Event::new("one");
const TWO: Event<String> = Event::new("two");
const NUM: Event<i32> = Event::new("num");
const WITH_ARGS: Event<String, (i32, &'static str)> = Event::new("with-args");

fn loaf() -> Loaf {
    Loaf::new(Jam::new("chains"))
}

fn bind(l: &Loaf, ev: Event<String>, i: i32) {
    l.push(ev, "bind", move |_l, s: String, _| async move {
        Ok(format!("{s}{i}"))
    })
    .unwrap();
}

fn ignore_return(l: &Loaf, ev: Event<String>) {
    l.set_options(
        ev,
        ChainOptions {
            ignore_return: true,
        },
    );
}

dual! {
    async fn basic_execute() {
        let l = loaf();
        bind(&l, TEST, 1);
        assert_eq!(l.execute(TEST, "answer".into(), ()).await.unwrap(), "answer1");
    }

    async fn condition() {
        let l = loaf();
        for i in 0..10 {
            bind(&l, TEST, i);
        }
        let r = l.condition(TEST, |s: &String| s == "answer012345", "answer".into(), ()).await.unwrap();
        assert_eq!(r, "answer012345");
    }

    async fn condition_no_return_passing() {
        let l = loaf();
        ignore_return(&l, TEST);
        for i in 0..10 {
            bind(&l, TEST, i);
        }
        let r = l.condition(TEST, |s: &String| s == "answer5", "answer".into(), ()).await.unwrap();
        assert_eq!(r, "answer5");
    }

    async fn execute_with_no_functions_returns_start() {
        assert_eq!(loaf().execute(TEST, "start".into(), ()).await.unwrap(), "start");
    }

    async fn execute_pipes_in_push_order() {
        let l = loaf();
        for i in 0..3 {
            bind(&l, TEST, i);
        }
        assert_eq!(l.execute(TEST, "answer".into(), ()).await.unwrap(), "answer012");
    }

    async fn execute_forwards_extra_arguments() {
        let l = loaf();
        let seen = Arc::new(Mutex::new(Vec::new()));
        for _ in 0..2 {
            let seen = seen.clone();
            l.push(WITH_ARGS, "seen", move |_l, o: String, a: Arc<(i32, &'static str)>| {
                seen.lock().unwrap().push(*a);
                async move { Ok(o) }
            })
            .unwrap();
        }
        l.execute(WITH_ARGS, "start".into(), (1, "two")).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), [(1, "two"), (1, "two")]);
    }

    async fn execute_with_ignore_return_passes_start() {
        let l = loaf();
        ignore_return(&l, TEST);
        let seen = Arc::new(Mutex::new(Vec::new()));
        for out in ["changed", "changed again"] {
            let seen = seen.clone();
            l.push(TEST, "seen", move |_l, o: String, _| {
                seen.lock().unwrap().push(o);
                async move { Ok(out.to_string()) }
            })
            .unwrap();
        }
        assert_eq!(l.execute(TEST, "start".into(), ()).await.unwrap(), "start");
        assert_eq!(*seen.lock().unwrap(), ["start", "start"]);
    }

    async fn push_two_functions() {
        let l = loaf();
        bind(&l, TEST, 1);
        bind(&l, TEST, 2);
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a12");
    }

    async fn unshift_runs_before_pushed() {
        let l = loaf();
        bind(&l, TEST, 1);
        l.unshift(TEST, "u", |_l, s: String, _| async move { Ok(format!("{s}0")) }).unwrap();
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a01");
    }

    async fn unshift_creates_the_event() {
        let l = loaf();
        l.unshift(TEST, "u", |_l, s: String, _| async move { Ok(format!("{s}0")) }).unwrap();
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a0");
    }

    async fn all_runs_every_function_with_start() {
        let l = loaf();
        l.push(TEST, "a", |_l, o: String, _| async move { Ok(format!("{o}-a")) }).unwrap();
        l.push(TEST, "b", |_l, o: String, _| async move { Ok(format!("{o}-b")) }).unwrap();
        assert_eq!(l.all(TEST, "s".into(), ()).await.unwrap(), ["s-a", "s-b"]);
    }

    async fn all_with_no_functions_is_empty() {
        assert!(loaf().all(TEST, "s".into(), ()).await.unwrap().is_empty());
    }

    async fn condition_returns_final_value_when_never_matched() {
        let l = loaf();
        for i in 0..3 {
            bind(&l, TEST, i);
        }
        let r = l.condition(TEST, |_: &String| false, "answer".into(), ()).await.unwrap();
        assert_eq!(r, "answer012");
    }

    async fn condition_with_no_functions_returns_start() {
        let r = loaf().condition(TEST, |_: &String| true, "start".into(), ()).await.unwrap();
        assert_eq!(r, "start");
    }

    async fn clear_removes_all_functions() {
        let l = loaf();
        bind(&l, TEST, 1);
        l.clear(TEST);
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a");
    }

    async fn unlock_re_enables_push() {
        let l = loaf();
        l.lock(TEST);
        l.unlock(TEST);
        bind(&l, TEST, 1);
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a1");
    }

    async fn events_are_isolated() {
        let l = loaf();
        bind(&l, ONE, 1);
        bind(&l, TWO, 2);
        assert_eq!(l.execute(ONE, "a".into(), ()).await.unwrap(), "a1");
        assert_eq!(l.execute(TWO, "a".into(), ()).await.unwrap(), "a2");
    }

    async fn execute_stops_when_a_function_fails() {
        let l = loaf();
        let after = Arc::new(Mutex::new(false));
        l.push(TEST, "boom", |_l, _s: String, _| async { Err(Error::msg("boom")) }).unwrap();
        let a = after.clone();
        l.push(TEST, "after", move |_l, s: String, _| {
            *a.lock().unwrap() = true;
            async move { Ok(s) }
        })
        .unwrap();
        let e = l.execute(TEST, "a".into(), ()).await.unwrap_err();
        assert_eq!(e.source_error().unwrap().to_string(), "boom");
        assert!(matches!(e, Error::Handler { event: "test", ref slice, .. } if slice == "boom"));
        assert!(!*after.lock().unwrap());
    }

    async fn execute_fails_when_an_async_function_fails() {
        let l = loaf();
        l.push(TEST, "x", |_l, _s: String, _| async {
            tokio::task::yield_now().await;
            Err(Error::msg("async boom"))
        })
        .unwrap();
        let e = l.execute(TEST, "a".into(), ()).await.unwrap_err();
        assert!(e.to_string().contains("async boom"));
    }

    async fn all_fails_when_any_function_fails() {
        let l = loaf();
        l.push(TEST, "ok", |_l, _s: String, _| async { Ok("ok".to_string()) }).unwrap();
        l.push(TEST, "bad", |_l, _s: String, _| async { Err(Error::msg("boom")) }).unwrap();
        let e = l.all(TEST, "a".into(), ()).await.unwrap_err();
        assert!(e.to_string().contains("boom"));
    }

    async fn lock_prevents_push_and_unshift() {
        let l = loaf();
        bind(&l, TEST, 1);
        l.lock(TEST);
        bind(&l, TEST, 2);
        l.unshift(TEST, "u", |_l, s: String, _| async move { Ok(format!("{s}0")) }).unwrap();
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a1");
    }

    async fn lock_prevents_clear() {
        let l = loaf();
        bind(&l, TEST, 1);
        l.lock(TEST);
        l.clear(TEST);
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a1");
    }

    async fn lock_on_new_event_prevents_creation() {
        let l = loaf();
        l.lock(TEST);
        bind(&l, TEST, 1);
        assert_eq!(l.handler_count(TEST), 0);
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a");
    }

    // ----- waterfall.test.ts, as `execute` ----------------------------------------

    async fn waterfall_passes_previous_value() {
        let l = loaf();
        for n in [1, 2, 3] {
            l.push(NUM, "add", move |_l, prev: i32, _| async move { Ok(prev + n) }).unwrap();
        }
        assert_eq!(l.execute(NUM, 0, ()).await.unwrap(), 6);
    }

    async fn waterfall_runs_async_functions_sequentially() {
        let l = loaf();
        let order = Arc::new(Mutex::new(Vec::new()));
        for delay in [30u64, 10, 0] {
            let order = order.clone();
            l.push(NUM, "delay", move |_l, v: i32, _| {
                let order = order.clone();
                async move {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    order.lock().unwrap().push(format!("done-{delay}"));
                    Ok(v)
                }
            })
            .unwrap();
        }
        l.execute(NUM, 0, ()).await.unwrap();
        assert_eq!(*order.lock().unwrap(), ["done-30", "done-10", "done-0"]);
    }

    async fn waterfall_empty_returns_start() {
        assert_eq!(loaf().execute(NUM, 7, ()).await.unwrap(), 7);
    }

    async fn waterfall_stops_iterating_on_error() {
        let l = loaf();
        let seen = Arc::new(Mutex::new(Vec::new()));
        for n in [1, 2, 3] {
            let seen = seen.clone();
            l.push(NUM, "f", move |_l, v: i32, _| {
                seen.lock().unwrap().push(n);
                async move { if n == 2 { Err(Error::msg("boom")) } else { Ok(v) } }
            })
            .unwrap();
        }
        assert!(l.execute(NUM, 0, ()).await.unwrap_err().to_string().contains("boom"));
        assert_eq!(*seen.lock().unwrap(), [1, 2]);
    }

    async fn push_with_conflicting_type_is_rejected() {
        let l = loaf();
        bind(&l, TEST, 1);
        const SAME_NAME: Event<i32> = Event::new("test");
        let e = l.push(SAME_NAME, "x", |_l, v: i32, _| async move { Ok(v) }).unwrap_err();
        assert!(matches!(e, Error::EventTypeMismatch { event: "test", .. }));
    }
}
