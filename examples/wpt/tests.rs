use super::*;

fn bundled() -> Suite {
    Suite::new(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/wpt")).unwrap()
}

#[test]
fn default_loads_all_official_tests() {
    let opt = Options::parse(&[]).unwrap();
    assert!(opt.root.ends_with(".local/wpt"));
    assert_eq!(opt.selector, "all");
    assert_eq!(opt.limit, usize::MAX);
}

#[test]
fn cli_validates_options() {
    let args =
        |s: &str| Options::parse(&s.split_whitespace().map(String::from).collect::<Vec<_>>());
    let opt = args("dom --limit 3 --timeout-ms 50 --filter nodes --list").unwrap();
    assert_eq!(opt.selector, "dom");
    assert_eq!(opt.limit, 3);
    assert_eq!(opt.timeout, Some(Duration::from_millis(50)));
    assert!(opt.list);
    for s in [
        "css dom",
        "--limit 0",
        "--timeout-ms 0",
        "--root",
        "--unknown",
    ] {
        assert!(args(s).is_err(), "{s}");
    }
}

#[test]
fn discovery_is_sorted_and_excludes_support_files() {
    let suite = bundled();
    let cases = suite.discover("css", "aspect-ratio", usize::MAX).unwrap();
    assert_eq!(cases.len(), 2);
    assert!(cases[0].ends_with("flex-aspect-ratio-056.html"));
    assert!(cases[1].ends_with("grid-aspect-ratio-043.html"));
    assert_eq!(suite.discover(&cases[0], "", 1).unwrap(), cases[..1]);
    assert_eq!(
        suite.discover("css", "aspect-ratio", 1).unwrap(),
        cases[..1]
    );
    assert!(suite.discover("all", "missing-test-123", 1).is_err());
}

#[test]
fn resources_stay_below_the_checkout_root() {
    let suite = bundled();
    let page = suite.url("dom/nodes/Element-remove.html").unwrap();
    assert!(
        suite
            .read(&page.join("ChildNode-remove.js?x").unwrap())
            .is_ok()
    );
    assert_eq!(
        suite
            .read(&page.join("data:,hello%20world").unwrap())
            .unwrap(),
        b"hello world"
    );
    assert!(suite.discover("../", "", 1).is_err());
    for path in [
        "file:///LICENSE.md",
        "//other.test/LICENSE.md",
        "/..%2F..%2FCargo.toml",
        "/..%5C..%5CCargo.toml",
    ] {
        assert!(suite.read(&page.join(path).unwrap()).is_err(), "{path}");
    }
}

#[test]
fn window_wrapper_honors_metadata() {
    let url = "http://web-platform.test:8000/test.any.js".parse().unwrap();
    let html = page::window_page(
        &url,
        "// META: global=window,worker\n// META: script=helper.js",
    )
    .unwrap();
    assert!(html.find("testharness.js").unwrap() < html.find("helper.js").unwrap());
    assert!(html.find("helper.js").unwrap() < html.find("/test.any.js").unwrap());
    assert!(page::window_page(&url, "// META: global=worker").is_none());
    assert!(page::window_page(&url, "// META: variant=?alt").is_none());
}

#[test]
fn harness_and_subtest_codes_are_distinct() {
    for (harness, code, expected) in [
        (0, 0, Status::Pass),
        (0, 1, Status::Fail),
        (0, 2, Status::Timeout),
        (0, 3, Status::Fail),
        (0, 4, Status::Skip),
        (1, 0, Status::Error),
        (2, 1, Status::Timeout),
        (3, 0, Status::Skip),
    ] {
        let result = serde_json::json!({"status":harness,"tests":[["test",code,null]]});
        assert_eq!(
            Outcome::from_callback(&result.to_string()).unwrap().status,
            expected
        );
    }
    assert!(Outcome::from_callback(r#"{"status":0,"tests":[]}"#).is_err());
    assert!(Outcome::from_callback(r#"{"status":0,"tests":[["test",9,null]]}"#).is_err());
}

#[test]
fn report_keeps_pages_separate_from_subtests() {
    let mut r = Report::default();
    for (id, outcome) in [
        ("css/optional.html", Outcome::new(Status::Skip, "optional")),
        ("css/green.html", Outcome::new(Status::Pass, "match")),
        (
            "dom/test.html",
            Outcome::from_callback(r#"{"status":0,"tests":[["a",0,null],["b",1,"failure"]]}"#)
                .unwrap(),
        ),
    ] {
        r.record(Entry {
            test: id.into(),
            duration_ms: 0,
            outcome,
        });
        assert_eq!(r.summary.success(), r.summary.total == 2);
    }
    let json = serde_json::to_value(r).unwrap();
    assert_eq!(json["summary"]["total"], 3);
    assert_eq!(json["suites"]["css"]["pass"], 1);
    assert_eq!(json["subtests"]["total"], 2);
    assert_eq!(json["results"][2]["subtests"][1]["message"], "failure");
}

// Use the test executable as a disposable child so a JS hang or crash cannot
// block cargo test. Only the child sees this environment variable.
fn fixture(name: &str, millis: u64) -> Outcome {
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.args(["--exact", "tests::fixture_child", "--nocapture"])
        .env("ORINIUM_WPT_FIXTURE", name);
    supervise(cmd, Duration::from_millis(millis)).unwrap()
}

#[test]
fn fixture_child() {
    let Ok(name) = env::var("ORINIUM_WPT_FIXTURE") else {
        return;
    };
    match name.as_str() {
        "hang" => thread::sleep(Duration::from_secs(30)),
        "crash" => std::process::exit(101),
        "harness" => {
            let suite = bundled();
            let html = r#"<!doctype html><title>Harness</title>
                <script src="/resources/testharness.js"></script>
                <script src="/resources/testharnessreport.js"></script>
                <script>
                test(function() { assert_equals(1, 2); }, "intended failure");
                async_test(function(t) {
                  setTimeout(t.step_func_done(function() { assert_true(true); }), 20);
                }, "timer");
                promise_test(function() { return Promise.resolve(1); }, "promise");
                </script>"#;
            let view = page::load(
                &"http://web-platform.test:8000/test.html".parse().unwrap(),
                html.into(),
            );
            let outcome = page::harness(&suite, view).unwrap();
            println!("\n{MARKER}{}", serde_json::to_string(&outcome).unwrap());
        }
        _ => panic!("unknown test fixture"),
    }
}

#[test]
fn a_hang_and_a_crash_cannot_block_the_next_test() {
    assert_eq!(fixture("hang", 100).status, Status::Timeout);
    assert_eq!(fixture("crash", 10000).status, Status::Crash);
    let result = fixture("harness", 15000);
    assert_eq!(result.status, Status::Fail);
    assert_eq!(result.subtests.len(), 3);
    assert_eq!(result.subtests[0].status, Status::Fail);
    assert_eq!(result.subtests[1].status, Status::Pass);
    assert_eq!(result.subtests[2].status, Status::Pass);
}
