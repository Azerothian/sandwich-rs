//! Port of `__tests__/utils/chains.test.ts` and `__tests__/utils/waterfall.test.ts`
//! (sandwich 1.1.1, commit 223a80a).
//!
//! The chains live inside the `Loaf`, so these tests use a loaded `Loaf` with
//! no slices and its `push` / `unshift` / `clear` / `lock` API.
//!
//! `ignoreReturn` does not exist: an event where every handler gets the same
//! input and nothing flows through is a `Signal`. "execute with ignoreReturn
//! passes the start value to each function" is ported as `emit`; "condition -
//! no return passing" has no counterpart.
//!
//! Not applicable:
//! - every `sync` case (`sync` is dropped, plan §4.4), including "Cannot use
//!   sync with async functions";
//! - "condition rejects when the condition function throws": the predicate is
//!   a plain `FnMut(&T) -> bool` and cannot fail;
//! - "push accepts an array of functions": ported as two pushes;
//! - waterfall: "passes the current index", "undefined array defaults to
//!   empty", "non-array input is wrapped" (no Rust counterpart), and "break
//!   stops further iterations" (that is `condition`, tested here).

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::empty;
use sandwich::{Ctx, Error, Event, Loaf, Signal};

const TEST: Event<String> = Event::new("test");
const ONE: Event<String> = Event::new("one");
const TWO: Event<String> = Event::new("two");
const NUM: Event<i32> = Event::new("num");
const WITH_ARGS: Event<String, (i32, &'static str)> = Event::new("with-args");
const NOTIFY: Signal<String> = Signal::new("notify");

fn bind(l: &Loaf, ev: Event<String>, i: i32) {
    l.push(ev, "bind", move |_cx, s: String| async move {
        Ok(format!("{s}{i}"))
    })
    .unwrap();
}

dual! {
    async fn basic_execute() {
        let l = empty().await;
        bind(&l, TEST, 1);
        assert_eq!(l.execute(TEST, "answer".into(), ()).await.unwrap(), "answer1");
    }

    async fn condition() {
        let l = empty().await;
        for i in 0..10 {
            bind(&l, TEST, i);
        }
        let r = l.condition(TEST, |s: &String| s == "answer012345", "answer".into(), ()).await.unwrap();
        assert_eq!(r, "answer012345");
    }

    async fn execute_with_no_functions_returns_start() {
        assert_eq!(empty().await.execute(TEST, "start".into(), ()).await.unwrap(), "start");
    }

    async fn execute_pipes_in_push_order() {
        let l = empty().await;
        for i in 0..3 {
            bind(&l, TEST, i);
        }
        assert_eq!(l.execute(TEST, "answer".into(), ()).await.unwrap(), "answer012");
    }

    async fn execute_forwards_extra_arguments() {
        let l = empty().await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        for _ in 0..2 {
            let seen = seen.clone();
            l.push(WITH_ARGS, "seen", move |cx: Ctx<(i32, &'static str)>, o: String| {
                seen.lock().unwrap().push(*cx.args);
                async move { Ok(o) }
            })
            .unwrap();
        }
        l.execute(WITH_ARGS, "start".into(), (1, "two")).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), [(1, "two"), (1, "two")]);
    }

    async fn emit_gives_every_handler_the_same_args() {
        // TS: "execute with ignoreReturn passes the start value to each function"
        let l = empty().await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        for _ in 0..2 {
            let seen = seen.clone();
            l.push_signal(NOTIFY, "seen", move |cx: Ctx<String>| {
                seen.lock().unwrap().push((*cx.args).clone());
                async { Ok(()) }
            })
            .unwrap();
        }
        l.emit(NOTIFY, "start".into()).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), ["start", "start"]);
    }

    async fn push_two_functions() {
        let l = empty().await;
        bind(&l, TEST, 1);
        bind(&l, TEST, 2);
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a12");
    }

    async fn unshift_runs_before_pushed() {
        let l = empty().await;
        bind(&l, TEST, 1);
        l.unshift(TEST, "u", |_cx, s: String| async move { Ok(format!("{s}0")) }).unwrap();
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a01");
    }

    async fn unshift_creates_the_event() {
        let l = empty().await;
        l.unshift(TEST, "u", |_cx, s: String| async move { Ok(format!("{s}0")) }).unwrap();
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a0");
    }

    async fn all_runs_every_function_with_start() {
        let l = empty().await;
        l.push(TEST, "a", |_cx, o: String| async move { Ok(format!("{o}-a")) }).unwrap();
        l.push(TEST, "b", |_cx, o: String| async move { Ok(format!("{o}-b")) }).unwrap();
        assert_eq!(l.all(TEST, "s".into(), ()).await.unwrap(), ["s-a", "s-b"]);
    }

    async fn all_with_no_functions_is_empty() {
        assert!(empty().await.all(TEST, "s".into(), ()).await.unwrap().is_empty());
    }

    async fn condition_returns_final_value_when_never_matched() {
        let l = empty().await;
        for i in 0..3 {
            bind(&l, TEST, i);
        }
        let r = l.condition(TEST, |_: &String| false, "answer".into(), ()).await.unwrap();
        assert_eq!(r, "answer012");
    }

    async fn condition_with_no_functions_returns_start() {
        let r = empty().await.condition(TEST, |_: &String| true, "start".into(), ()).await.unwrap();
        assert_eq!(r, "start");
    }

    async fn clear_removes_all_functions() {
        let l = empty().await;
        bind(&l, TEST, 1);
        l.clear(TEST);
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a");
    }

    async fn unlock_re_enables_push() {
        let l = empty().await;
        l.lock(TEST);
        l.unlock(TEST);
        bind(&l, TEST, 1);
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a1");
    }

    async fn events_are_isolated() {
        let l = empty().await;
        bind(&l, ONE, 1);
        bind(&l, TWO, 2);
        assert_eq!(l.execute(ONE, "a".into(), ()).await.unwrap(), "a1");
        assert_eq!(l.execute(TWO, "a".into(), ()).await.unwrap(), "a2");
    }

    async fn execute_stops_when_a_function_fails() {
        let l = empty().await;
        let after = Arc::new(Mutex::new(false));
        l.push(TEST, "boom", |_cx, _s: String| async { Err(Error::msg("boom")) }).unwrap();
        let a = after.clone();
        l.push(TEST, "after", move |_cx, s: String| {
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
        let l = empty().await;
        l.push(TEST, "x", |_cx, _s: String| async {
            tokio::task::yield_now().await;
            Err(Error::msg("async boom"))
        })
        .unwrap();
        let e = l.execute(TEST, "a".into(), ()).await.unwrap_err();
        assert!(e.to_string().contains("async boom"));
    }

    async fn all_fails_when_any_function_fails() {
        let l = empty().await;
        l.push(TEST, "ok", |_cx, _s: String| async { Ok("ok".to_string()) }).unwrap();
        l.push(TEST, "bad", |_cx, _s: String| async { Err(Error::msg("boom")) }).unwrap();
        let e = l.all(TEST, "a".into(), ()).await.unwrap_err();
        assert!(e.to_string().contains("boom"));
    }

    async fn lock_prevents_push_and_unshift() {
        let l = empty().await;
        bind(&l, TEST, 1);
        l.lock(TEST);
        bind(&l, TEST, 2);
        l.unshift(TEST, "u", |_cx, s: String| async move { Ok(format!("{s}0")) }).unwrap();
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a1");
    }

    async fn lock_prevents_clear() {
        let l = empty().await;
        bind(&l, TEST, 1);
        l.lock(TEST);
        l.clear(TEST);
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a1");
    }

    async fn lock_on_new_event_prevents_creation() {
        let l = empty().await;
        l.lock(TEST);
        bind(&l, TEST, 1);
        assert_eq!(l.handler_count(TEST), 0);
        assert_eq!(l.execute(TEST, "a".into(), ()).await.unwrap(), "a");
    }

    // ----- waterfall.test.ts, as `execute` ----------------------------------------

    async fn waterfall_passes_previous_value() {
        let l = empty().await;
        for n in [1, 2, 3] {
            l.push(NUM, "add", move |_cx, prev: i32| async move { Ok(prev + n) }).unwrap();
        }
        assert_eq!(l.execute(NUM, 0, ()).await.unwrap(), 6);
    }

    async fn waterfall_runs_async_functions_sequentially() {
        let l = empty().await;
        let order = Arc::new(Mutex::new(Vec::new()));
        for delay in [30u64, 10, 0] {
            let order = order.clone();
            l.push(NUM, "delay", move |_cx, v: i32| {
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
        assert_eq!(empty().await.execute(NUM, 7, ()).await.unwrap(), 7);
    }

    async fn waterfall_stops_iterating_on_error() {
        let l = empty().await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        for n in [1, 2, 3] {
            let seen = seen.clone();
            l.push(NUM, "f", move |_cx, v: i32| {
                seen.lock().unwrap().push(n);
                async move { if n == 2 { Err(Error::msg("boom")) } else { Ok(v) } }
            })
            .unwrap();
        }
        assert!(l.execute(NUM, 0, ()).await.unwrap_err().to_string().contains("boom"));
        assert_eq!(*seen.lock().unwrap(), [1, 2]);
    }

    async fn push_with_conflicting_type_is_rejected() {
        let l = empty().await;
        bind(&l, TEST, 1);
        const SAME_NAME: Event<i32> = Event::new("test");
        let e = l.push(SAME_NAME, "x", |_cx, v: i32| async move { Ok(v) }).unwrap_err();
        assert!(matches!(e, Error::EventTypeMismatch { event: "test", .. }));
        // a signal with the same name is another key type too
        const AS_SIGNAL: Signal = Signal::new("test");
        assert!(matches!(l.emit(AS_SIGNAL, ()).await, Err(Error::EventTypeMismatch { .. })));
    }
}
