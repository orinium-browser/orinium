//! Headless integration checks. Use the browser event loop, not direct calls
//! to the policy helpers. Only the OS window and child process are omitted.

use super::*;
use crate::browser::core::Tab;
use crate::platform::network::{
    AsyncNetworkCore, NetworkCommand, NetworkConfig, NetworkMessage, SharedNetState,
};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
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
fn accept(listener: &TcpListener) -> Option<TcpStream> {
    let (stream, _) = match listener.accept() {
        Ok(pair) => pair,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return None,
        Err(e) => panic!("accept: {e}"),
    };
    // Accepted streams can inherit the listener's nonblocking mode on Windows.
    stream.set_nonblocking(false).unwrap();
    let timeout = Some(Duration::from_secs(2));
    stream.set_read_timeout(timeout).unwrap();
    stream.set_write_timeout(timeout).unwrap();
    Some(stream)
}

fn serve(
    listener: &TcpListener,
    path: &str,
    origin: Option<&str>,
    cookie: Option<&str>,
    response: &str,
) -> bool {
    let Some(mut stream) = accept(listener) else {
        return false;
    };
    let mut lines = BufReader::new(&stream).lines();
    assert_eq!(
        lines.next().unwrap().unwrap(),
        format!("GET {path} HTTP/1.1")
    );
    let mut origins = Vec::new();
    let mut cookies = Vec::new();
    for line in lines {
        let line = line.unwrap();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("cookie") {
            cookies.push(value.trim().to_owned());
        }
        if name.eq_ignore_ascii_case("origin") {
            origins.push(value.trim().to_string());
        }
    }
    if let Some(expected) = origin {
        assert_eq!(origins, [expected]);
    }
    assert_eq!(cookies, cookie.into_iter().collect::<Vec<_>>());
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
    let index = ok(
        "Content-Type: text/html\r\nSet-Cookie: fixture=1; HttpOnly; Path=/\r\n",
        &html,
    );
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
    let (mut app, window) = open_tab(&document, network);
    let started = Instant::now();
    let mut served_page = false;
    let mut served_redirect = false;
    let mut served_body = false;
    loop {
        app.tick(window);
        if !served_page {
            served_page = serve(&page, "/index.html", None, None, &index);
        } else if matches!(target, Target::Redirect) && !served_redirect {
            served_redirect = serve(&page, "/redirect", None, Some("fixture=1"), &redirect);
        } else if !served_body && !matches!(target, Target::Immediate(_)) {
            let server = if matches!(target, Target::SameOrigin) {
                &page
            } else {
                &other
            };
            // Only cross-origin requests require an Origin header here.
            let initiator = matches!(target, Target::OtherOrigin).then_some(origin.as_str());
            let cookie = matches!(target, Target::SameOrigin).then_some("fixture=1");
            served_body = serve(server, "/body", initiator, cookie, &body);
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

fn open_tab(document: &str, network: NetworkCore) -> (BrowserApp, WindowId) {
    let mut tab = Tab::default();
    tab.navigate(Url::parse(document).unwrap());
    let window = WindowId::from(0u64);
    let app = BrowserApp {
        windows: HashMap::from([(window, BrowserUi::with_tab(tab))]),
        default_window_size: (800, 600),
        default_window_title: String::new(),
        network: BrowserResourceLoader::with_network(network),
        pending_fetches: PendingFetches::new(),
        default_ui: None,
    };
    (app, window)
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
        let core = AsyncNetworkCore::new(state);
        for (expected_url, final_url) in requests {
            let NetworkCommand::Fetch { request, msg_id } =
                commands.try_recv_timeout(LIMIT).unwrap()
            else {
                panic!("unexpected network command");
            };
            assert_eq!(request.url, expected_url);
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

/// A page creates a draft, follows a 303, then reads JSON relative to the new
/// document. Validate the requests at the socket as well as the DOM outcome.
#[test]
fn form_post_redirect_and_feed_share_only_first_party_session() {
    let site = TcpListener::bind("127.0.0.1:0").unwrap();
    site.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", site.local_addr().unwrap());
    let document = format!("{origin}/new");
    let final_url = format!("{origin}/draft/1");
    let (network, worker) = start_network(vec![
        (document.clone(), document.clone()),
        (format!("{origin}/create"), final_url.clone()),
        (
            format!("{origin}/draft/public"),
            format!("{origin}/draft/public"),
        ),
        (
            format!("{origin}/draft/feed"),
            format!("{origin}/draft/feed"),
        ),
    ]);
    let (mut app, window) = open_tab(&document, network);
    let index = ok(
        "Content-Type: text/html\r\nSet-Cookie: sid=one; Path=/; HttpOnly\r\n",
        r#"
        <form method="post" action="/create">
          <input type="hidden" name="draft" value="yes">
          <input id="title" name="title">
          <textarea name="body">a&amp;b</textarea>
          <input type="checkbox" name="unused">
          <input disabled name="disabled" value="ignored">
          <button id="send" name="mode" value="draft">Create</button>
        </form>
        <script>
          document.getElementById("title").value = "日本 ABC";
          document.getElementById("send").click();
        </script>"#,
    );
    let detail = ok(
        "Content-Type: text/html\r\n",
        r#"
        <div id="result"></div>
        <script>
          const request = new Request("public", {credentials: "omit"});
          fetch(request).then(() => fetch("feed")).then(r => r.json()).then(data => {
            document.getElementById("result").setAttribute("data-audit", data.items[0].text + "|" + document.cookie);
          });
        </script>"#,
    );
    let steps = [
        ("GET /new", None, index),
        ("POST /create", Some("sid=one"), "HTTP/1.1 303 See Other\r\nLocation: /draft/1\r\nSet-Cookie: sid=two; Path=/; HttpOnly\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".into()),
        ("GET /draft/1", Some("sid=two"), detail),
        ("GET /draft/public", None, ok("", "public")),
        ("GET /draft/feed", Some("sid=two"), ok("Content-Type: application/json\r\n", r#"{"items":[{"text":"読めました"}]}"#)),
    ];
    let mut done = 0;
    let started = Instant::now();
    loop {
        app.tick(window);
        if let Some(mut stream) = accept(&site) {
            let (line, cookie, response) = &steps[done];
            let mut reader = BufReader::new(&stream);
            let mut lines = (&mut reader).lines();
            assert_eq!(lines.next().unwrap().unwrap(), format!("{line} HTTP/1.1"));
            let mut headers = HashMap::new();
            for line in lines {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                let (key, value) = line.split_once(':').unwrap();
                assert!(
                    headers
                        .insert(key.to_ascii_lowercase(), value.trim().to_owned())
                        .is_none()
                );
            }
            assert_eq!(headers.get("cookie").map(String::as_str), *cookie, "{line}");
            if *line == "POST /create" {
                assert_eq!(headers["content-type"], "application/x-www-form-urlencoded");
                assert_eq!(headers["origin"], origin);
                let mut body = vec![0; headers["content-length"].parse().unwrap()];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(
                    String::from_utf8(body).unwrap(),
                    "draft=yes&title=%E6%97%A5%E6%9C%AC+ABC&body=a%26b&mode=draft"
                );
            } else {
                assert!(!headers.contains_key("content-type"));
            }
            stream.write_all(response.as_bytes()).unwrap();
            done += 1;
        }
        let tab = app
            .windows
            .get_mut(&window)
            .unwrap()
            .active_tab_mut()
            .unwrap();
        if let Ok(dom) = tab.inspect("getDocument", "{}")
            && let Some(value) = result(&dom)
        {
            assert_eq!(value, "読めました|");
            assert_eq!(tab.document_url().unwrap().as_str(), final_url);
            assert_eq!(done, steps.len());
            break;
        }
        assert!(started.elapsed() < LIMIT, "completed {done} HTTP steps");
        thread::sleep(Duration::from_millis(2));
    }
    worker.join().unwrap();
}
