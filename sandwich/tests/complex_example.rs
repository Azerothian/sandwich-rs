//! The README complex example, asserted line for line.
//!
//! Expected output note: the plan (and the sandwich 1.1.1 README) list
//! `[module2](NewEvents.Initialize)` second. That order cannot come out of
//! sandwich's own sort: for `module1:initialize` the only edge is
//! module3 → module2, so Kahn's FIFO queue starts as [module3, module1] and
//! module2 is only enqueued after module3. Upstream corrected its README to
//! the order below in v2 (commit 96422d5). The slices and the sort here match
//! sandwich exactly, so this test asserts the corrected order.

mod common;

use std::sync::{Arc, Mutex};

use sandwich::Jam;
use sw_module1::{Module1, Output};
use sw_module2::Module2;
use sw_module3::Module3;

const EXPECTED: &[&str] = &[
    "[module3](NewEvents.Initialize)",
    "[module1](NewEvents.Initialize) - start",
    "  [module3](NewEvents.RandomFunction) - prevResult start",
    "  [module1](NewEvents.RandomFunction) - prevResult module3",
    "  [module2](NewEvents.RandomFunction) - prevResult module1",
    "[module1](NewEvents.Initialize) - execute(NewEvents.RandomFunction) - result module2",
    "[module2](NewEvents.Initialize)",
];

dual! {
    async fn complex_example_output() {
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let l = lines.clone();
        let out: Output = Arc::new(move |line| l.lock().unwrap().push(line));
        let (loaf, report) = Jam::new("projectName")
            .slice(Module3::with_output(out.clone()))
            .slice(Module1::with_output(out.clone()))
            .slice(Module2::with_output(out))
            .load()
            .await
            .unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        loaf.start().await.unwrap();
        loaf.shutdown().await.unwrap();
        assert_eq!(*lines.lock().unwrap(), EXPECTED);
        assert_eq!(
            loaf.crumb(sw_module1::RANDOM_FUNCTION).unwrap(),
            common::v(&["module3", "module1", "module2"])
        );
    }
}

/// The compiled `complex` example prints exactly the expected lines.
#[test]
fn complex_example_binary_output() {
    if let Some(lines) = common::run_example("complex") {
        assert_eq!(lines, EXPECTED);
    }
}
