//! Exercise module loading through WebView's real JS thread with deterministic
//! in-memory responses. No external network or browser profile is involved.
use orinium_browser::{
    browser::core::webview::{FetchKind, WebView, WebViewTask},
    engine::js::JsFetchResponse,
};
use std::time::{Duration, Instant};
use url::Url;

fn page(html: &str) -> WebView {
    page_at("https://example.test/page/index.html", html)
}

fn page_at(url: &str, html: &str) -> WebView {
    let mut view = WebView::default();
    view.tick();
    view.relayout((800., 600.));
    view.on_html_fetched(
        format!(r#"<div id="result"></div>{html}"#),
        Url::parse(url).unwrap(),
    );
    view
}

fn response(url: &str, source: &str) -> JsFetchResponse {
    JsFetchResponse {
        url: url.into(),
        status: 200,
        status_text: "OK".into(),
        redirected: false,
        headers: vec![(
            "content-type".into(),
            "text/javascript; charset=utf-8".into(),
        )],
        body: source.as_bytes().to_vec(),
    }
}

fn drive(view: &mut WebView, mut fetch: impl FnMut(&mut WebView, Url, FetchKind)) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for task in view.tick() {
            let WebViewTask::Fetch { url, kind } = task else {
                panic!("unexpected navigation");
            };
            fetch(view, url, kind);
        }
        if view.is_ready_for_snapshot() {
            return;
        }
        assert!(Instant::now() < deadline, "module page did not settle");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn result(view: &WebView) -> String {
    let element = view
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    element
        .borrow()
        .value
        .get_attr("data-result")
        .unwrap_or_default()
        .to_string()
}

#[test]
fn component_symbols_imported_from_another_module_are_not_html_tag_names() {
    let mut view = page(
        r#"
        <script type="module">
            import { group } from "./components.js";
            function render(type) {
                if (typeof type === "string") return document.createElement(type);
                if (type === Symbol.for("ui.group")) return render("section");
                throw new Error("unrecognized component");
            }
            const result = document.getElementById("result");
            result.appendChild(render(group));
            result.setAttribute("data-result", result.firstElementChild.localName);
        </script>
    "#,
    );
    drive(&mut view, |view, url, kind| {
        let FetchKind::JavaScript { request_id, .. } = kind else {
            panic!("unexpected fetch");
        };
        assert_eq!(url.path(), "/page/components.js");
        view.on_js_fetch_succeeded(
            request_id,
            response(
                url.as_str(),
                r#"export const group = Symbol.for("ui.group");"#,
            ),
        );
    });
    assert_eq!(result(&view), "section");
}

#[test]
fn document_domain_uses_the_origin_host_without_the_port_or_base_url() {
    let mut view = page_at(
        "https://docs.example.test:8443/page",
        r#"
        <base href="https://cdn.example.test/">
        <script>
            document.getElementById("result").setAttribute("data-result",
                [document.domain, document.origin].join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(
        result(&view),
        "docs.example.test|https://docs.example.test:8443"
    );
}

#[test]
fn import_maps_resolve_scopes_prefixes_and_dynamic_imports() {
    let mut view = page(
        r#"
        <base href="/assets/">
        <script type="importmap">
          {"imports":{"library":"./lib.js","pkg/":"./packages/","pkg/sub/":"./special/"},
            "scopes":{"./pages/":{"library":"./local.js"}}}
        </script>
        <script type="module" src="pages/app.js"></script>
    "#,
    );
    let mut fetched = Vec::new();
    drive(&mut view, |view, url, kind| {
        let FetchKind::JavaScript { request_id, .. } = kind else {
            panic!()
        };
        let source = match url.path() {
            "/assets/pages/app.js" => {
                r#"
                import { value } from "library";
                import { name } from "pkg/tool.js";
                import("pkg/sub/item.js").then(function(m) {
                    document.getElementById("result").setAttribute("data-result", value + name + m.suffix);
                });
            "#
            }
            "/assets/packages/tool.js" => "export { value as name } from 'library';",
            "/assets/local.js" => "export const value = 'local';",
            "/assets/lib.js" => "export const value = 'global';",
            "/assets/special/item.js" => "export const suffix = '!';",
            _ => panic!("unexpected request {url}"),
        };
        fetched.push(url);
        view.on_js_fetch_succeeded(
            request_id,
            response(fetched.last().unwrap().as_str(), source),
        );
    });
    assert_eq!(result(&view), "localglobal!");
    assert_eq!(fetched.len(), 5);
}

#[test]
fn current_script_identifies_classic_elements_only_during_execution() {
    let mut view = page(
        r#"
        <script id="first">
          var order = document.currentScript.getAttribute('id');
          document.currentScript.remove();
          Promise.resolve().then(function() { if (document.currentScript === null) order += "P"; });
        </script>
        <script id="second" src="page.js" defer></script>
        <script type="module">
          if(document.currentScript === null && !document.getElementById('first')) {
            document.getElementById('result').setAttribute('data-result', order);
          }
        </script>
    "#,
    );
    drive(&mut view, |view, _, kind| {
        let FetchKind::Script { index } = kind else {
            panic!()
        };
        view.on_script_fetched(
            index,
            "order += document.currentScript.getAttribute('id');".into(),
        );
    });
    assert_eq!(result(&view), "firstPsecond");
}

#[test]
fn async_initializers_wait_for_headers_and_skip_unselected_requests() {
    let mut view = page(
        r#"
        <script type="module">
            const load = async (path) => {
                try {
                    const response = await fetch(path), name = response.headers.get("X-Catalog");
                    return name;
                } catch (error) {
                    return "failed";
                }
            };
            async function catalog(language) {
                const code = await Promise.resolve(language), local = code === "en",
                    name = local ? "builtin" : await load("./" + code);
                return name;
            }
            Promise.all([catalog("en"), catalog("ja")]).then(names =>
                document.getElementById("result").setAttribute("data-result", names.join("|"))
            );
        </script>
    "#,
    );
    let mut paths = Vec::new();
    drive(&mut view, |view, url, kind| {
        let FetchKind::JavaScript { request_id, .. } = kind else {
            panic!()
        };
        paths.push(url.path().to_owned());
        let mut reply = response(url.as_str(), "");
        reply.headers.push(("x-catalog".into(), "Japanese".into()));
        reply
            .headers
            .push(("access-control-expose-headers".into(), "X-Catalog".into()));
        view.on_js_fetch_succeeded(request_id, reply);
    });
    assert_eq!(paths, ["/page/ja"]);
    assert_eq!(result(&view), "builtin|Japanese");
}

#[test]
fn url_instances_and_strings_can_share_a_normalization_path() {
    let mut view = page(
        r#"
        <script type="module">
            function normalize(value) {
                return value instanceof URL ? value : new URL(value, "https://example.test/");
            }
            const url = normalize("items?tag=one");
            url.searchParams.set("tag", "two");
            document.getElementById("result").setAttribute("data-result", [
                normalize(url) === url, Object.getPrototypeOf(url) === URL.prototype,
                URL.prototype.toString.call(url), new URLSearchParams() instanceof URL
            ].join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(
        result(&view),
        "true|true|https://example.test/items?tag=two|false"
    );
}

#[test]
fn url_component_setters_keep_the_same_query_list_and_refresh_the_origin() {
    let mut view = page(
        r#"
        <script type="module">
            const url = new URL("https://example.test/before?x=a%20b#old");
            const params = url.searchParams;
            url.pathname = "after/?x#y";
            url.hash = '#new';
            const first = url.href;
            url.hostname = "other.test";
            url.port = "8000";
            url.protocol = "http:";
            const origin = url.origin;
            url.href = "https://final.test/?x=one&x=two";
            params.append("x", "three");
            document.getElementById("result").setAttribute("data-result", [
                first, origin, params === url.searchParams, params.getAll("x").join(","),
                url.host, url.pathname, url.hash, url.toString()
            ].join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(
        result(&view),
        "https://example.test/after/%3Fx%23y?x=a%20b#new|http://other.test:8000|true|one,two,three|final.test|/||https://final.test/?x=one&x=two&x=three"
    );
}

#[test]
fn invalid_url_assignments_preserve_the_previous_value() {
    let mut view = page(
        r#"
        <script type="module">
            const url = new URL("https://example.test:8000/old?a=1");
            url.port = "bad";
            url.hostname = "bad host";
            let failed = false;
            try { url.href = "/relative"; } catch (e) { failed = e instanceof TypeError; }
            const opaque = new URL("data:,test");
            opaque.pathname = "/ignored";
            document.getElementById("result").setAttribute("data-result",
                [url.href, failed, opaque.href].join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(
        result(&view),
        "https://example.test:8000/old?a=1|true|data:,test"
    );
}

#[test]
fn search_and_live_params_share_one_query_without_losing_fragments() {
    let mut view = page(
        r#"
        <script type="module">
            const url = new URL("https://example.test/?a=1&b=2#here");
            const params = url.searchParams;
            const iter = params.entries();
            const before = iter.next().value.join("=");
            url.search = "?x=first&y=a%20b";
            const after = iter.next().value.join("=");
            const raw = url.search;
            params.append("z", "あ");
            const href = url.href;
            url.search = "";
            document.getElementById("result").setAttribute("data-result",
                [before, after, raw, href, params === url.searchParams, params.toString(), url.toString()].join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(
        result(&view),
        "a=1|y=a b|?x=first&y=a%20b|https://example.test/?x=first&y=a+b&z=%E3%81%82#here|true||https://example.test/#here"
    );
}

#[test]
fn url_search_params_iterators_follow_mutations_and_preserve_duplicate_keys() {
    let mut view = page(
        r#"
        <script type="module">
            const params = new URL("https://example.test/?x=1&y=a+b&x=2").searchParams;
            const pairs = params.entries();
            const first = pairs.next().value;
            params.append("z", "あ");
            const seen = [];
            for (const [key, value] of pairs) seen.push(key + "=" + value);
            params.set("x", "3");
            const keys = [];
            for (const key of params.keys()) keys.push(key);
            const values = [];
            for (const value of params.values()) values.push(value);
            const again = [];
            for (const [key, value] of params) again.push(key + "=" + value);
            const visited = [];
            params.forEach((value, key, list) => { if (list === params) visited.push(key + "=" + value); });
            document.getElementById("result").setAttribute("data-result", [
                first.join("="), seen.join("/"), keys.join(","), values.join(","),
                again.join("/"), again.join("/") === visited.join("/"),
                pairs.next().done, new URLSearchParams().entries().next().done
            ].join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(
        result(&view),
        "x=1|y=a b/x=2/z=あ|x,y,z|3,a b,あ|x=3/y=a b/z=あ|true|true|true"
    );
}

#[test]
fn url_search_params_get_all_returns_an_independent_array_in_query_order() {
    let mut view = page(
        r#"
        <script type="module">
            const params = new URL("https://example.test/?x=a+b&y=0&%78=&x=%E3%81%82").searchParams;
            const values = params.getAll("x");
            params.set("x", "updated");
            values.push("extra");
            document.getElementById("result").setAttribute("data-result", [
                values.join(","), params.getAll("x").join(","), params.getAll("missing").length
            ].join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "a b,,あ,extra|updated|0");
}

#[test]
fn performance_observer_delivers_buffered_and_live_entries_after_microtasks() {
    let mut view = page(
        r#"
        <script type="module">
            let log = "script";
            performance.mark("past", {startTime: 7});
            const observer = new PerformanceObserver(function(list, source) {
                const entries = list.getEntries();
                source.disconnect();
                performance.mark("ignored");
                document.getElementById("result").setAttribute("data-result", [
                    log, this === observer, source === observer, list instanceof PerformanceObserverEntryList,
                    entries.map(e => e.name).join(","), list.getEntriesByName("past", "mark").length,
                    list.getEntriesByType("measure").length, source.takeRecords().length
                ].join("/"));
            });
            observer.observe({type:"mark", buffered:true});
            observer.observe({type:"measure"});
            performance.measure("duration", { start: 3, duration: 1 });
            Promise.resolve().then(() => { log += "+promise"; performance.mark("late", {startTime: 9}); });
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(
        result(&view),
        "script+promise/true/true/true/duration,past,late/1/1/0"
    );
}

#[test]
fn performance_observer_keeps_pending_records_separate_from_the_timeline() {
    let mut view = page(
        r#"
        <script>
            const observer = new PerformanceObserver(() => {
                document.getElementById("result").setAttribute("data-result", "unexpected");
            });
            observer.observe({entryTypes:["mark", "unsupported"]});
            performance.mark("first");
            observer.observe({entryTypes:["measure"]});
            performance.mark("ignored");
            performance.measure("second");
            performance.clearMarks();
            performance.clearMeasures();
            const names = observer.takeRecords().map(e => e.name);
            let error = "";
            try { observer.observe({type:"mark"}); } catch (e) { error = e.name; }
            observer.disconnect();
            document.getElementById("result").setAttribute("data-result",
                [names.join(","), observer.takeRecords().length, error].join("/"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "first,second/0/InvalidModificationError");
}

#[test]
fn module_async_reader_and_finally_preserve_the_returned_promise() {
    let mut view = page(
        r#"
        <script type="module">
            const {promise, resolve} = Promise.withResolvers();
            async function take(reader) {
                for (;;) {
                    const part = await reader.read();
                    if (part.done) return;
                    resolve(part.value);
                }
            }
            const stream = new ReadableStream({
                start(c) { c.enqueue("ready"); c.close(); }
            });
            const complete = take(stream.getReader()).finally(() => {
                document.getElementById("result").setAttribute("data-result", "done");
            });
            Promise.all([promise, complete]).then(function(values) {
                const result = document.getElementById("result");
                result.setAttribute("data-result", values[0] + ":" + result.getAttribute("data-result"));
            });
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "ready:done");
}

#[test]
fn toggle_attribute_respects_force_case_and_custom_element_callbacks() {
    let mut view = page(
        r#"
        <script type="module">
            const calls = [];
            class FlagElement extends HTMLElement {
                static get observedAttributes() { return ["data-on"]; }
                attributeChangedCallback(name, from, to) { calls.push([name, from, to].join(":")); }
            }
            customElements.define("flag-element", FlagElement);
            const el = document.createElement("flag-element");
            el.setAttribute("data-on", "keep");
            const kept = el.toggleAttribute("DATA-ON", true);
            const removed = el.toggleAttribute("data-on");
            const absent = el.toggleAttribute("data-on", false);
            const added = el.toggleAttribute("DATA-ON");
            let invalid;
            try { el.toggleAttribute("bad name", false); } catch (e) { invalid = e.name; }
            const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
            svg.toggleAttribute("viewBox");
            Promise.resolve().then(function() {
                document.getElementById("result").setAttribute("data-result",
                    [kept, removed, absent, added, el.getAttribute("data-on") === "",
                     svg.hasAttribute("viewBox"), !svg.hasAttribute("viewbox"), invalid, calls.join("/")].join(","));
            });
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(
        result(&view),
        "true,false,false,true,true,true,true,InvalidCharacterError,data-on::keep/data-on:keep:/data-on::"
    );
}

#[test]
fn named_elements_are_live_and_document_attributes_are_iterable() {
    let mut view = page(
        r#"
        <div id="slot"></div><input name="Slot"><a name="slot" id="first"></a>
        <script type="module">
            const list = document.getElementsByName("slot");
            const first = list.item(0);
            const later = document.createElement("input");
            later.setAttribute("name", "slot");
            document.body.appendChild(later);
            const pair = [...list];
            first.removeAttribute("name");
            const root = document.documentElement;
            const attrs = root.attributes;
            root.setAttribute("data-mode", "wide");
            const attr = attrs.getNamedItem("data-mode");
            const same = [...attrs].includes(attr);
            root.setAttribute("data-mode", "narrow");
            const before = [attrs === root.attributes, same, attr.name, attr.value, attr.ownerElement === root];
            root.removeAttribute("data-mode");
            document.getElementById("result").setAttribute("data-result", [
                pair.length, pair[0].id, pair[1] === later, list.length, list[0] === later,
                list[1] === undefined, list.item(1) === null, before.join(","),
                attrs.getNamedItem("data-mode") === null, attr.ownerElement === null, attr.value
            ].join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(
        result(&view),
        "2|first|true|1|true|true|true|true,true,data-mode,narrow,true|true|true|narrow"
    );
}

#[test]
fn registered_element_construction_creates_a_detached_node_and_runs_once() {
    let mut view = page(
        r#"
        <script type="module">
            let calls = 0;
            class Item extends HTMLElement {
                constructor() { super(); calls++; this.setAttribute("data-item", "ready"); }
                connectedCallback() { this.setAttribute("data-mounted", "yes"); }
            }
            let before = "";
            try { new Item(); } catch (error) { before = error.name; }
            customElements.define("example-item", Item);
            const item = new Item();
            const initial = [before, item instanceof Item, item.ownerDocument === document,
                item.localName, item.nodeName, item.isConnected, item.getAttribute("data-item")];
            document.body.appendChild(item);
            document.getElementById("result").setAttribute("data-result",
                initial.concat([calls, item.isConnected, item.getAttribute("data-mounted")]).join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(
        result(&view),
        "TypeError|true|true|example-item|EXAMPLE-ITEM|false|ready|1|true|yes"
    );
}

#[test]
fn reflected_custom_element_constructors_initialize_the_detached_element() {
    let mut view = page(
        r#"
        <script type="module">
            const NativeElement = HTMLElement;
            function Base() { return Reflect.construct(NativeElement, [], this.constructor); }
            Base.prototype = NativeElement.prototype;
            Object.setPrototypeOf(Base, NativeElement);
            class Panel extends Base {
                constructor() {
                    super(), this.ready = Promise.resolve(), this.delegate = new Panel.Delegate(this);
                }
                connectedCallback() {}
            }
            Panel.Delegate = class { constructor(element) { this.element = element; } };
            customElements.define("example-panel", Panel);
            const panel = document.createElement("example-panel");
            document.getElementById("result").setAttribute("data-result", [
                panel instanceof Panel, panel.constructor === Panel, typeof panel.connectedCallback,
                panel.delegate?.element === panel, typeof panel.ready
            ].join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "true|true|function|true|object");
}

#[test]
fn nested_custom_element_upgrades_restore_the_outer_receiver_after_failure() {
    let mut view = page(
        r#"
        <script type="module">
            class Broken extends HTMLElement {
                constructor() { super(); throw new Error("inner"); }
            }
            class Outer extends HTMLElement {
                constructor() {
                    const inner = document.createElement("example-broken");
                    super();
                    this.inner = inner;
                }
            }
            customElements.define("example-broken", Broken);
            customElements.define("example-outer", Outer);
            const outer = document.createElement("example-outer");
            document.getElementById("result").setAttribute("data-result", [
                outer instanceof Outer, outer.inner.tagName, outer.inner instanceof Broken
            ].join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "true|EXAMPLE-BROKEN|false");
}

#[test]
fn adopted_style_sheet_lists_are_live_and_local_to_each_root() {
    let mut view = page(
        r#"
        <script type="module">
            const root = document.createElement("div").attachShadow({mode: "open"});
            const other = document.createElement("div").attachShadow({mode: "open"});
            const sheets = root.adoptedStyleSheets;
            const a = new CSSStyleSheet();
            const b = new CSSStyleSheet();
            document.adoptedStyleSheets.push(b);
            const source = [a, ...root.adoptedStyleSheets];
            root.adoptedStyleSheets = source;
            source.length = 0;
            root.adoptedStyleSheets = [b, ...root.adoptedStyleSheets];
            root.adoptedStyleSheets = sheets;
            let error = "";
            try { root.adoptedStyleSheets = [null]; } catch (e) { error = e.name; }
            try { root.adoptedStyleSheets = [{ownerNode: null}]; } catch (e) { error += e.name; }
            document.getElementById("result").setAttribute("data-result", [
                sheets === root.adoptedStyleSheets, sheets.length, sheets[0] === b, sheets[1] === a,
                other.adoptedStyleSheets.length, document.adoptedStyleSheets.length, error
            ].join("|"));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "true|2|true|true|0|1|TypeErrorTypeError");
}

#[test]
fn constructed_sheets_support_selector_checks_without_changing_the_document() {
    let mut view = page(
        r#"
        <style id="source">.original { color: red }</style>
        <script type="module">
            const sheet = new CSSStyleSheet();
            const other = new CSSStyleSheet();
            const rules = sheet.cssRules;
            const idx = sheet.insertRule(".selected { color: red; }");
            const selector = rules[0].selectorText;
            sheet.deleteRule(idx);
            let failure;
            try { sheet.deleteRule(0); } catch (e) { failure = e.name; }
            sheet.replaceSync(".replaced { color: blue; }");
            const attached = document.getElementById("source").sheet;
            const before = rules[0].selectorText;
            sheet.replace("span { color: green; }").then(function(updated) {
                document.getElementById("result").setAttribute("data-result",
                    [sheet.ownerNode === null, attached instanceof CSSStyleSheet,
                     attached.cssRules[0].selectorText, idx, selector, failure, before,
                     updated === sheet, sheet.cssRules === rules, rules[0].selectorText, other.cssRules.length].join(","));
            });
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(
        result(&view),
        "true,true,.original,0,.selected,IndexSizeError,.replaced,true,true,span,0"
    );
}

#[test]
fn report_error_dispatches_a_cancelable_event_and_the_script_continues() {
    let mut view = page(
        r#"
        <script type="module">
            const problem = new Error("failed");
            let seen = "";
            window.addEventListener("error", function(e) {
                e.preventDefault();
                seen = [e instanceof ErrorEvent, e.error === problem, e.target === window,
                        e.message.includes("failed"), e.cancelable, e.defaultPrevented].join(",");
            });
            window.reportError(problem);
            document.getElementById("result").setAttribute("data-result", seen + ",continued");
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "true,true,true,true,true,true,continued");
}

#[test]
fn segmenter_iterates_whole_graphemes_and_reports_utf16_offsets() {
    let mut view = page(
        r#"
        <script type="module">
            const intl = new Intl.Segmenter("ja-jp");
            const parts = intl.segment("👩‍💻がX");
            const offsets = [];
            for (const { index, segment } of parts) offsets.push(index + "=" + segment);
            const [word, punctuation] = new Intl.Segmenter("en", {granularity:"word"}).segment("Hi!");
            document.getElementById("result").setAttribute("data-result", [
                intl.resolvedOptions().locale, offsets.join("/"), parts.containing(3).index,
                parts.containing(8) === undefined, word.isWordLike, punctuation.isWordLike
            ].join(","));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "ja-JP,0=👩‍💻/5=が/7=X,0,true,true,false");
}

#[test]
fn body_methods_are_inherited_and_return_the_original_bytes() {
    let mut view = page(
        r#"
        <script type="module">
            const blob = new Blob(["あ"]);
            const req = new Request("/api", { method: "POST", body: "B" });
            const res = new Response("C");
            const bodies = [Blob.prototype, Request.prototype, Response.prototype];
            const methods = bodies.every(p => "bytes" in p && typeof p.bytes === "function");
            const inherited = [blob, req, res].every((b, i) => Object.getPrototypeOf(b) === bodies[i]);
            const remote = fetch("/binary").then(r => r.bytes());
            Promise.all([blob.bytes(), req.bytes(), res.bytes(), remote,
                res.text().then(() => "bad", () => "used")]).then(parts => {
                document.getElementById("result").setAttribute("data-result", [
                    methods, inherited, parts[0] instanceof Uint8Array, parts[0].join("."),
                    parts[1][0], parts[2][0], parts[3].join("."), parts[4], req.bodyUsed
                ].join(","));
            });
        </script>
    "#,
    );
    drive(&mut view, |view, url, kind| {
        let FetchKind::JavaScript { request_id, .. } = kind else {
            panic!()
        };
        let mut reply = response(url.as_str(), "");
        reply.body = vec![0, 255, 128];
        view.on_js_fetch_succeeded(request_id, reply);
    });
    assert_eq!(
        result(&view),
        "true,true,true,227.129.130,66,67,0.255.128,used,true"
    );
}

#[test]
fn stream_pulls_only_on_demand_and_drains_before_closing() {
    let mut view = page(
        r#"
        <script>
            var count = 0;
            const reader = new ReadableStream({
                pull(c) {
                    count++;
                    c.enqueue(count);
                    if (count === 2) c.close();
                }
            }, { highWaterMark: 0 }).getReader();
            Promise.resolve().then(function() {
                const before = count;
                Promise.all([reader.read(), reader.read(), reader.read(), reader.closed]).then(parts => {
                    document.getElementById("result").setAttribute("data-result",
                        [before, count, parts[0].value, parts[1].value, parts[2].done].join(","));
                });
            });
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "0,2,1,2,true");
}

#[test]
fn a_stream_created_by_an_inline_script_delivers_queued_and_pending_reads() {
    let mut view = page(
        r#"
        <script>
            var source;
            const stream = new ReadableStream({
                start(controller) { source = controller; controller.enqueue("first"); }
            });
        </script>
        <script type="module">
            const reader = stream.getReader();
            const reads = [reader.read(), reader.read(), reader.read()];
            source.enqueue("second");
            source.close();
            Promise.all(reads).then(function(parts) {
                reader.releaseLock();
                document.getElementById("result").setAttribute("data-result",
                    [parts[0].value, parts[1].value, parts[2].done, stream.locked].join(","));
            });
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "first,second,true,false");
}

#[test]
fn stream_source_errors_reject_reads_and_cancel_forwards_the_reason() {
    let mut view = page(
        r#"
        <script>
            var reason = "";
            const broken = new ReadableStream({ start(c) { c.error("failed"); } });
            const active = new ReadableStream({ cancel(value) { reason = value; } });
            const reader = active.getReader();
            const pending = reader.read();
            reader.cancel("stop");
            broken.getReader().read().catch(function(message) {
                pending.then(function(chunk) {
                    document.getElementById("result").setAttribute("data-result",
                        [message, reason, chunk.done].join(","));
                });
            });
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "failed,stop,true");
}

#[test]
fn user_timing_marks_and_measures_are_shared_by_scripts() {
    let mut view = page(
        r#"
        <script>performance.mark("boot", {startTime: 2, detail: "start"});</script>
        <script type="module">
          const end = performance.mark("ready", {startTime: 7});
          const span = performance.measure("startup", "boot", "ready");
          const first = performance.getEntriesByName("boot", "mark")[0];
          performance.clearMarks("boot");
          const marks = performance.getEntriesByType("mark").length;
          performance.clearMeasures();
          document.getElementById("result").setAttribute("data-result",
              [first.detail, end.name, span.startTime, span.duration, marks, performance.getEntries().length].join(","));
        </script>
    "#,
    );
    drive(&mut view, |_, _, _| panic!());
    assert_eq!(result(&view), "start,ready,2,5,1,1");
}

#[test]
fn module_scripts_share_dependencies_and_run_in_deferred_order() {
    let mut view = page(
        r#"
        <base href="/assets/">
        <script>var order = "";</script>
        <script type="module" src="main.js"></script>
        <script defer src="classic.js"></script>
        <script type="MODULE">
          import { n } from "./shared.js";
          const local = "inline";
          order += n;
        </script>
        <script nomodule>order += "bad";</script>
        <script>
          order += "C";
          document.addEventListener("DOMContentLoaded", function() {
            document.getElementById("result").setAttribute("data-result", order + ":" + typeof local);
          });
        </script>
    "#,
    );
    let mut shared = 0;
    drive(&mut view, |view, url, kind| match kind {
        FetchKind::Script { index } => {
            assert_eq!(url.path(), "/assets/classic.js");
            view.on_script_fetched(index, "order += 'D';".into());
        }
        FetchKind::JavaScript { request_id, .. } => {
            let text = match url.path() {
                "/assets/main.js" => {
                    r#"import value from './sub/reexport.js'; const local = "main"; order += value;"#
                }
                "/assets/sub/reexport.js" => "export { n as default } from '../shared.js';",
                "/assets/shared.js" => {
                    shared += 1;
                    "order += 'S'; export const n = 7;"
                }
                _ => panic!("unexpected request {url}"),
            };
            view.on_js_fetch_succeeded(request_id, response(url.as_str(), text));
        }
        _ => panic!("unexpected request {kind:?}"),
    });
    assert_eq!(shared, 1);
    assert_eq!(result(&view), "CS7D7:undefined");
}

#[test]
fn module_graph_uses_final_url_and_handles_cycles_and_star_exports() {
    let mut view = page(
        r#"
        <script type="module">
          import * as m from "./redirect.js";
          document.getElementById("result").setAttribute("data-result",
            m.name + ":" + typeof m.default + ":" + m.location());
        </script>
    "#,
    );
    let mut count = 0;
    drive(&mut view, |view, url, kind| {
        let FetchKind::JavaScript { request_id, .. } = kind else {
            panic!()
        };
        count += 1;
        let reply = match url.path() {
            "/page/redirect.js" => response(
                "https://example.test/cdn/main.mjs",
                "export * from './dep.js';",
            ),
            "/cdn/dep.js" => response(
                url.as_str(),
                r#"
                import "/page/redirect.js";
                export const name = "ok";
                export default 3;
                export function location() { return import.meta.url; }
            "#,
            ),
            _ => panic!("unexpected request {url}"),
        };
        view.on_js_fetch_succeeded(request_id, reply);
    });
    assert_eq!(count, 2);
    assert_eq!(
        result(&view),
        "ok:undefined:https://example.test/cdn/dep.js"
    );
}

#[test]
fn failed_graphs_do_not_execute_importers_or_block_later_scripts() {
    let mut view = page(
        r#"
        <script>var order = "";</script>
        <script type="module">import "./missing.js"; order += "x";</script>
        <script type="module" src="html.js"></script>
        <script type="module">import "./error.js"; order += "x";</script>
        <script type="module">import "bare"; order += "x";</script>
        <script type="module">import "./throws.js"; order += "x";</script>
        <script type="module">import "./throws.js"; order += "x";</script>
        <script type="module">order += "ok";</script>
        <script>document.addEventListener("DOMContentLoaded", function() {
            document.getElementById("result").setAttribute("data-result", order + ":" + typeof __pixi_module_exports__);
        });</script>
    "#,
    );
    let mut count = 0;
    drive(&mut view, |view, url, kind| {
        let FetchKind::JavaScript { request_id, .. } = kind else {
            panic!()
        };
        count += 1;
        let mut reply = response(url.as_str(), "order += 'x';");
        match url.path() {
            "/page/missing.js" => return view.on_js_fetch_failed(request_id, "blocked".into()),
            "/page/html.js" => reply.headers[0].1 = "text/html".into(),
            "/page/error.js" => reply.status = 404,
            "/page/throws.js" => {
                reply.body = b"order += 'T'; throw new Error('module failure');".to_vec()
            }
            _ => panic!("unexpected request {url}"),
        }
        view.on_js_fetch_succeeded(request_id, reply);
    });
    assert_eq!(count, 4);
    assert_eq!(result(&view), "Tok:undefined");
}

#[test]
fn module_scripts_inserted_by_javascript_share_the_module_map_with_import() {
    let mut view = page(
        r#"
        <script>
          var count = 0;
          const s = document.createElement("script");
          s.type = "module";
          s.src = "/chunks/start.js";
          document.body.appendChild(s);
        </script>
    "#,
    );
    let mut calls = 0;
    drive(&mut view, |view, url, kind| {
        let FetchKind::JavaScript { request_id, .. } = kind else {
            panic!("expected module fetch, got {kind:?}")
        };
        calls += 1;
        let source = match url.path() {
            "/chunks/start.js" => {
                r#"
                import { n } from "./dep.js";
                import("./dep.js").then(function(m) {
                    document.getElementById("result").setAttribute("data-result", count + ":" + (n + m.n));
                });
            "#
            }
            "/chunks/dep.js" => "count += 1; export const n = 21;",
            _ => panic!("unexpected request {url}"),
        };
        view.on_js_fetch_succeeded(request_id, response(url.as_str(), source));
    });
    assert_eq!(calls, 2);
    assert_eq!(result(&view), "1:42");
}

#[test]
fn async_module_waits_for_dependencies_but_not_dom_content_loaded() {
    let mut view = page(
        r#"
        <script>var order = "C";</script>
        <script type="module" async>order += "A";</script>
        <script type="module" id="late" async src="./late.js"></script>
        <script>
          const result = document.getElementById("result");
          document.getElementById("late").onload = function() { order += "L"; };
          document.addEventListener("DOMContentLoaded", function() {
            order += "D";
            result.setAttribute("data-result", order);
          });
          window.addEventListener("load", function() { result.setAttribute("data-result", order + "W"); });
        </script>
    "#,
    );
    let mut request = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while request.is_none() || result(&view).is_empty() {
        for task in view.tick() {
            let WebViewTask::Fetch {
                url,
                kind: FetchKind::JavaScript { request_id, .. },
            } = task
            else {
                panic!()
            };
            request = Some((request_id, url));
        }
        assert!(
            Instant::now() < deadline,
            "DOMContentLoaded waited for async module"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(result(&view), "CAD");
    let (id, url) = request.unwrap();
    view.on_js_fetch_succeeded(
        id,
        response(url.as_str(), "import './side.js'; order += 'M';"),
    );
    drive(&mut view, |view, url, kind| {
        assert_eq!(url.path(), "/page/side.js");
        let FetchKind::JavaScript { request_id, .. } = kind else {
            panic!()
        };
        view.on_js_fetch_succeeded(request_id, response(url.as_str(), "order += 'S';"));
    });
    assert_eq!(result(&view), "CADSMLW");
}

#[test]
fn classic_script_import_resolves_from_script_and_rejects_a_failed_fetch() {
    let mut view = page(r#"<script src="/chunks/main.js"></script>"#);
    drive(&mut view, |view, url, kind| match kind {
        FetchKind::Script { index } => view.on_script_fetched(
            index,
            r#"
            import('./missing.js').catch(function(err) {
                document.getElementById("result").setAttribute("data-result", err.name);
            });
        "#
            .into(),
        ),
        FetchKind::JavaScript { request_id, .. } => {
            assert_eq!(url.path(), "/chunks/missing.js");
            view.on_js_fetch_failed(request_id, "module fetch failed".into());
        }
        _ => panic!(),
    });
    assert_eq!(result(&view), "TypeError");
}

#[test]
fn module_bindings_stay_live_across_star_exports() {
    let mut view = page(
        r#"
        <script type="module">
            import { n, update } from "./middle.js";
            import * as ns from "./middle.js";
            update();
            document.getElementById("result").setAttribute("data-result", n + ":" + ns.n + ":" + typeof this);
        </script>
    "#,
    );
    drive(&mut view, |view, url, kind| {
        let FetchKind::JavaScript { request_id, .. } = kind else {
            panic!()
        };
        let source = match url.path() {
            "/page/middle.js" => "export * from './value.js';",
            "/page/value.js" => "export let n = 1; export function update() { n = 2; }",
            _ => panic!(),
        };
        view.on_js_fetch_succeeded(request_id, response(url.as_str(), source));
    });
    assert_eq!(result(&view), "2:2:undefined");
}
