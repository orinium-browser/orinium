//! Optional public document checks. No profile, sign-in, scripts, or writes.
//! Run with cargo test --test site_document_test -- --ignored --nocapture
//! Set RUST_LOG=network=debug to see the transport selected for each request.
use orinium_browser::{
    engine::html::{Parser, parser::DomTree},
    platform::network::{AsyncNetworkCore, NetworkRequest, SharedNetState},
};
use std::sync::Arc;

fn check_document(url: &str) {
    let _ = env_logger::builder().is_test(true).try_init();
    let client = AsyncNetworkCore::new(Arc::new(SharedNetState::new()));
    let response = client
        .fetch_request_blocking(&NetworkRequest::get(url))
        .expect("fetch public document");
    let status = response.status.as_u16();
    assert_eq!(status, 200, "{url} returned HTTP {status}");
    let final_url = url::Url::parse(&response.url).unwrap();
    assert_eq!(final_url.scheme(), "https");
    assert_eq!(
        final_url.host_str(),
        url::Url::parse(url).unwrap().host_str()
    );
    let source = String::from_utf8_lossy(&response.body);
    let dom = Parser::new(&source).parse();
    let count = |tag| dom.get_elements_by_tag_name(tag).len();
    let title = dom
        .query_selector("title")
        .map(|node| DomTree::inner_text(&node))
        .unwrap_or_default();
    eprintln!(
        "Document title {:?}, {} main elements, {} articles",
        title.chars().take(100).collect::<String>(),
        count("main"),
        count("article")
    );
    eprintln!(
        "{url} HTTP {status}, {} bytes, {} links, {} forms, {} scripts ({} modules)",
        source.len(),
        count("a"),
        count("form"),
        count("script"),
        dom.query_selector_all("script[type=module]").len()
    );
    assert!(dom.query_selector("body").is_some());
    assert!(count("script") > 0 || count("a") > 0, "empty document");
}

#[test]
#[ignore = "requires public HTTPS access"]
fn github_pull_request_list_document() {
    check_document("https://github.com/orinium-browser/orinium/pulls");
}

#[test]
#[ignore = "requires public HTTPS access"]
fn x_home_document() {
    check_document("https://x.com/");
}
