//! The `app` example (cross-slice access and app-provided config), asserted
//! line for line.

mod common;

#[test]
fn app_example_output() {
    let Some(lines) = common::run_example("app") else {
        return;
    };
    assert_eq!(
        lines,
        [
            // INITIALIZE: Users reads AppConfig from the Jam context
            "[users] limit 3 (from AppConfig), seeded alice, bob",
            // READY: Greeter reaches Users directly with loaf.get::<Users>()
            "[greeter] Hello, alice!",
            "[greeter] Hello, bob!",
            // Users emits USER_ADDED; Greeter reacts, Audit counts
            "[greeter] welcome, dave!",
            // the limit from AppConfig is enforced inside Users
            "[greeter] could not add eve: user limit (3) reached",
            // main reads a slice after start()
            "[main] users: alice, bob, dave",
            // SHUTDOWN in reverse dependency order: dependents first
            "[audit] saw 1 new user(s)",
            "[users] shutting down with 3 users",
        ]
    );
}
