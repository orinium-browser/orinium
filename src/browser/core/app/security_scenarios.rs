//! Headless integration checks. Use the browser event loop, not direct calls
//! to the policy helpers. Only the OS window and child process are omitted.

use super::*;
use crate::browser::core::Tab;
use crate::platform::network::{
    AsyncNetworkCore, NetworkCommand, NetworkConfig, NetworkMessage, SharedNetState,
};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(10);
const BODY: &str = "fixture-body";
const READ: &str = "read:fixture-body";
const DENIED: &str = "rejected:Cross-origin response blocked by CORS policy";

#[derive(Clone, Copy)]
enum Target<'a> {
    SameOrigin,
    OtherOrigin,
    Redirect,
    Immediate(&'a str),
}

enum Api {
    Fetch,
    Xhr,
}

fn result(node: &Value) -> Option<&str> {
    if let Some(attrs) = node["attributes"].as_array() {
        for attr in attrs {
            if attr[0] == "data-audit" {
                return attr[1].as_str();
            }
        }
    }
    node["children"].as_array()?.iter().find_map(result)
}

// Process one HTTP request if available. Neither a failed connection nor a
// server that never saw the request can count as a successful policy denial.
fn serve(listener: &TcpListener, path: &str, origin: Option<&str>, response: &str) -> bool {
    let (mut stream, _) = match listener.accept() {
        Ok(pair) => pair,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return false,
        Err(e) => panic!("accept: {e}"),
    };
    // Accepted streams can inherit the listener's nonblocking mode on Windows.
    stream.set_nonblocking(false).unwrap();
    let timeout = Some(Duration::from_secs(2));
    stream.set_read_timeout(timeout).unwrap();
    stream.set_write_timeout(timeout).unwrap();
    let mut lines = BufReader::new(&stream).lines();
    assert_eq!(
        lines.next().unwrap().unwrap(),
        format!("GET {path} HTTP/1.1")
    );
    let mut origins = Vec::new();
    for line in lines {
        let line = line.unwrap();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("origin") {
            origins.push(value.trim().to_string());
        }
    }
    if let Some(expected) = origin {
        assert_eq!(origins, [expected]);
    }
    stream.write_all(response.as_bytes()).unwrap();
    true
}

fn ok(headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    )
}

fn check(api: Api, target: Target<'_>, headers: &str, expected: &str) {
    let page = TcpListener::bind("127.0.0.1:0").unwrap();
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    page.set_nonblocking(true).unwrap();
    other.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", page.local_addr().unwrap());
    let document = format!("{origin}/index.html");
    let remote = format!("http://{}/body", other.local_addr().unwrap());
    let url = match target {
        Target::SameOrigin => format!("{origin}/body"),
        Target::OtherOrigin => remote.clone(),
        Target::Redirect => format!("{origin}/redirect"),
        Target::Immediate(url) => url.to_owned(),
    };
    let html = include_str!("security_scenarios.html")
        .replace(
            "USE_XHR",
            if matches!(api, Api::Xhr) {
                "true"
            } else {
                "false"
            },
        )
        .replace("FETCH_URL", &serde_json::to_string(&url).unwrap());
    let index = ok("Content-Type: text/html\r\n", &html);
    let body = ok(&headers.replace("PAGE_ORIGIN", &origin), BODY);
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nLocation: {remote}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );

    let mut requests = vec![(document.clone(), document.clone())];
    match target {
        Target::Immediate(_) => {}
        Target::Redirect => requests.push((url.clone(), remote)),
        _ => requests.push((url.clone(), url.clone())),
    }
    let (network, worker) = start_network(requests);
    let mut tab = Tab::default();
    tab.navigate(Url::parse(&document).unwrap());
    let window = WindowId::from(0u64);
    let mut app = BrowserApp {
        windows: HashMap::from([(window, BrowserUi::with_tab(tab))]),
        default_window_size: (800, 600),
        default_window_title: String::new(),
        network: BrowserResourceLoader::with_network(network),
        pending_fetches: PendingFetches::new(),
        default_ui: None,
    };
    let started = Instant::now();
    let mut served_page = false;
    let mut served_redirect = false;
    let mut served_body = false;
    loop {
        app.tick(window);
        if !served_page {
            served_page = serve(&page, "/index.html", None, &index);
        } else if matches!(target, Target::Redirect) && !served_redirect {
            served_redirect = serve(&page, "/redirect", None, &redirect);
        } else if !served_body && !matches!(target, Target::Immediate(_)) {
            let server = if matches!(target, Target::SameOrigin) {
                &page
            } else {
                &other
            };
            // Only cross-origin requests require an Origin header here.
            let initiator = matches!(target, Target::OtherOrigin).then_some(origin.as_str());
            served_body = serve(server, "/body", initiator, &body);
        }
        let tab = app
            .windows
            .get_mut(&window)
            .unwrap()
            .active_tab_mut()
            .unwrap();
        assert_eq!(tab.document_url().unwrap().as_str(), document);
        if let Ok(dom) = tab.inspect("getDocument", "{}")
            && let Some(observed) = result(&dom)
        {
            assert_eq!(observed, expected, "JavaScript outcome for {url}");
            assert!(served_page);
            assert_eq!(served_redirect, matches!(target, Target::Redirect));
            assert_eq!(served_body, !matches!(target, Target::Immediate(_)));
            break;
        }
        assert!(
            started.elapsed() < LIMIT,
            "no JS result for {url}, page={served_page}, redirect={served_redirect}, body={served_body}"
        );
        thread::sleep(Duration::from_millis(2));
    }
    worker.join().unwrap();
}

fn start_network(requests: Vec<(String, String)>) -> (NetworkCore, thread::JoinHandle<()>) {
    let (network, commands, responses) = NetworkCore::test_channels();
    // The usual network driver runs on a thread with fresh state per case.
    // Restrict the fixture to the exact loopback requests it expects.
    let worker = thread::spawn(move || {
        let state = Arc::new(SharedNetState::new());
        state.set_network_config(NetworkConfig {
            read_timeout: Duration::from_secs(3),
            connect_timeout: Duration::from_secs(3),
            ..Default::default()
        });
        for (expected_url, final_url) in requests {
            let NetworkCommand::Fetch { request, msg_id } =
                commands.try_recv_timeout(LIMIT).unwrap()
            else {
                panic!("unexpected network command");
            };
            assert_eq!(request.url, expected_url);
            // Like separate network pool workers, share state but keep each
            // transaction's connection pool local to its driver.
            let core = AsyncNetworkCore::new(Arc::clone(&state));
            let response = core
                .fetch_request_blocking(&request)
                .expect("loopback HTTP");
            assert_eq!(response.status.as_u16(), 200);
            assert_eq!(response.url, final_url);
            responses
                .send(NetworkMessage {
                    msg_id,
                    response: Ok(response),
                })
                .unwrap();
        }
    });

    (network, worker)
}

#[test]
fn same_origin_body_is_readable() {
    check(Api::Fetch, Target::SameOrigin, "", READ);
}

#[test]
fn cors_matching_origin_allows_read() {
    check(
        Api::Fetch,
        Target::OtherOrigin,
        "Access-Control-Allow-Origin: PAGE_ORIGIN\r\n",
        READ,
    );
}

#[test]
fn cors_missing_origin_rejects_read() {
    check(Api::Fetch, Target::OtherOrigin, "", DENIED);
}

#[test]
fn cors_mismatched_origin_rejects_read() {
    check(
        Api::Fetch,
        Target::OtherOrigin,
        "Access-Control-Allow-Origin: https://other.test\r\n",
        DENIED,
    );
}

#[test]
fn cors_exposes_only_allowed_response_headers() {
    check(
        Api::Fetch,
        Target::OtherOrigin,
        concat!(
            "Access-Control-Allow-Origin: PAGE_ORIGIN\r\n",
            "Access-Control-Expose-Headers: X-Visible, Set-Cookie\r\n",
            "X-Visible: public\r\nX-Hidden: private\r\n",
            "Set-Cookie: fixture=1\r\n",
        ),
        "read:fixture-body|public|null|null",
    );
}

#[test]
fn redirect_requires_cors_at_final_origin() {
    check(Api::Fetch, Target::Redirect, "", DENIED);
}

#[test]
fn redirect_allows_read_with_cors_at_final_origin() {
    check(
        Api::Fetch,
        Target::Redirect,
        "Access-Control-Allow-Origin: PAGE_ORIGIN\r\n",
        "redirected:fixture-body",
    );
}

#[test]
fn xhr_matching_origin_allows_read() {
    check(
        Api::Xhr,
        Target::OtherOrigin,
        "Access-Control-Allow-Origin: PAGE_ORIGIN\r\n",
        READ,
    );
}

#[test]
fn xhr_missing_origin_rejects_and_hides_body() {
    check(Api::Xhr, Target::OtherOrigin, "", &format!("{DENIED}|0|"));
}

#[test]
fn web_page_can_read_data_url() {
    check(
        Api::Fetch,
        Target::Immediate("data:text/plain,fixture-body"),
        "",
        READ,
    );
}

fn check_scheme_denied(url: &str) {
    check(
        Api::Fetch,
        Target::Immediate(url),
        "",
        &format!(
            "rejected:Blocked request for {url}: the requesting page is not allowed to access this scheme"
        ),
    );
}

#[test]
fn web_page_cannot_read_file_url() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(file!())
        .with_extension("html");
    assert!(fixture.is_file());
    check_scheme_denied(Url::from_file_path(fixture).unwrap().as_str());
}

#[test]
fn web_page_cannot_read_internal_resource() {
    check_scheme_denied("resource:///test/test.html");
}
