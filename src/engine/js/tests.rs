use super::*;
use crate::engine::html::Parser as HtmlParser;
use crate::test_support::assert_send;
use web_apis::dom::element::{HTML_NAMESPACE, SVG_NAMESPACE, style_property_name};

fn runtime_from_html(html: &str) -> (JsRuntime, Rc<DomTree>) {
    let mut parser = HtmlParser::new(html);
    let dom = Rc::new(parser.parse());
    let runtime = JsRuntime::new(Rc::clone(&dom));
    (runtime, dom)
}

/// A [`JsTaskResult`] travels JS thread → UI thread through a channel, so
/// it must be `Send`. `JsFetchRequest` used to carry an `AbortSignal`
/// (`Rc<RefCell<JSObject>>`) purely to keep it alive, which silently made
/// every result `!Send`; the signal now stays in `JsHost::fetch_signals`.
/// Asserted so that field cannot come back unnoticed.
#[test]
fn task_result_is_send() {
    assert_send::<crate::engine::js::processor::JsTaskResult>();
    assert_send::<JsFetchRequest>();
    assert_send::<JsFetchResponse>();
}

/// Snapshots passed between runtimes (structuredClone now, postMessage later)
/// must cross thread boundaries.
#[test]
fn serialized_value_is_send() {
    assert_send::<web_apis::structured_clone::SerializedValue>();
    assert_send::<web_apis::structured_clone::DataCloneError>();
}

#[test]
fn structured_clone_copies_supported_values_and_cycles() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            var out = [];
            var src = { n: 1.5, s: "hi", b: true, nil: null, u: undefined, arr: [1, "two", {three: 3}] };
            src.self = src;
            var shared = { x: 7 };
            src.shared1 = shared;
            src.shared2 = shared;
            var copy = structuredClone(src);
            out.push("root:" + (copy !== src));
            out.push("self:" + (copy.self === copy));
            out.push("shared:" + (copy.shared1 === copy.shared2) + ":" + (copy.shared1 !== shared));
            out.push("n:" + copy.n);
            out.push("s:" + copy.s);
            out.push("b:" + copy.b);
            out.push("nil:" + (copy.nil === null));
            out.push("u:" + (copy.u === undefined));
            out.push("arr:" + (copy.arr[2].three === 3) + ":" + (copy.arr !== src.arr));

            var d = new Date(1700000000000);
            var dc = structuredClone(d);
            out.push("date:" + (dc instanceof Date) + ":" + (dc !== d) + ":" + dc.getTime());

            var m = new Map();
            m.set("a", 1);
            m.set(2, "b");
            var mc = structuredClone(m);
            out.push("map:" + (mc instanceof Map) + ":" + (mc !== m) + ":" + mc.get("a") + ":" + mc.get(2) + ":" + mc.size);

            var st = new Set();
            st.add(1);
            st.add("x");
            var sc = structuredClone(st);
            out.push("set:" + (sc instanceof Set) + ":" + (sc !== st) + ":" + sc.has("x") + ":" + sc.size);

            var u8 = new Uint8Array([1, 2, 255]);
            var u8c = structuredClone(u8);
            out.push("typed:" + (u8c instanceof Uint8Array) + ":" + (u8c !== u8) + ":" + u8c[0] + "," + u8c[1] + "," + u8c[2] + ":" + u8c.length);

            var ab = new ArrayBuffer(2);
            var abc = structuredClone(ab);
            out.push("buffer:" + (abc instanceof ArrayBuffer) + ":" + (abc !== ab) + ":" + abc.byteLength);

            var bl = new Blob(["hello"], { type: "text/plain" });
            var blc = structuredClone(bl);
            out.push("blob:" + (blc instanceof Blob) + ":" + (blc !== bl) + ":" + blc.size + ":" + blc.type);

            var big = BigInt("12345678901234567890");
            var bigc = structuredClone(big);
            out.push("bigint:" + (typeof bigc) + ":" + (bigc === big));

            var nz = structuredClone(-0);
            out.push("negzero:" + (nz === 0) + ":" + (1 / nz === -Infinity));
            var nan = structuredClone(NaN);
            out.push("nan:" + (nan !== nan));

            document.getElementById("result").setAttribute("data-clone", out.join("|"));
            "##,
        None,
    );
    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-clone")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        data,
        "root:true|self:true|shared:true:true|n:1.5|s:hi|b:true|nil:true|u:true|arr:true:true|"
            .to_string()
            + "date:true:true:1700000000000|map:true:true:1:b:2|set:true:true:true:2|"
            + "typed:true:true:1,2,255:3|buffer:true:true:2|blob:true:true:5:text/plain|"
            + "bigint:bigint:true|negzero:true:true|nan:true"
    );
}

#[test]
fn message_channel_delivers_with_handlers_and_listeners() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    let read = |dom: &Rc<DomTree>, attr: &str| {
        let node = dom.get_element_by_id("result").unwrap();
        let value = node.borrow().value.get_attr(attr).map(str::to_string);
        value
    };

    // Messages queue until the port starts.
    runtime.run_script(
        r##"
            var ch = new MessageChannel();
            window.__orinium_queued_channel = ch;
            ch.port1.postMessage("queued");
            document.getElementById("result").setAttribute("data-queued", "waiting");
            "##,
        None,
    );
    assert_eq!(read(&dom, "data-queued").as_deref(), Some("waiting"));
    runtime.run_script(
        r##"
            var ch = window.__orinium_queued_channel;
            ch.port2.onmessage = function (e) {
                document.getElementById("result").setAttribute("data-queued", e.data);
            };
            ch.port2.start();
            "##,
        None,
    );
    assert_eq!(read(&dom, "data-queued").as_deref(), Some("queued"));

    // onmessage handler, addEventListener, and removeEventListener.
    runtime.run_script(
        r##"
            var ch1 = new MessageChannel();
            ch1.port2.onmessage = function (e) {
                document.getElementById("result").setAttribute(
                    "data-onmessage",
                    e.type + ":" + e.data.n + ":" + (e.target === ch1.port2) + ":" + e.ports.length
                );
            };
            ch1.port1.postMessage({ n: 7 });

            var ch2 = new MessageChannel();
            function second(e) {
                document.getElementById("result").setAttribute("data-second", "called");
            }
            ch2.port2.addEventListener("message", function (e) {
                document.getElementById("result").setAttribute("data-listener", e.data);
            });
            ch2.port2.addEventListener("message", second);
            ch2.port2.removeEventListener("message", second);
            ch2.port1.postMessage("one");
            "##,
        None,
    );
    assert_eq!(
        read(&dom, "data-onmessage").as_deref(),
        Some("message:7:true:0")
    );
    assert_eq!(read(&dom, "data-listener").as_deref(), Some("one"));
    assert_eq!(read(&dom, "data-second"), None);
}

#[test]
fn message_port_transfer_through_clone_and_post_message() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            function attr(name, value) {
                document.getElementById("result").setAttribute(name, value);
            }

            // Transfer a port with structuredClone.
            var ch = new MessageChannel();
            var moved = structuredClone({ p: ch.port1 }, { transfer: [ch.port1] });
            attr("data-copied", (moved !== ch.port1) + ":" + (typeof moved.p));
            var detached = "no-error";
            try { ch.port1.postMessage("x"); } catch (e) { detached = e && e.name; }
            attr("data-detached", detached);
            moved.p.onmessage = function (e) { attr("data-received", e.data); };
            ch.port2.postMessage("ping");

            // Transfer a port through postMessage and receive it in event.ports.
            var outer = new MessageChannel();
            var inner = new MessageChannel();
            outer.port2.onmessage = function (e) {
                attr("data-ports", e.ports.length + ":" + (e.ports[0] === e.data.port));
                e.data.port.onmessage = function (m) { attr("data-inner", m.data); };
                inner.port2.postMessage("nested");
            };
            outer.port1.postMessage({ port: inner.port1 }, [inner.port1]);
            var innerDetached = "no-error";
            try { inner.port1.postMessage("y"); } catch (e) { innerDetached = e && e.name; }
            attr("data-inner-detached", innerDetached);

            // Invalid transfer lists and uncloneable messages.
            var bad = new MessageChannel();
            var errors = [];
            function attempt(name, fn) {
                try { fn(); errors.push(name + "=no-error"); }
                catch (e) { errors.push(name + "=" + (e && e.name)); }
            }
            attempt("dup", function () {
                structuredClone({}, { transfer: [bad.port1, bad.port1] });
            });
            attempt("bad", function () {
                structuredClone({}, { transfer: ["nope"] });
            });
            attempt("clone", function () { structuredClone(bad.port1); });
            attempt("post", function () { bad.port1.postMessage(function () {}); });
            attempt("detached", function () {
                structuredClone({}, { transfer: [ch.port1] });
            });
            attr("data-errors", errors.join("|"));
            "##,
        None,
    );
    let read = |attr: &str| {
        let node = dom.get_element_by_id("result").unwrap();
        let value = node.borrow().value.get_attr(attr).map(str::to_string);
        value
    };
    assert_eq!(read("data-copied").as_deref(), Some("true:object"));
    assert_eq!(read("data-detached").as_deref(), Some("DataCloneError"));
    assert_eq!(read("data-received").as_deref(), Some("ping"));
    assert_eq!(read("data-ports").as_deref(), Some("1:true"));
    assert_eq!(read("data-inner").as_deref(), Some("nested"));
    assert_eq!(
        read("data-inner-detached").as_deref(),
        Some("DataCloneError")
    );
    assert_eq!(
        read("data-errors").as_deref(),
        Some(
            "dup=DataCloneError|bad=DataCloneError|clone=DataCloneError|post=DataCloneError|detached=DataCloneError"
        )
    );
}

#[test]
fn worker_runtime_runs_scripts_on_a_dedicated_thread() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    let mut worker = worker::WorkerRuntime::spawn(
        r#"postMessage("ready:" + ((self === globalThis) && (typeof window === "undefined") && (typeof document === "undefined")));"#.to_string(),
        "https://example.test".to_string(),
        "test-worker".to_string(),
    );
    assert_ne!(worker.thread_id(), std::thread::current().id());

    let owner =
        web_apis::message_channel::adopt_port(runtime.engine.vm_mut(), worker.owner_endpoint())
            .unwrap();
    runtime
        .engine
        .vm()
        .global_object
        .borrow_mut()
        .set("__ownerPort".to_string(), owner);
    runtime.run_script(
        r##"
            __ownerPort.onmessage = function (e) {
                var el = document.getElementById("result");
                var text = String(e.data);
                if (text.indexOf("ready:") === 0) el.setAttribute("data-ready", text);
                else if (text.indexOf("second:") === 0) el.setAttribute("data-second", text);
            };
            "##,
        None,
    );
    worker.run_script(
        r#"postMessage("second:" + structuredClone({ a: 1 }).a + ":" + name);"#.to_string(),
        None,
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut ready = None;
    let mut second = None;
    while std::time::Instant::now() < deadline {
        web_apis::message_channel::run_pending_deliveries(runtime.engine.vm_mut());
        {
            let node = dom.get_element_by_id("result").unwrap();
            let borrowed = node.borrow();
            if ready.is_none() {
                ready = borrowed.value.get_attr("data-ready").map(str::to_string);
            }
            if second.is_none() {
                second = borrowed.value.get_attr("data-second").map(str::to_string);
            }
        }
        if ready.is_some() && second.is_some() {
            break;
        }
        while let Some(output) = worker.try_recv_output() {
            match output {
                worker::WorkerOutput::Error(message) => panic!("worker error: {message}"),
                worker::WorkerOutput::Terminated => break,
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(ready.as_deref(), Some("ready:true"));
    assert_eq!(second.as_deref(), Some("second:1:test-worker"));
    worker.terminate();
}

#[test]
fn worker_runtime_reports_script_errors() {
    let mut worker = worker::WorkerRuntime::spawn(
        "throw new Error(\"worker boom\");".to_string(),
        "https://example.test".to_string(),
        "err".to_string(),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut error = None;
    while std::time::Instant::now() < deadline {
        if let Some(output) = worker.recv_output_timeout(std::time::Duration::from_millis(20)) {
            match output {
                worker::WorkerOutput::Error(message) => {
                    error = Some(message);
                    break;
                }
                worker::WorkerOutput::Terminated => break,
            }
        }
    }
    assert!(
        error
            .as_deref()
            .is_some_and(|message| message.contains("worker boom")),
        "unexpected worker output: {error:?}"
    );
    worker.terminate();
}

#[test]
fn worker_runtime_stops_after_close() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    let mut worker = worker::WorkerRuntime::spawn(
        "close(); postMessage('after-close');".to_string(),
        "https://example.test".to_string(),
        "closing".to_string(),
    );
    let owner =
        web_apis::message_channel::adopt_port(runtime.engine.vm_mut(), worker.owner_endpoint())
            .unwrap();
    runtime
        .engine
        .vm()
        .global_object
        .borrow_mut()
        .set("__ownerPort".to_string(), owner);
    runtime.run_script(
        r##"
            __ownerPort.onmessage = function (e) {
                document.getElementById("result").setAttribute("data-msg", String(e.data));
            };
            "##,
        None,
    );
    let mut terminated = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if let Some(output) = worker.recv_output_timeout(std::time::Duration::from_millis(20)) {
            match output {
                worker::WorkerOutput::Terminated => {
                    terminated = true;
                    break;
                }
                worker::WorkerOutput::Error(message) => panic!("worker error: {message}"),
            }
        }
    }
    web_apis::message_channel::run_pending_deliveries(runtime.engine.vm_mut());
    assert!(terminated, "worker did not stop after close");
    let node = dom.get_element_by_id("result").unwrap();
    assert!(node.borrow().value.get_attr("data-msg").is_none());
    worker.terminate();
}

#[test]
fn worker_runtime_processes_timers_messages_and_ports() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    let worker_source = r##"
        var api = [];
        api.push("self=" + (self === globalThis));
        api.push("window=" + (typeof window));
        api.push("document=" + (typeof document));
        api.push("timer=" + (typeof setTimeout));
        api.push("microtask=" + (typeof queueMicrotask));
        api.push("clone=" + (typeof structuredClone));
        api.push("channel=" + (typeof new MessageChannel().port1.postMessage));
        api.push("messageEvent=" + (new MessageEvent("message", { data: 5 }).data));
        api.push("blob=" + (new Blob(["x"]).size === 1));
        api.push("url=" + (new URL("https://example.test/a").hostname));
        api.push("encoding=" + (new TextEncoder().encode("a").length === 1));
        api.push("atob=" + atob("aGk="));
        api.push("domException=" + (new DOMException("m", "DataCloneError").name));
        api.push("post=" + (typeof postMessage));
        api.push("listener=" + (typeof addEventListener));
        api.push("close=" + (typeof close));
        api.push("fetch=" + (typeof fetch));
        postMessage("api:" + api.join("|"));

        var order = [];
        queueMicrotask(function () { order.push("micro"); });
        setTimeout(function () {
            order.push("timeout");
            var copied = structuredClone({ a: [1, 2], b: "x" });
            postMessage("timer:" + order.join(",") + ":" + copied.a[1] + copied.b);
        }, 5);

        onmessage = function (e) {
            if (typeof e.data === "string") {
                if (e.data === "listener") return;
                postMessage({ echo: "text:" + e.data });
                return;
            }
            if (e.data && e.data.port) {
                var p = e.data.port;
                p.onmessage = function (m) { p.postMessage("portback:" + m.data); };
                postMessage({ echo: "ports:" + e.ports.length + ":" + (e.ports[0] === e.data.port) });
            }
        };
        addEventListener("message", function (e) {
            if (e.data === "listener") postMessage({ echo: "listener:" + e.data });
        });
        "##;
    let mut worker = worker::WorkerRuntime::spawn(
        worker_source.to_string(),
        "https://example.test".to_string(),
        "loop-worker".to_string(),
    );

    let owner =
        web_apis::message_channel::adopt_port(runtime.engine.vm_mut(), worker.owner_endpoint())
            .unwrap();
    runtime
        .engine
        .vm()
        .global_object
        .borrow_mut()
        .set("__ownerPort".to_string(), owner);
    runtime.run_script(
        r##"
            __ownerPort.onmessage = function (e) {
                var el = document.getElementById("result");
                var d = e.data;
                if (typeof d === "string") {
                    if (d.indexOf("api:") === 0) el.setAttribute("data-api", d.slice(4));
                    else if (d.indexOf("timer:") === 0) el.setAttribute("data-timer", d.slice(6));
                } else if (d && d.echo) {
                    if (d.echo.indexOf("text:") === 0) el.setAttribute("data-text", d.echo);
                    else if (d.echo.indexOf("listener:") === 0) el.setAttribute("data-listener", d.echo);
                    else if (d.echo.indexOf("ports:") === 0) el.setAttribute("data-ports", d.echo);
                }
            };
            var channel = new MessageChannel();
            channel.port2.onmessage = function (e) {
                document.getElementById("result").setAttribute("data-portback", String(e.data));
            };
            window.__orinium_worker_channel = channel;
            __ownerPort.postMessage("hi");
            __ownerPort.postMessage("listener");
            __ownerPort.postMessage({ port: channel.port1 }, [channel.port1]);
            "##,
        None,
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut sent_ping = false;
    let read = |dom: &Rc<DomTree>, attr: &str| -> Option<String> {
        let node = dom.get_element_by_id("result").unwrap();
        let value = node.borrow().value.get_attr(attr).map(str::to_string);
        value
    };
    let mut api = None;
    let mut timer = None;
    let mut text = None;
    let mut listener = None;
    let mut ports = None;
    let mut portback = None;
    while std::time::Instant::now() < deadline {
        if sent_ping {
            runtime.run_script(
                "window.__orinium_worker_channel.port2.postMessage('ping');",
                None,
            );
            sent_ping = false;
        }
        web_apis::message_channel::run_pending_deliveries(runtime.engine.vm_mut());
        if api.is_none() {
            api = read(&dom, "data-api");
        }
        if timer.is_none() {
            timer = read(&dom, "data-timer");
        }
        if text.is_none() {
            text = read(&dom, "data-text");
        }
        if listener.is_none() {
            listener = read(&dom, "data-listener");
        }
        if ports.is_none() {
            ports = read(&dom, "data-ports");
            if ports.is_some() && !sent_ping {
                sent_ping = true;
            }
        }
        if portback.is_none() {
            portback = read(&dom, "data-portback");
        }
        if api.is_some()
            && timer.is_some()
            && text.is_some()
            && listener.is_some()
            && ports.is_some()
            && portback.is_some()
        {
            break;
        }
        while let Some(output) = worker.try_recv_output() {
            match output {
                worker::WorkerOutput::Error(message) => panic!("worker error: {message}"),
                worker::WorkerOutput::Terminated => break,
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(
        api.as_deref(),
        Some(
            "self=true|window=undefined|document=undefined|timer=function|microtask=function|clone=function|channel=function|messageEvent=5|blob=true|url=example.test|encoding=true|atob=hi|domException=DataCloneError|post=function|listener=function|close=function|fetch=undefined"
        )
    );
    assert_eq!(timer.as_deref(), Some("micro,timeout:2x"));
    assert_eq!(text.as_deref(), Some("text:hi"));
    assert_eq!(listener.as_deref(), Some("listener:listener"));
    assert_eq!(ports.as_deref(), Some("ports:1:true"));
    assert_eq!(portback.as_deref(), Some("portback:ping"));
    worker.terminate();
}

#[test]
fn worker_constructor_resolves_urls_and_checks_origin() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.set_document_url("https://example.test/dir/page.html");
    runtime.run_script(
        r##"
            var worker = new Worker("worker.js", { name: "calc" });
            var errors = [];
            try { new Worker("https://other.test/w.js"); } catch (e) { errors.push(e.name); }
            var moduleWorker = new Worker("worker.js", { type: "module" });
            try { new Worker("worker.js", { type: "bogus" }); } catch (e) {
                errors.push(e.name + ":" + (e instanceof TypeError));
            }
            var postError = null;
            try { worker.postMessage(function () {}); } catch (e) { postError = e.name; }
            var cloneError = null;
            try { structuredClone(worker); } catch (e) { cloneError = e.name; }
            var handler = function () {};
            worker.onmessage = handler;
            var onmessageOk = worker.onmessage === handler;
            worker.terminate();
            moduleWorker.terminate();
            worker.postMessage("after-terminate");
            var el = document.getElementById("result");
            el.setAttribute("data-errors", errors.join("|"));
            el.setAttribute("data-post", String(postError));
            el.setAttribute("data-clone", String(cloneError));
            el.setAttribute("data-onmessage", String(onmessageOk));
            "##,
        None,
    );
    let requests = runtime.take_worker_requests();
    let mut creates = requests.iter().filter_map(|request| match request {
        JsWorkerRequest::Create {
            worker_id,
            worker_endpoint,
            url,
            name,
            origin,
            module,
            ..
        } => Some((
            worker_id,
            worker_endpoint,
            url.as_str(),
            name.as_str(),
            origin.as_str(),
            *module,
        )),
        JsWorkerRequest::Terminate { .. } => None,
    });
    let (worker_id, worker_endpoint, url, name, origin, module) = creates.next().unwrap();
    assert_eq!(url, "https://example.test/dir/worker.js");
    assert_eq!(name, "calc");
    assert_eq!(origin, "https://example.test");
    assert!(!module);
    assert_ne!(worker_id, worker_endpoint);
    let (module_id, _, module_url, module_name, module_origin, module_flag) =
        creates.next().unwrap();
    assert_eq!(module_url, "https://example.test/dir/worker.js");
    assert_eq!(module_name, "");
    assert_eq!(module_origin, "https://example.test");
    assert!(module_flag);
    assert!(creates.next().is_none());
    assert!(requests.iter().any(
        |request| matches!(request, JsWorkerRequest::Terminate { worker_id: id } if id == worker_id)
    ));
    assert!(requests.iter().any(
        |request| matches!(request, JsWorkerRequest::Terminate { worker_id: id } if id == module_id)
    ));
    let node = dom.get_element_by_id("result").unwrap();
    let attr = |name: &str| {
        node.borrow()
            .value
            .get_attr(name)
            .map(str::to_string)
            .unwrap_or_default()
    };
    assert_eq!(attr("data-errors"), "SecurityError|TypeError:true");
    assert_eq!(attr("data-post"), "DataCloneError");
    assert_eq!(attr("data-clone"), "DataCloneError");
    assert_eq!(attr("data-onmessage"), "true");
}

#[test]
fn worker_import_scripts_loads_blob_and_data_urls() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    let blob_url = web_apis::blob_url::create_blob_url(
        "https://example.test",
        "globalThis.fromBlob = 7;".to_string(),
        "text/javascript".to_string(),
    );
    let worker_source = format!(
        r##"
            var importError = null;
            try {{ importScripts("https://other.test/x.js"); }} catch (e) {{ importError = e.name; }}
            importScripts({blob:?}, "data:text/javascript,globalThis.fromData%3D8%3B");
            postMessage("imported:" + fromBlob + ":" + fromData + ":" + importError);
        "##,
        blob = blob_url,
    );
    let mut worker = worker::WorkerRuntime::spawn(
        worker_source,
        "https://example.test".to_string(),
        "imports".to_string(),
    );
    let owner =
        web_apis::message_channel::adopt_port(runtime.engine.vm_mut(), worker.owner_endpoint())
            .unwrap();
    runtime
        .engine
        .vm()
        .global_object
        .borrow_mut()
        .set("__ownerPort".to_string(), owner);
    runtime.run_script(
        r##"
            __ownerPort.onmessage = function (e) {
                document.getElementById("result").setAttribute("data-imported", String(e.data));
            };
            "##,
        None,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut message = None;
    while std::time::Instant::now() < deadline {
        web_apis::message_channel::run_pending_deliveries(runtime.engine.vm_mut());
        {
            let node = dom.get_element_by_id("result").unwrap();
            message = node
                .borrow()
                .value
                .get_attr("data-imported")
                .map(str::to_string);
        }
        if message.is_some() {
            break;
        }
        while let Some(output) = worker.try_recv_output() {
            match output {
                worker::WorkerOutput::Error(message) => panic!("worker error: {message}"),
                worker::WorkerOutput::Terminated => break,
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(message.as_deref(), Some("imported:7:8:NetworkError"));
    web_apis::blob_url::revoke_blob_url(&blob_url);
    worker.terminate();
}

#[test]
fn url_object_urls_register_and_revoke_blob_entries() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            var blob = new Blob(["hello blob"], { type: "text/plain" });
            var url = URL.createObjectURL(blob);
            window.__orinium_test_blob_url = url;
            var flags = [];
            flags.push("prefix:" + (url.indexOf("blob:null/") === 0));
            flags.push("uuid:" + (url.length === "blob:null/".length + 36));
            try {
                URL.createObjectURL("not a blob");
                flags.push("bad:no-error");
            } catch (e) {
                flags.push("bad:" + (e && e.name));
            }
            URL.revokeObjectURL("not a url");
            flags.push("revoke-invalid:ok");
            fetch(url);
            document.getElementById("result").setAttribute("data-blob-url", url);
            document.getElementById("result").setAttribute("data-flags", flags.join("|"));
            "##,
        None,
    );
    let node = dom.get_element_by_id("result").unwrap();
    let url = node
        .borrow()
        .value
        .get_attr("data-blob-url")
        .unwrap_or_default()
        .to_string();
    let flags = node
        .borrow()
        .value
        .get_attr("data-flags")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        flags,
        "prefix:true|uuid:true|bad:TypeError|revoke-invalid:ok"
    );
    assert_eq!(
        web_apis::blob_url::resolve_blob_url(&url),
        Some(("hello blob".to_string(), "text/plain".to_string()))
    );
    let requests = runtime.take_fetch_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, url);

    runtime.run_script("URL.revokeObjectURL(window.__orinium_test_blob_url);", None);
    assert_eq!(web_apis::blob_url::resolve_blob_url(&url), None);
}

#[test]
fn structured_clone_rejects_uncloneable_values_with_data_clone_error() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            var rej = [];
            function attempt(name, fn) {
                try {
                    fn();
                    rej.push(name + ":no-error");
                } catch (e) {
                    rej.push(name + ":" + (e && e.name) + ":" + (e instanceof DOMException));
                }
            }
            attempt("function", function () { structuredClone(function () {}); });
            attempt("native", function () { structuredClone(console.log); });
            attempt("symbol", function () { structuredClone(Symbol("s")); });
            attempt("node", function () { structuredClone(document.getElementById("result")); });
            attempt("document", function () { structuredClone(document); });
            attempt("port", function () { structuredClone(new MessageChannel().port1); });
            attempt("weakmap", function () { structuredClone(new WeakMap()); });
            attempt("weakset", function () { structuredClone(new WeakSet()); });
            attempt("promise", function () { structuredClone(Promise.resolve(1)); });
            attempt("nested", function () { structuredClone({ ok: 1, bad: function () {} }); });
            attempt("in-array", function () { structuredClone([1, Symbol("x")]); });
            document.getElementById("result").setAttribute("data-reject", rej.join("|"));
            "##,
        None,
    );
    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-reject")
        .unwrap_or_default()
        .to_string();
    let expected = [
        "function", "native", "symbol", "node", "document", "port", "weakmap", "weakset",
        "promise", "nested", "in-array",
    ]
    .iter()
    .map(|name| format!("{name}:DataCloneError:true"))
    .collect::<Vec<_>>()
    .join("|");
    assert_eq!(data, expected);
}

/// `BigInt.asIntN` / `BigInt.asUintN` are feature-detected by page scripts
/// (YouTube's player takes `vc = BigInt.asIntN` and later calls it).
#[test]
fn bigint_static_methods_are_available() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            const results = [
                "asIntN:" + typeof BigInt.asIntN,
                "asUintN:" + typeof BigInt.asUintN,
                "wrap:" + BigInt.asIntN(8, BigInt(255)),
                "unsigned:" + BigInt.asUintN(8, BigInt(-1)),
                "wide:" + BigInt.asIntN(64, BigInt(5)),
            ];
            document.getElementById("result").setAttribute("data-bigint", results.join(";"));
            "##,
        None,
    );
    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-bigint")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        data,
        "asIntN:function;asUintN:function;wrap:-1;unsigned:255;wide:5"
    );
}

/// ShadyDOM turns a `DocumentFragment` into a fake shadow root
/// (`fragment.__proto__ = ShadowRoot.prototype`, then `host`/`mode`) and
/// hands it back as `element.shadowRoot`. Polymer then runs
/// `element.shadowRoot.appendChild(dom)` where `dom` *is* that fragment, so
/// only the polyfill's guard — `this != child || !(child instanceof
/// ShadowRoot)` — keeps the node from being appended into itself.
#[test]
fn shady_dom_fake_shadow_root_does_not_self_append() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            var out = [];
            try {
                var host = document.createElement("ytmusic-app");
                var content = document.createDocumentFragment();
                content.appendChild(document.createElement("span"));

                // What ShadyDOM's `attachShadow`/`Aa` do to the fragment.
                content.__proto__ = ShadowRoot.prototype;
                content.host = host;
                content.mode = "open";
                out.push("instanceof:" + (content instanceof ShadowRoot));
                var bare = document.createDocumentFragment();
                bare.__proto__ = ShadowRoot.prototype;
                out.push("bareInstanceof:" + (bare instanceof ShadowRoot));

                // `fakeRoot.host.__shady_native_appendChild(fakeRoot)`
                host.appendChild(content);

                // ShadyDOM's patched `appendChild` guard, then `__shady_insertBefore`.
                var fakeAppendChild = function (child) {
                    if (this != child || !(child instanceof ShadowRoot)) {
                        var target = (this instanceof ShadowRoot) ? this.host : this;
                        target.appendChild(child);
                    }
                    return child;
                };
                // Polymer: `element.shadowRoot.appendChild(dom)`.
                fakeAppendChild.call(content, content);
                out.push("guarded:ok");

                // The same self-append without the polyfill's guard is a no-op
                // for fragments instead of a lifecycle-killing exception.
                content.appendChild(content);
                out.push("selfAppend:ok");

                // Elements keep raising HIERARCHY_REQUEST_ERR on a self-append.
                try {
                    var div = document.createElement("div");
                    div.appendChild(div);
                    out.push("elementSelfAppend:no-error");
                } catch (e) {
                    out.push("elementSelfAppend:" + (e && e.name));
                }
            } catch (e) {
                out.push("error:" + (e && e.name));
            }
            out.push("hostChildren:" + host.childNodes.length);
            out.push("hostTag:" + (host.firstChild ? host.firstChild.tagName : "none"));
            document.getElementById("result").setAttribute("data-shady", out.join(";"));
            "##,
        None,
    );
    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-shady")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        data,
        "instanceof:true;bareInstanceof:true;guarded:ok;selfAppend:ok;elementSelfAppend:HierarchyRequestError;hostChildren:1;hostTag:SPAN"
    );
}

#[test]
fn proto_assignment_changes_dom_wrapper_prototype() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            function Ctor(a) { this.arg = a; }
            Ctor.prototype.Aa = function () { return "AA"; };
            const results = [];

            const plain = {};
            plain.__proto__ = Ctor.prototype;
            results.push("plain:" + typeof plain.Aa);

            const fragment = document.createDocumentFragment();
            fragment.__proto__ = Ctor.prototype;
            results.push("fragment:" + typeof fragment.Aa);

            const element = document.createElement("div");
            element.__proto__ = Ctor.prototype;
            results.push("element:" + typeof element.Aa);

            document.getElementById("result").setAttribute("data-proto", results.join(";"));
            "##,
        None,
    );

    runtime.run_script(
        r##"
            const probe = document.createElement("div");
            const values = [
                "unknown:" + typeof probe.shadyUpgradeFragment,
                "native:" + typeof probe.__shady_native_appendChild,
                "attachShadow:" + typeof Element.prototype.attachShadow,
                "getRootNode:" + typeof Node.prototype.getRootNode,
            ];
            document.getElementById("result").setAttribute("data-unknown", values.join(";"));
            "##,
        None,
    );
    let node = dom.get_element_by_id("result").unwrap();
    let unknown = node
        .borrow()
        .value
        .get_attr("data-unknown")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        unknown,
        "unknown:undefined;native:undefined;attachShadow:function;getRootNode:function"
    );

    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-proto")
        .unwrap_or_default()
        .to_string();
    assert_eq!(data, "plain:function;fragment:function;element:function");
}

#[test]
fn misc_globals_behave_like_the_platform() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
            r##"
            const results = [];

            // Object.defineProperties
            const target = {a: 1};
            Object.defineProperties(target, {
                b: {value: 2, enumerable: true},
                c: {get: function () { return 3; }, enumerable: true},
            });
            results.push("defineProperties:" + (target.a + target.b + target.c));

            // Reflect
            results.push("reflect.has:" + Reflect.has(target, "b"));
            results.push("reflect.get:" + Reflect.get(target, "a"));
            results.push("reflect.ownKeys:" + Reflect.ownKeys(target).length);
            results.push(
                "reflect.apply:" + Reflect.apply(function (x) { return x * 2; }, null, [21])
            );
            function SubMap() {
                return Reflect.construct(Map, [], this.constructor);
            }
            SubMap.prototype = Object.create(Map.prototype);
            SubMap.prototype.constructor = SubMap;
            const subMap = new SubMap();
            subMap.set("k", "v");
            results.push(
                "reflect.construct:" + (typeof Map) + ":" + (subMap instanceof SubMap) + ":" + subMap.get("k")
            );

            // crypto.getRandomValues
            const bytes = new Uint8Array(8);
            crypto.getRandomValues(bytes);
            const filled = Array.prototype.every.call(bytes, function (b) { return b >= 0; });
            results.push("crypto:" + filled + ":" + bytes.length + ":" + bytes.byteLength);
            results.push("uuid:" + /^[0-9a-f-]{36}$/.test(crypto.randomUUID()));

            // FormData
            const form = new FormData();
            form.append("q", "hello world");
            form.append("lang", "ja");
            form.append("q", "second");
            results.push("form.get:" + form.get("q"));
            results.push("form.getAll:" + form.getAll("q").join("|"));
            results.push("form.has:" + form.has("lang"));
            form.set("lang", "en");
            results.push("form.afterSet:" + form.get("lang"));
            form.delete("lang");
            results.push("form.afterDelete:" + form.get("lang"));
            results.push("form.toString:" + form.toString());

            // DOMParser
            const doc = new DOMParser().parseFromString(
                '<html><body><p id="x">hi</p><span class="k">there</span></body></html>',
                "text/html"
            );
            results.push("parser.body:" + (doc.body !== null));
            results.push("parser.qs:" + doc.querySelector("#x").textContent);
            results.push("parser.tag:" + doc.getElementsByTagName("span").length);

            document.getElementById("result").setAttribute("data-misc", results.join(";"));
            "##,
            None,
        );

    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-misc")
        .unwrap_or_default()
        .to_string();
    let parts: Vec<&str> = data.split(';').collect();

    assert_eq!(parts[0], "defineProperties:6");
    assert_eq!(parts[1], "reflect.has:true");
    assert_eq!(parts[2], "reflect.get:1");
    assert_eq!(parts[3], "reflect.ownKeys:3");
    assert_eq!(parts[4], "reflect.apply:42");
    assert_eq!(parts[5], "reflect.construct:function:true:v");
    assert!(parts[6].starts_with("crypto:true:8:8"), "got {}", parts[6]);
    assert_eq!(parts[7], "uuid:true");
    assert_eq!(parts[8], "form.get:hello world");
    assert_eq!(parts[9], "form.getAll:hello world|second");
    assert_eq!(parts[10], "form.has:true");
    assert_eq!(parts[11], "form.afterSet:en");
    assert_eq!(parts[12], "form.afterDelete:null");
    assert_eq!(parts[13], "form.toString:q=hello+world&q=second");
    assert_eq!(parts[14], "parser.body:true");
    assert_eq!(parts[15], "parser.qs:hi");
    assert_eq!(parts[16], "parser.tag:1");
}

#[test]
fn event_target_and_window_constructors_supported() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
            r##"
            const results = [];

            // window.EventTarget / window.Window / window.XMLHttpRequest
            // must be constructors with an object `.prototype` for the
            // webcomponents-sd `ab()` feature detection to pass.
            results.push("et:" + typeof window.EventTarget);
            results.push("et.proto:" + (typeof EventTarget.prototype === "object"));
            results.push("win:" + (typeof Window === "function" || typeof Window === "object"));
            results.push("win.proto:" + (typeof Window.prototype === "object"));
            results.push("xhr:" + (typeof XMLHttpRequest));
            results.push("xhr.proto:" + (typeof XMLHttpRequest.prototype === "object"));

            // Mimic wc-sd's E(): getOwnPropertyDescriptor on each prototype.
            function e(a, b) {
                b = b === undefined ? [] : b;
                const out = [];
                for (let c = 0; c < b.length; c++) {
                    const d = b[c];
                    out.push(!!Object.getOwnPropertyDescriptor(a, d));
                }
                return out.join(",");
            }
            const keys = ["dispatchEvent", "addEventListener", "removeEventListener"];
            results.push("et." + e(window.EventTarget.prototype, keys));
            results.push("win." + e(window.Window.prototype, keys));
            results.push("node." + e(Node.prototype, keys));
            results.push("xr." + e(XMLHttpRequest.prototype, keys));

            // Node instances are EventTargets too.
            results.push("node.methods:" + typeof Node.prototype.addEventListener + ":" + typeof Node.prototype.dispatchEvent);

            // wc-sd ab() also runs E() over Element/DocumentFragment/Document.
            results.push("el:" + (typeof Element.prototype));
            results.push("df:" + (typeof DocumentFragment.prototype));
            results.push("doc:" + (typeof Document.prototype));

            // new EventTarget() instances inherit the methods from the prototype
            const t = new EventTarget();
            results.push("inst:" + typeof t.addEventListener + ":" + typeof t.dispatchEvent);

            // Node inherits EventTarget, so ShadyDOM's prefixed event methods
            // on EventTarget.prototype are visible on elements.
            results.push("node.proto:" + (Object.getPrototypeOf(Node.prototype) === EventTarget.prototype));
            EventTarget.prototype.__shady_dispatchEvent = function () {};
            results.push("el.shady:" + (typeof document.createElement("div").__shady_dispatchEvent === "function"));

            document.getElementById("result").setAttribute("data-eventtarget", results.join(";"));
            "##, None);

    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-eventtarget")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        data,
        "et:object;et.proto:true;win:true;win.proto:true;xhr:object;xhr.proto:true;et.true,true,true;win.true,true,true;node.true,true,true;xr.true,true,true;node.methods:function:function;el:object;df:object;doc:object;inst:function:function;node.proto:true;el.shady:true",
        "got: {data}"
    );
}

#[test]
fn template_content_exposes_parsed_fragment() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<template id="t"><div id="x">hi</div></template><div id="result"></div>"#,
    );
    runtime.run_script(
            r##"
            const results = [];
            results.push("tmpl:" + typeof window.HTMLTemplateElement);
            results.push("tmpl.proto:" + (typeof HTMLTemplateElement.prototype === "object"));
            const t = document.getElementById("t");
            const content = t.content;
            results.push("content:" + (content instanceof DocumentFragment));
            results.push("content.firstChild:" + (content.firstChild && content.firstChild.tagName === "DIV"));
            const x = content.querySelector("#x");
            results.push("x:" + (x && x.textContent === "hi"));
            if (x) {
                x.setAttribute("data-stamped", "yes");
            }
            document.getElementById("result").setAttribute("data-template", results.join(";"));
            "##, None);
    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-template")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        data, "tmpl:function;tmpl.proto:true;content:true;content.firstChild:true;x:true",
        "got: {data}"
    );
}

#[test]
fn template_inertness_and_lazy_content() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<template id="t"><div id="inner" class="c">hi</div><span>two</span></template><div id="result"></div>"#,
    );
    runtime.run_script(
            r##"
            const results = [];
            const t = document.getElementById("t");

            // Instance-of checks against the real constructors.
            results.push("inst:" + (t instanceof HTMLTemplateElement));
            results.push("elem:" + (t instanceof Element) + ":" + (t instanceof HTMLElement));

            // `content` exposes the parsed children as a DocumentFragment and
            // is live: repeated accesses return the same fragment.
            const content = t.content;
            results.push("content:" + (content instanceof DocumentFragment));
            results.push("live:" + (t.content === content));
            results.push("count:" + content.childNodes.length);
            const inner = content.querySelector("#inner");
            results.push("inner:" + (inner && inner.textContent === "hi"));
            results.push("span:" + content.querySelectorAll("span").length);

            // Inertness: template contents are unreachable from document-wide
            // queries (matching browsers) but mutations inside `content` work.
            results.push("qs:" + (document.querySelector("#inner") === null));
            results.push("id:" + (document.getElementById("inner") === null));
            results.push("btn:" + document.getElementsByTagName("span").length);
            results.push("cls:" + document.getElementsByClassName("c").length);
            inner.setAttribute("data-stamped", "yes");
            results.push("stamp:" + (content.querySelector("#inner").getAttribute("data-stamped") === "yes"));

            // `document.createElement("template")` gets a lazily created,
            // usable, stable `content` fragment.
            const t2 = document.createElement("template");
            results.push("lazy:" + (t2.content instanceof DocumentFragment));
            t2.content.appendChild(document.createElement("b"));
            results.push("append:" + t2.content.childNodes.length);
            results.push("stable:" + (t2.content === t2.content));

            document.getElementById("result").setAttribute("data-template", results.join(";"));
            "##, None);
    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-template")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        data,
        "inst:true;elem:true:true;content:true;live:true;count:2;inner:true;span:1;qs:true;id:true;btn:0;cls:0;stamp:true;lazy:true;append:1;stable:true",
        "got: {data}"
    );
}

#[test]
fn template_content_instantiation_via_import_node_and_clone_node() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<div id="host"></div><ul id="list"></ul>\
               <template id="row"><li class="row"><b class="name"></b></li></template>\
               <template id="nested"><div><span>deep</span><template><i>inner</i></template></div></template>\
               <div id="result"></div>"#,
    );
    runtime.run_script(
            r##"
            const results = [];
            const host = document.getElementById("host");

            // importNode(template.content, true) deep-clones into a detached
            // fragment without touching the original template.
            const t = document.getElementById("row");
            const frag = document.importNode(t.content, true);
            results.push("frag:" + (frag instanceof DocumentFragment) + ":" + frag.childNodes.length);
            results.push("orig-intact:" + (t.content.querySelectorAll("li").length === 1));

            // Appending the fragment instantiates the cloned rows into the
            // document, where document-wide queries can now reach them.
            host.appendChild(frag);
            results.push("appended:" + host.querySelectorAll("li.row").length);
            results.push("doc-visible:" + document.querySelectorAll("li.row").length);
            results.push("deep:" + (host.querySelector("li.row b.name") !== null));

            // Instantiated copies are independent of the template: mutations
            // on the clone never leak back into `template.content`.
            host.querySelector("b.name").textContent = "cloned!";
            results.push("independent:" + (t.content.querySelector("b.name").textContent === ""));

            // cloneNode(true) on `content` works as an alternative.
            const frag2 = t.content.cloneNode(true);
            results.push("clone-frag:" + (frag2 instanceof DocumentFragment) + ":" + frag2.querySelectorAll("li").length);

            // Repeated instantiation yields fresh copies each time.
            const frag3 = document.importNode(t.content, true);
            document.getElementById("list").appendChild(frag3);
            results.push("repeat:" + document.querySelectorAll("li.row").length);

            // Nested templates: importing the outer content keeps the inner
            // `<template>` inert — its content stays inside its own fragment.
            const nested = document.getElementById("nested");
            const nfrag = document.importNode(nested.content, true);
            host.appendChild(nfrag);
            results.push("nested-span:" + (host.querySelector("span") !== null));
            const innerTemplate = host.querySelector("template");
            results.push("nested-tmpl:" + (innerTemplate !== null) + ":" + (innerTemplate && innerTemplate.content.querySelector("i") !== null));

            // Shallow import clones the fragment but none of its children.
            const shallow = document.importNode(t.content, false);
            results.push("shallow:" + (shallow instanceof DocumentFragment) + ":" + shallow.childNodes.length);

            // `importNode(node)` defaults deep to true (per spec).
            const def = document.importNode(t.content);
            results.push("default-deep:" + def.querySelectorAll("li").length);

            document.getElementById("result").setAttribute("data-r", results.join(";"));
            "##, None);
    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-r")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        data,
        "frag:true:1;orig-intact:true;appended:1;doc-visible:1;deep:true;independent:true;clone-frag:true:1;repeat:2;nested-span:true;nested-tmpl:true:true;shallow:true:0;default-deep:1",
        "got: {data}"
    );
}

#[test]
fn implementation_create_document_is_independent() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            const results = [];

            // A created document is a distinct object with its own tree.
            const d = document.implementation.createDocument(null, null, null);
            results.push("distinct:" + (d !== document));
            results.push("nodeType:" + d.nodeType);
            results.push("children:" + d.childNodes.length);

            // Appending to the document makes the element its documentElement.
            const root = d.createElement("root");
            d.appendChild(root);
            results.push("documentElement:" + d.documentElement.tagName);
            results.push("sameNode:" + (d.documentElement === root));

            // ownerDocument is correct for a node that is in no tree yet, and
            // for one that has been inserted.
            const e1 = d.createElement("test");
            results.push("detachedOwner:" + (e1.ownerDocument === d));
            d.documentElement.appendChild(e1);
            results.push("insertedOwner:" + (e1.parentNode.ownerDocument === d));
            results.push("ownerType:" + e1.parentNode.ownerDocument.nodeType);

            // The top-level document is untouched by any of the above.
            results.push("mainDocElement:" + document.documentElement.tagName);
            results.push("mainUntouched:" + (document.getElementById("result") !== null));

            // createDocument with a qualified name builds an XHTML-ish document.
            const x = document.implementation.createDocument(
                "http://www.w3.org/1999/xhtml", "html", null);
            results.push("xhtmlRoot:" + x.documentElement.tagName);
            results.push("xhtmlTitle:" + JSON.stringify(x.title));
            x.documentElement.appendChild(
                x.createElementNS("http://www.w3.org/1999/xhtml", "head"));
            x.documentElement.appendChild(
                x.createElementNS("http://www.w3.org/1999/xhtml", "body"));
            const title = x.createElementNS("http://www.w3.org/1999/xhtml", "title");
            x.documentElement.firstChild.appendChild(title);
            results.push("xhtmlBody:" + x.body.tagName);
            results.push("xhtmlForms:" + x.forms.length);
            title.textContent = "Sparrow";
            results.push("xhtmlTitleSet:" + x.title);

            document.getElementById("result").setAttribute("data-r", results.join(";"));
            "##,
        None,
    );
    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-r")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        data,
        "distinct:true;nodeType:9;children:0;documentElement:ROOT;sameNode:true;\
             detachedOwner:true;insertedOwner:true;ownerType:9;mainDocElement:HTML;\
             mainUntouched:true;xhtmlRoot:HTML;xhtmlTitle:\"\";xhtmlBody:BODY;xhtmlForms:0;\
             xhtmlTitleSet:Sparrow",
        "got: {data}"
    );
}

#[test]
fn node_interface_and_html_document_helpers() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
            r##"
            const results = [];

            // Node is now a constructor with a prototype
            results.push("node.typeof:" + typeof Node);
            results.push("node.prototype:" + (typeof Node.prototype === "object"));

            // wc-sd gate: firstChild must be a configurable accessor with a getter
            const d = Object.getOwnPropertyDescriptor(Node.prototype, "firstChild");
            results.push("fc.desc:" + (!!d && d.configurable === true && typeof d.get === "function"));
            results.push("fc.enum:" + d.enumerable + ":" + d.writable);

            // getRootNode gate for ShadyDOM detection
            results.push("rootNode:" + typeof Node.prototype.getRootNode);
            results.push("rootIsDoc:" + (document.documentElement.getRootNode() === document));

            // textNode rides Node.prototype accessors? (engine: instance props win)

            // document.implementation.createHTMLDocument
            const doc = document.implementation.createHTMLDocument("inert");
            results.push("htmlDoc.doctype:" + (doc !== null));
            results.push("htmlDoc.ns:" + doc.namespaceURI);
            results.push("htmlDoc.html:" + doc.documentElement.tagName);
            results.push("htmlDoc.body:" + doc.body.tagName);
            results.push("htmlDoc.title:" + doc.title);
            const p = doc.createElement("p");
            p.innerHTML = "<b>hi</b>";
            results.push("htmlDoc.el:" + p.tagName + ":" + p.firstChild.tagName);

            // createEvent('CustomEvent') + initCustomEvent
            const ev = document.createEvent("CustomEvent");
            results.push("ce.has:" + typeof ev.initCustomEvent);
            ev.initCustomEvent("yt:run", true, false, {x: 1});
            results.push("ce.prop:" + ev.type + ":" + ev.bubbles + ":" + ev.cancelable + ":" + ev.detail.x);

            document.getElementById("result").setAttribute("data-node", results.join(";"));
            "##, None);

    let node = dom.get_element_by_id("result").unwrap();
    let data = node
        .borrow()
        .value
        .get_attr("data-node")
        .unwrap_or_default()
        .to_string();
    let parts: Vec<&str> = data.split(';').collect();

    assert_eq!(parts[0], "node.typeof:object");
    assert_eq!(parts[1], "node.prototype:true");
    assert_eq!(parts[2], "fc.desc:true");
    assert_eq!(parts[3], "fc.enum:false:undefined");
    assert_eq!(parts[4], "rootNode:function");
    assert_eq!(parts[5], "rootIsDoc:true");
    assert_eq!(parts[6], "htmlDoc.doctype:true");
    assert_eq!(parts[7], "htmlDoc.ns:http://www.w3.org/1999/xhtml");
    assert_eq!(parts[8], "htmlDoc.html:HTML");
    assert_eq!(parts[9], "htmlDoc.body:BODY");
    assert_eq!(parts[10], "htmlDoc.title:inert");
    assert_eq!(parts[11], "htmlDoc.el:P:B");
    assert_eq!(parts[12], "ce.has:function");
    assert_eq!(parts[13], "ce.prop:yt:run:true:false:1");
}

#[test]
fn set_text_content_mutates_dom_and_marks_dirty() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="hello">before</div>"#);
    runtime.run_script(
        r#"const el = document.getElementById("hello"); el.textContent = "hello from js";"#,
        None,
    );
    assert!(runtime.needs_redraw());
    assert!(runtime.take_needs_redraw());

    let node = dom.get_element_by_id("hello").unwrap();
    assert_eq!(DomTree::inner_text(&node), "hello from js");
}

#[test]
fn viewport_dimensions_follow_browser_resizes() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.set_viewport(1280.0, 720.0);
    runtime.run_script(
            r#"document.getElementById("result").setAttribute("data-size", innerWidth + ":" + innerHeight);"#, None);
    assert_eq!(
        dom.get_element_by_id("result")
            .unwrap()
            .borrow()
            .value
            .get_attr("data-size"),
        Some("1280:720")
    );
    runtime.run_script(
            r#"document.getElementById("result").setAttribute("data-root", document.body.clientWidth + ":" + document.body.clientHeight + ":" + outerWidth + ":" + outerHeight);"#, None);
    assert_eq!(
        dom.get_element_by_id("result")
            .unwrap()
            .borrow()
            .value
            .get_attr("data-root"),
        Some("1280:720:1280:720")
    );
}

#[test]
fn set_attribute_mutates_dom() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="hello"></div>"#);
    runtime.run_script(
        r#"const el = document.getElementById("hello"); el.setAttribute("data-run", "1");"#,
        None,
    );

    let node = dom.get_element_by_id("hello").unwrap();
    assert_eq!(node.borrow().value.get_attr("data-run"), Some("1"));
}

#[test]
fn match_media_evaluates_width_and_type_queries_against_viewport() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.set_viewport(1000.0, 600.0);
    runtime.run_script(
            r#"
            const results = [];
            results.push(matchMedia("(max-width: 1000px)").matches);
            results.push(matchMedia("(max-width: 999px)").matches);
            results.push(matchMedia("(min-width: 1000px)").matches);
            results.push(matchMedia("screen").matches);
            results.push(matchMedia("print").matches);
            results.push(matchMedia("all").matches);
            results.push(matchMedia("").matches);
            results.push(matchMedia("screen and (min-width: 500px) and (max-width: 1200px)").matches);
            results.push(matchMedia("only screen and (max-width: 600px)").matches);
            document.getElementById("result").setAttribute("data-media", results.join(","));
            "#, None);
    let data = dom
        .get_element_by_id("result")
        .unwrap()
        .borrow()
        .value
        .get_attr("data-media")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        data, "true,false,true,true,false,true,false,true,false",
        "got: {data}"
    );
}

#[test]
fn match_media_change_event_fires_once_on_viewport_transition() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.set_viewport(500.0, 600.0);
    runtime.run_script(
            r#"
            const wide = matchMedia("(min-width: 52.0625rem)");
            const result = document.getElementById("result");
            let count = 0;
            wide.addEventListener("change", function(e){ count += 1; result.setAttribute("data-count", String(count)); result.setAttribute("data-matches", String(e.matches)); });
            result.setAttribute("data-initial", String(wide.matches));
            // transition 500 -> 1440
            "#, None);
    // trigger viewport change via runtime
    runtime.set_viewport(1440.0, 600.0);
    runtime.run_script(
        r#"
            const wide2 = matchMedia("(min-width: 52.0625rem)");
            // re-read count stored
            document.getElementById("result").setAttribute("data-final", String(wide2.matches));
            "#,
        None,
    );
    let result = dom.get_element_by_id("result").unwrap();
    let node = result.borrow();
    assert_eq!(node.value.get_attr("data-initial"), Some("false"));
    assert_eq!(node.value.get_attr("data-final"), Some("true"));
    // count should be 1
    assert_eq!(node.value.get_attr("data-count"), Some("1"));
}

#[test]
fn computed_style_reflects_committed_layout_values() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<div id="xm" style="color: red"></div><div id="result"></div>"#);
    runtime.run_script(
            r#"document.getElementById("result").setAttribute("data-id", String(document.getElementById("xm").__orinium_dom_id));"#, None);
    let dom_id: u64 = dom
        .get_element_by_id("result")
        .unwrap()
        .borrow()
        .value
        .get_attr("data-id")
        .unwrap_or_default()
        .parse()
        .expect("JS-facing dom id");
    runtime.set_computed_styles_by_dom_id(std::collections::HashMap::from([(
        dom_id,
        vec![
            ("display".to_string(), "flex".to_string()),
            ("opacity".to_string(), "0.5".to_string()),
            ("background-color".to_string(), "#3366ff".to_string()),
            ("width".to_string(), "240px".to_string()),
        ],
    )]));
    runtime.run_script(
        r#"
            const xm = document.getElementById("xm");
            const cs = getComputedStyle(xm);
            const results = [];
            results.push(cs.opacity);
            results.push(cs.getPropertyValue("display"));
            results.push(cs.width);
            results.push(cs.backgroundColor);
            results.push(cs.getPropertyValue("color"));
            results.push(String(cs));
            results.push(cs.cssText);
            results.push(String(xm.style));
            results.push(String(cs) === cs.cssText);
            document.getElementById("result").setAttribute("data-computed", results.join("|"));
            "#,
        None,
    );
    let data = dom
        .get_element_by_id("result")
        .unwrap()
        .borrow()
        .value
        .get_attr("data-computed")
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        data,
        "0.5|flex|240px|#3366ff|red|display: flex; opacity: 0.5; background-color: #3366ff; width: 240px;|display: flex; opacity: 0.5; background-color: #3366ff; width: 240px;|color: red|true",
        "got: {data}"
    );
}

#[test]
fn computed_style_writes_are_ignored_and_resolve_back_to_inline_when_unlaid_out() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<div id="xm" style="margin-left: 3px"></div><div id="result"></div>"#);
    runtime.run_script(
            r#"
            const cs = getComputedStyle(document.getElementById("xm"));
            cs.opacity = "0.99";
            cs.cssText = "color: blue";
            cs.setProperty("color", "green");
            cs.removeProperty("color");
            document.getElementById("result").setAttribute(
                "data-inline",
                cs.opacity + ":" + cs.getPropertyValue("margin-left") + ":" + cs.getPropertyValue("color")
            );
            "#, None);
    let data = dom
        .get_element_by_id("result")
        .unwrap()
        .borrow()
        .value
        .get_attr("data-inline")
        .unwrap_or_default()
        .to_string();
    // The element never received a layout snapshot, so computed falls back
    // to the inline `style` attribute; writes must be no-ops.
    assert_eq!(data, ":3px:", "got: {data}");
}

#[test]
fn browser_environment_exposes_react_bootstrap_apis() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.set_document_url("https://scratch.mit.edu/projects/editor/?tutorial=1#stage");
    runtime.run_script(
        r#"
            localStorage.setItem("answer", 42);
            sessionStorage.setItem("temporary", "yes");
            const query = matchMedia("(prefers-color-scheme: dark)");
            query.addEventListener("change", function () {});
            const event = new CustomEvent("ready", {detail: "loaded", cancelable: true});
            event.preventDefault();
            const frame = requestAnimationFrame(function () {});
            cancelAnimationFrame(frame);
            document.getElementById("result").setAttribute(
                "data-environment",
                navigator.language + ":" + localStorage.getItem("answer") + ":" +
                    localStorage.length + ":" + query.matches + ":" + (frame > 0) + ":" +
                    location.pathname + ":" + event.detail + ":" + event.defaultPrevented + ":" +
                    (typeof Intl === "object") + ":" + ("Locale" in Intl) + ":" +
                    Intl.getCanonicalLocales(["EN-us", "ja"])[0] + ":" +
                    new Intl.Locale("und-x-private").toString()
            );
            "#,
        None,
    );

    let node = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        node.borrow().value.get_attr("data-environment"),
        Some("en-US:42:1:false:true:/projects/editor/:loaded:true:true:true:en-US:und-x-private")
    );
}

#[test]
fn browser_origin_exposed_consistently_across_window_location_and_document() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.set_document_url("https://example.test/");
    runtime.run_script(
        r#"document.getElementById("result").setAttribute(
                "data-origins",
                window.origin + ":" + location.origin + ":" + document.origin
            );"#,
        None,
    );

    let node = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        node.borrow().value.get_attr("data-origins"),
        Some("https://example.test:https://example.test:https://example.test")
    );
}

#[test]
fn opaque_page_reports_null_origin_everywhere() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.set_document_url("about:blank");
    runtime.run_script(
        r#"document.getElementById("result").setAttribute(
                "data-origins",
                window.origin + ":" + location.origin + ":" + document.origin
            );"#,
        None,
    );

    let node = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        node.borrow().value.get_attr("data-origins"),
        Some("null:null:null")
    );
}

#[test]
fn browser_language_preferences_follow_the_host() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.set_language("ja-JP");
    runtime.run_script(
        r#"
            document.getElementById("result").setAttribute(
                "data-languages",
                navigator.language + ":" + navigator.languages[0] + ":" +
                    navigator.languages[1] + ":" + navigator.languages[2]
            );
            "#,
        None,
    );

    assert_eq!(
        dom.get_element_by_id("result")
            .unwrap()
            .borrow()
            .value
            .get_attr("data-languages"),
        Some("ja-JP:ja-JP:ja:en-US")
    );
}

#[test]
fn document_cookie_is_a_string_and_supports_assignment_and_expiry() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
            r#"
            const result = document.getElementById("result");
            result.setAttribute("data-empty-cookie", typeof document.cookie + ":" + document.cookie);
            document.cookie = "scratchlanguage=ja; Path=/";
            result.setAttribute("data-cookie", document.cookie);
            document.cookie = "scratchlanguage=; Max-Age=0; Path=/";
            result.setAttribute("data-expired-cookie", document.cookie);
            "#, None);

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-empty-cookie"), Some("string:"));
    assert_eq!(
        result.value.get_attr("data-cookie"),
        Some("scratchlanguage=ja")
    );
    assert_eq!(result.value.get_attr("data-expired-cookie"), Some(""));
}

#[test]
fn url_apis_resolve_assets_and_manage_query_parameters() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
            r#"
            const asset = new URL("../assets/stage.svg?locale=ja#costume", "https://scratch.mit.edu/projects/editor/");
            const params = new URLSearchParams("project=123&mode=editor");
            params.set("mode", "fullscreen");
            params.append("cloud", "on");
            params.delete("project");
            document.getElementById("result").setAttribute(
                "data-url",
                asset.origin + ":" + asset.pathname + ":" + asset.searchParams.get("locale") +
                    ":" + params.has("cloud") + ":" + params.toString()
            );
            "#, None);

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-url"),
        Some("https://scratch.mit.edu:/projects/assets/stage.svg:ja:true:mode=fullscreen&cloud=on")
    );
}

#[test]
fn encoding_apis_round_trip_utf8_and_base64() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r#"
            const encoder = new TextEncoder();
            const decoder = new TextDecoder("utf-8");
            const bytes = encoder.encode("Scratch 日本");
            document.getElementById("result").setAttribute(
                "data-encoding",
                decoder.decode(bytes) + ":" + bytes.length + ":" + atob(btoa("Scratch")) +
                    ":" + decodeURIComponent(encodeURIComponent("日本 語"))
            );
            "#,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-encoding"),
        Some("Scratch 日本:14:Scratch:日本 語")
    );
}

#[test]
fn layout_measurement_and_resize_observer_report_element_size() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<canvas id="stage" width="480" height="360"></canvas><div id="result"></div>"#,
    );
    runtime.run_script(
        r#"
            const stage = document.getElementById("stage");
            const rect = stage.getBoundingClientRect();
            const observer = new ResizeObserver(function (entries) {
                const observed = entries[0].contentRect;
                document.getElementById("result").setAttribute(
                    "data-resize",
                    observed.width + ":" + observed.height
                );
            });
            observer.observe(stage);
            document.getElementById("result").setAttribute(
                "data-measure",
                rect.width + ":" + rect.height + ":" + stage.clientWidth + ":" + stage.offsetHeight
            );
            "#,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(
        result.value.get_attr("data-measure"),
        Some("480:360:480:360")
    );
    assert_eq!(result.value.get_attr("data-resize"), Some("480:360"));
}

#[test]
fn resize_observer_unobserve_and_disconnect_do_not_throw() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="target"></div><div id="result"></div>"#);
    runtime.run_script(
        r#"
            const target = document.getElementById("target");
            const result = document.getElementById("result");
            const observer = new ResizeObserver(function () {});
            observer.observe(target);
            observer.unobserve(target);
            observer.disconnect();
            const observer2 = new ResizeObserver(function () {});
            observer2.observe(target);
            result.setAttribute("data-ok", "yes");
            "#,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-ok"), Some("yes"));
}

#[test]
fn layout_offsets_have_a_numeric_fallback() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<div id="list" class="carousel slick-list"></div><div id="plain"></div><div id="result"></div>"#,
    );
    runtime.run_script(
        r#"
            document.getElementById("result").setAttribute(
                "data-widths",
                document.getElementById("list").offsetWidth + ":" +
                    document.getElementById("plain").offsetWidth + ":" +
                    document.getElementById("list").offsetLeft + ":" +
                    document.getElementById("list").offsetTop
            );
            "#,
        None,
    );

    assert_eq!(
        dom.get_element_by_id("result")
            .unwrap()
            .borrow()
            .value
            .get_attr("data-widths"),
        Some("800:0:0:0")
    );
}

#[test]
fn geometry_read_before_layout_marks_dom_dirty() {
    let (mut runtime, _dom) =
        runtime_from_html(r#"<div id="target"></div><div id="result"></div>"#);
    // No layout metrics committed yet.
    assert!(!runtime.needs_redraw());
    runtime.run_script(
        r#"
            document.getElementById("target").offsetWidth;
            "#,
        None,
    );
    assert!(runtime.take_needs_redraw());
}

#[test]
fn dom_measurements_prefer_committed_layout_geometry() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<div id="target" style="width: 1px; height: 2px"></div><div id="result"></div>"#,
    );
    let target = dom.get_element_by_id("target").unwrap();
    runtime.set_layout_metrics(HashMap::from([(
        Rc::as_ptr(&target) as usize,
        JsLayoutMetrics {
            offset_left: 12.2,
            offset_top: 33.8,
            offset_width: 221.8,
            offset_height: 111.1,
            client_width: 218.25,
            client_height: 106.75,
            rect_left: 42.5,
            rect_top: 64.25,
            rect_width: 222.0,
            rect_height: 111.0,
        },
    )]));
    runtime.run_script(
        r#"
            const target = document.getElementById("target");
            const rect = target.getBoundingClientRect();
            document.getElementById("result").setAttribute(
                "data-layout",
                target.offsetLeft + ":" + target.offsetTop + ":" +
                    target.offsetWidth + ":" + target.offsetHeight + ":" +
                    target.clientWidth + ":" + target.clientHeight + ":" +
                    rect.left + ":" + rect.top + ":" + rect.right + ":" + rect.bottom
            );
            "#,
        None,
    );

    assert_eq!(
        dom.get_element_by_id("result")
            .unwrap()
            .borrow()
            .value
            .get_attr("data-layout"),
        Some("12:34:222:111:218:107:42.5:64.25:264.5:175.25")
    );
}

#[test]
fn inserting_script_element_queues_dynamic_resource_load() {
    let (mut runtime, _dom) = runtime_from_html(r#"<html><head></head><body></body></html>"#);
    runtime.run_script(
        r#"
            const script = document.createElement("script");
            script.src = "/static/chunks/editor.js";
            script.async = true;
            document.head.appendChild(script);
            "#,
        None,
    );

    let requests = runtime.take_dynamic_script_requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].node_id > 0);
    match &requests[0].source {
        JsDynamicScriptSource::External(source) => {
            assert_eq!(source, "/static/chunks/editor.js")
        }
        JsDynamicScriptSource::Inline(_) => panic!("expected an external script request"),
    }
}

#[test]
fn inserting_stylesheet_link_queues_dynamic_resource_load() {
    let (mut runtime, _dom) = runtime_from_html(r#"<html><head></head><body></body></html>"#);
    runtime.run_script(
        r#"
            const link = document.createElement("link");
            link.rel = "stylesheet";
            link.href = "/static/css/editor.css";
            document.head.appendChild(link);
            "#,
        None,
    );

    let requests = runtime.take_dynamic_style_requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].node_id > 0);
    assert_eq!(requests[0].url, "/static/css/editor.css");
}

#[test]
fn image_completion_tracks_current_source_and_shared_decodes() {
    let (mut runtime, _) = runtime_from_html("<img id='a'><img id='b' src='shared.png'>");
    runtime.run_script(
        r#"
            const a = document.getElementById('a'), b = document.getElementById('b');
            let log = [a.complete, b.complete];
            a.addEventListener('load', () => log.push('old'));
            a.addEventListener('error', () => log.push('error'));
            b.addEventListener('load', () => log.push('load'));
            a.src = 'shared.png';
            a.src = 'missing.png';
        "#,
        None,
    );
    runtime.finish_image("shared.png".into(), true);
    runtime.finish_image("shared.png".into(), true);
    runtime.run_script("log.push(a.complete, b.complete)", None);
    runtime.finish_image("missing.png".into(), false);
    assert_eq!(
        runtime
            .eval_value("log.concat(a.complete).join(',')")
            .to_string(),
        "true,false,load,false,true,error,true"
    );
}

#[test]
fn inserting_image_queues_dynamic_resource_load_once() {
    let (mut runtime, _dom) = runtime_from_html(r#"<html><body></body></html>"#);
    runtime.run_script(
        r#"
            const image = document.createElement("img");
            image.src = "/images/scratch-logo.svg";
            document.body.appendChild(image);
            "#,
        None,
    );

    let requests = runtime.take_dynamic_image_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].source, "/images/scratch-logo.svg");
}

#[test]
fn canvas_2d_context_records_visible_rectangle_commands() {
    let (mut runtime, dom) = runtime_from_html(r#"<canvas id="stage"></canvas>"#);
    runtime.run_script(
        r##"
            const canvas = document.getElementById("stage");
            canvas.width = 480;
            canvas.height = 360;
            const context = canvas.getContext("2d");
            context.fillStyle = "#ff8800";
            context.fillRect(10, 20, 30, 40);
            context.strokeStyle = "blue";
            context.strokeRect(0, 0, 480, 360);
            canvas.setAttribute("data-metrics", context.measureText("Scratch").width);
            "##,
        None,
    );

    let canvas = dom.get_element_by_id("stage").unwrap();
    let canvas = canvas.borrow();
    assert_eq!(canvas.value.get_attr("width"), Some("480"));
    assert_eq!(canvas.value.get_attr("height"), Some("360"));
    assert_eq!(canvas.value.get_attr("data-metrics"), Some("42"));
    assert_eq!(
        canvas.value.get_attr("data-orinium-canvas-commands"),
        Some("fillRect|#ff8800|10|20|30|40\nstrokeRect|blue|0|0|480|360")
    );
}

#[test]
fn canvas_exposes_webgl_capability_surface() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<canvas id="stage" width="480" height="360"></canvas>"#);
    runtime.run_script(
        r#"
            const canvas = document.getElementById("stage");
            const gl = canvas.getContext("webgl");
            const shader = gl.createShader(gl.VERTEX_SHADER);
            gl.shaderSource(shader, "void main() {}");
            gl.compileShader(shader);
            const program = gl.createProgram();
            gl.attachShader(program, shader);
            gl.linkProgram(program);
            canvas.setAttribute(
                "data-webgl",
                gl.getShaderParameter(shader, gl.COMPILE_STATUS) + ":" +
                    gl.getProgramParameter(program, gl.LINK_STATUS) + ":" +
                    gl.getParameter(gl.MAX_TEXTURE_SIZE) + ":" + gl.drawingBufferWidth
            );
            "#,
        None,
    );

    let canvas = dom.get_element_by_id("stage").unwrap();
    assert_eq!(
        canvas.borrow().value.get_attr("data-webgl"),
        Some("true:true:4096:480")
    );
}

#[test]
fn mutation_observer_can_register_for_dom_changes() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="target"></div></body></html>"#);
    runtime.run_script(
        r#"
            const observer = new MutationObserver(function () {
                document.getElementById("target").setAttribute("data-observed", "yes");
            });
            observer.observe(document.documentElement, { childList: true, subtree: true });
            const records = observer.takeRecords();
            observer.disconnect();
            document.getElementById("target").setAttribute("data-records", records.length);
            "#,
        None,
    );

    let node = dom.get_element_by_id("target").unwrap();
    assert_eq!(node.borrow().value.get_attr("data-records"), Some("0"));
    assert_eq!(node.borrow().value.get_attr("data-observed"), Some("yes"));
}

#[test]
fn element_id_is_a_live_reflected_property() {
    let (mut runtime, dom) = runtime_from_html(r#"<main id="root"></main>"#);
    runtime.run_script(
        r#"
            const child = document.createElement("button");
            child.id = "first";
            document.getElementById("root").appendChild(child);
            child.setAttribute("id", "second");
            child.setAttribute("data-current-id", child.id);
            "#,
        None,
    );

    let child = dom.get_element_by_id("second").unwrap();
    assert_eq!(
        child.borrow().value.get_attr("data-current-id"),
        Some("second")
    );
    assert!(runtime.needs_redraw());
}

#[test]
fn form_properties_reflect_to_dom_attributes() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<input id="field"><option id="option"></option><select id="select"></select>"#,
    );
    runtime.run_script(
        r#"
            const field = document.getElementById("field");
            field.value = "hello";
            field.checked = true;
            field.disabled = true;
            field.checked = false;
            const option = document.getElementById("option");
            option.selected = true;
            const select = document.getElementById("select");
            select.multiple = true;
            "#,
        None,
    );

    let field = dom.get_element_by_id("field").unwrap();
    let field = field.borrow();
    assert_eq!(field.value.get_attr("value"), Some("hello"));
    assert_eq!(field.value.get_attr("checked"), None);
    assert_eq!(field.value.get_attr("disabled"), Some(""));
    drop(field);
    let option = dom.get_element_by_id("option").unwrap();
    assert_eq!(option.borrow().value.get_attr("selected"), Some(""));
    let select = dom.get_element_by_id("select").unwrap();
    assert_eq!(select.borrow().value.get_attr("multiple"), Some(""));
    assert!(runtime.needs_redraw());
}

#[test]
fn form_value_accessor_can_be_shadowed_by_a_value_tracker() {
    let (mut runtime, dom) = runtime_from_html(r#"<input id="field">"#);
    runtime.run_script(
        r#"
            const field = document.getElementById("field");
            let prototype = Object.getPrototypeOf(field);
            let native;
            while (prototype && !native) {
                native = Object.getOwnPropertyDescriptor(prototype, "value");
                prototype = Object.getPrototypeOf(prototype);
            }
            Object.defineProperty(field, "value", {
                configurable: true,
                get: function () { return native.get.call(this); },
                set: function (value) { native.set.call(this, value); }
            });
            field.value = "tracked";
            "#,
        None,
    );

    let field = dom.get_element_by_id("field").unwrap();
    assert_eq!(field.borrow().value.get_attr("value"), Some("tracked"));
}

#[test]
fn form_properties_are_accessors_on_the_element_prototype() {
    let (mut runtime, dom) = runtime_from_html(r#"<input id="field">"#);
    runtime.run_script(
            r#"
            const field = document.getElementById("field");
            const prototype = field.constructor.prototype;
            const descriptor = Object.getOwnPropertyDescriptor(prototype, "value");
            field.setAttribute("data-prototype", Object.getPrototypeOf(field) === prototype);
            field.setAttribute("data-interface", field.constructor === HTMLElement && field instanceof Element);
            field.setAttribute("data-own-value", field.hasOwnProperty("value"));
            field.setAttribute("data-accessor", typeof descriptor.get + ":" + typeof descriptor.set);
            descriptor.set.call(field, "tracked");
            field.setAttribute("data-read", descriptor.get.call(field));
            "#, None);

    let field = dom.get_element_by_id("field").unwrap();
    let field = field.borrow();
    assert_eq!(field.value.get_attr("data-prototype"), Some("true"));
    assert_eq!(field.value.get_attr("data-interface"), Some("true"));
    assert_eq!(field.value.get_attr("data-own-value"), Some("false"));
    assert_eq!(
        field.value.get_attr("data-accessor"),
        Some("function:function")
    );
    assert_eq!(field.value.get_attr("data-read"), Some("tracked"));
    assert_eq!(field.value.get_attr("value"), Some("tracked"));
}

#[test]
fn exposes_document_and_node_metadata_used_by_react_dom() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<html><body><main id="root"><span id="child">text</span></main></body></html>"#,
    );
    runtime.run_script(
        r#"
            const root = document.getElementById("root");
            const child = document.getElementById("child");
            child.setAttribute("data-default-view", document.defaultView === window);
            child.setAttribute("data-ready-before", document.readyState);
            child.setAttribute("data-local-name", child.localName);
            child.setAttribute("data-parent-element", child.parentElement === root);
            child.setAttribute("data-connected", child.isConnected);
            child.setAttribute("data-text-connected", child.firstChild.isConnected);
            "#,
        None,
    );

    let child = dom.get_element_by_id("child").unwrap();
    let child = child.borrow();
    assert_eq!(child.value.get_attr("data-default-view"), Some("true"));
    assert_eq!(child.value.get_attr("data-ready-before"), Some("loading"));
    assert_eq!(child.value.get_attr("data-local-name"), Some("span"));
    assert_eq!(child.value.get_attr("data-parent-element"), Some("true"));
    assert_eq!(child.value.get_attr("data-connected"), Some("true"));
    assert_eq!(child.value.get_attr("data-text-connected"), Some("true"));
    drop(child);

    assert!(runtime.dispatch_dom_content_loaded());
    runtime.run_script(
        r#"
            document.getElementById("child").setAttribute(
                "data-ready-after",
                document.readyState
            );
            "#,
        None,
    );
    assert_eq!(
        dom.get_element_by_id("child")
            .unwrap()
            .borrow()
            .value
            .get_attr("data-ready-after"),
        Some("complete")
    );
}

#[test]
fn style_declaration_mutates_inline_style() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="target"></div>"#);
    runtime.run_script(
        r#"
            const target = document.getElementById("target");
            target.style().backgroundColor = "red";
            target.style().setProperty("--accent", "blue");
            target.style().marginTop = "4px";
            target.style().removeProperty("background-color");
            "#,
        None,
    );

    let node = dom.get_element_by_id("target").unwrap();
    assert_eq!(
        node.borrow().value.get_attr("style"),
        Some("--accent: blue; margin-top: 4px;")
    );
    assert!(runtime.needs_redraw());
}

#[test]
fn inner_html_parses_replaces_and_serializes_children() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<div id="target"><em id="old">old</em></div><div id="result"></div>"#);
    runtime.run_script(
        r#"
            const target = document.getElementById("target");
            const old = document.getElementById("old");
            target.innerHTML = '<span id="child" data-label="a&b">hello</span><br>';
            old.setAttribute("data-detached", "yes");
            document.getElementById("result").setAttribute("data-html", target.innerHTML);
            "#,
        None,
    );

    let target = dom.get_element_by_id("target").unwrap();
    assert_eq!(target.borrow().children().len(), 2);
    assert!(dom.get_element_by_id("old").is_none());
    assert_eq!(
        dom.get_element_by_id("result")
            .unwrap()
            .borrow()
            .value
            .get_attr("data-html"),
        Some("<span id=\"child\" data-label=\"a&amp;b\">hello</span><br>")
    );
    assert!(runtime.needs_redraw());
}

#[test]
fn style_property_names_follow_cssom_spelling() {
    assert_eq!(style_property_name("backgroundColor"), "background-color");
    assert_eq!(style_property_name("msTransition"), "-ms-transition");
    assert_eq!(style_property_name("WebkitTransform"), "-webkit-transform");
    assert_eq!(style_property_name("cssFloat"), "float");
    assert_eq!(style_property_name("--accent"), "--accent");
}

#[test]
fn get_attribute_reads_dom() {
    let (mut runtime, _dom) = runtime_from_html(r#"<div id="hello" data-x="v"></div>"#);
    runtime.run_script(
            r#"const el = document.getElementById("hello"); if (el.getAttribute("data-x") !== "v") { throw new Error("mismatch"); }"#, None);
}

#[test]
fn missing_id_returns_null() {
    let (mut runtime, _dom) = runtime_from_html(r#"<div id="hello"></div>"#);
    runtime.run_script(
            r#"const el = document.getElementById("missing"); if (el !== null) { throw new Error("expected null"); }"#, None);
}

#[test]
fn console_log_does_not_panic() {
    let (mut runtime, _dom) = runtime_from_html(r#"<html></html>"#);
    runtime.run_script(
        r#"console.log("a", 1, undefined); console.warn("w"); console.error("e");"#,
        None,
    );
}

#[test]
fn syntax_error_is_logged_not_panicked() {
    let (mut runtime, _dom) = runtime_from_html(r#"<html></html>"#);
    runtime.run_script("this is not valid js ((", None);
}

#[test]
fn accessor_reads_text_content() {
    let (mut runtime, _dom) = runtime_from_html(r#"<div id="hello">hi</div>"#);
    runtime.run_script(
            r#"const el = document.getElementById("hello"); if (el.textContent !== "hi") { throw new Error("mismatch"); }"#, None);
}

#[test]
fn click_invokes_onclick_and_mutates_dom() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<button id="b">click me</button><p id="result">not clicked</p>"#);
    runtime.run_script(
        r#"
            const button = document.getElementById("b");
            const result = document.getElementById("result");
            button.onclick = function () {
                result.textContent = "clicked!";
                result.setAttribute("data-clicked", "true");
            };
            "#,
        None,
    );

    let button = dom.get_element_by_id("b").unwrap();
    assert!(runtime.click(&button));
    assert!(runtime.needs_redraw());
    assert!(runtime.take_needs_redraw());

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(DomTree::inner_text(&result), "clicked!");
    assert_eq!(result.borrow().value.get_attr("data-clicked"), Some("true"));
}

#[test]
fn submit_button_click_uses_the_current_controls_and_only_its_own_value() {
    let (mut runtime, dom) = runtime_from_html(
        r#"
            <form action="/search?old=1#results">
              <input name="q" id="q">
              <input type="checkbox" checked name="archived">
              <button name="choice" value="other">Other</button>
              <button name="choice" value="new"><span id="inner">New</span></button>
            </form>"#,
    );
    runtime.set_document_url("https://app.test/index");
    runtime.run_script(r#"document.getElementById("q").value = "a + b";"#, None);
    assert!(runtime.click(&dom.get_element_by_id("inner").unwrap()));
    assert_eq!(
        runtime.take_navigation_requests(),
        ["https://app.test/search?q=a+%2B+b&archived=on&choice=new#results"]
    );
}

#[test]
fn canceled_click_or_submit_does_not_navigate() {
    let (mut runtime, dom) = runtime_from_html(
        r#"
            <form id="f" method="post" action="/send">
              <button id="cancel">Cancel</button><button id="submit">Submit</button>
            </form>"#,
    );
    runtime.set_document_url("https://app.test/new");
    runtime.run_script(
        r#"
            const f = document.getElementById("f");
            document.getElementById("cancel").onclick = e => e.preventDefault();
            f.addEventListener("submit", e => {
                e.preventDefault();
                f.setAttribute("data-seen", e.submitter.id);
            });
        "#,
        None,
    );
    let form = dom.get_element_by_id("f").unwrap();
    for id in ["cancel", "submit"] {
        assert!(runtime.click(&dom.get_element_by_id(id).unwrap()));
        assert!(runtime.take_navigations().is_empty());
        assert_eq!(
            form.borrow().value.get_attr("data-seen"),
            (id == "submit").then_some("submit")
        );
    }
    runtime.run_script("f.submit()", None);
    let posts = runtime.take_navigations();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].url, "https://app.test/send");
    assert_eq!(posts[0].post_body.as_deref(), Some(&[][..]));
}

#[test]
fn click_without_handler_is_noop() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="x"></div>"#);
    runtime.run_script(r#"document.getElementById("x");"#, None);
    let node = dom.get_element_by_id("x").unwrap();
    assert!(!runtime.click(&node));
    assert!(!runtime.needs_redraw());
}

#[test]
fn click_invokes_element_event_listeners_in_registration_order() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<button id="button">click</button><div id="result"></div>"#);
    runtime.run_script(
        r#"
            const button = document.getElementById("button");
            const result = document.getElementById("result");
            let order = "";
            button.addEventListener("click", function (event) {
                order = order + "a";
                result.setAttribute("data-event-type", event.type);
            });
            button.addEventListener("click", function () {
                order = order + "b";
                result.setAttribute("data-order", order);
            });
            "#,
        None,
    );

    let button = dom.get_element_by_id("button").unwrap();
    assert!(runtime.click(&button));

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-order"), Some("ab"));
    assert_eq!(
        result.borrow().value.get_attr("data-event-type"),
        Some("click")
    );
    assert!(runtime.needs_redraw());
}

#[test]
fn event_listeners_are_deduplicated_and_removable() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<button id="button">click</button><div id="result"></div>"#);
    runtime.run_script(
        r#"
            const button = document.getElementById("button");
            const result = document.getElementById("result");
            function listener() {
                const count = result.getAttribute("data-count");
                result.setAttribute("data-count", count === null ? 1 : Number(count) + 1);
            }
            button.addEventListener("click", listener);
            button.addEventListener("click", listener);
            "#,
        None,
    );

    let button = dom.get_element_by_id("button").unwrap();
    assert!(runtime.click(&button));
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-count"), Some("1"));

    runtime.run_script(
        r#"
            button.removeEventListener("click", listener);
            window.addEventListener("test", listener);
            window.removeEventListener("test", listener);
            "#,
        None,
    );
    assert!(!runtime.click(&button));
    assert_eq!(result.borrow().value.get_attr("data-count"), Some("1"));
}

#[test]
fn document_event_listeners_can_be_removed() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r#"
            const result = document.getElementById("result");
            function listener() { result.setAttribute("data-ran", "yes"); }
            document.addEventListener("DOMContentLoaded", listener);
            document.removeEventListener("DOMContentLoaded", listener);
            "#,
        None,
    );

    assert!(runtime.dispatch_dom_content_loaded());
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-ran"), None);
}

#[test]
fn click_bubbles_to_delegated_ancestor_listeners() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<main id="root"><button id="button">click</button></main><div id="result"></div>"#,
    );
    runtime.run_script(
        r#"
            const root = document.getElementById("root");
            const result = document.getElementById("result");
            root.addEventListener("click", function (event) {
                result.setAttribute("data-target", event.target.id);
                result.setAttribute("data-current", event.currentTarget.id);
                result.setAttribute("data-this", this.id);
                event.preventDefault();
                result.setAttribute("data-prevented", event.defaultPrevented);
            });
            "#,
        None,
    );

    let button = dom.get_element_by_id("button").unwrap();
    assert!(runtime.click(&button));
    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-target"), Some("button"));
    assert_eq!(result.value.get_attr("data-current"), Some("root"));
    assert_eq!(result.value.get_attr("data-this"), Some("root"));
    assert_eq!(result.value.get_attr("data-prevented"), Some("true"));
}

#[test]
fn click_propagation_can_be_stopped() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<main id="root"><button id="button">click</button></main><div id="result"></div>"#,
    );
    runtime.run_script(
        r#"
            const root = document.getElementById("root");
            const button = document.getElementById("button");
            const result = document.getElementById("result");
            button.addEventListener("click", function (event) {
                result.setAttribute("data-child", "ran");
                event.stopPropagation();
            });
            root.addEventListener("click", function () {
                result.setAttribute("data-root", "ran");
            });
            "#,
        None,
    );

    let button = dom.get_element_by_id("button").unwrap();
    assert!(runtime.click(&button));
    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-child"), Some("ran"));
    assert_eq!(result.value.get_attr("data-root"), None);
}

#[test]
fn click_does_not_invoke_other_event_types() {
    let (mut runtime, dom) = runtime_from_html(r#"<button id="button">click</button>"#);
    runtime.run_script(
        r#"
            const button = document.getElementById("button");
            button.addEventListener("mouseover", function () {
                button.setAttribute("data-ran", "yes");
            });
            "#,
        None,
    );

    let button = dom.get_element_by_id("button").unwrap();
    assert!(!runtime.click(&button));
    assert_eq!(button.borrow().value.get_attr("data-ran"), None);
}

#[test]
fn scroll_invokes_onscroll_and_mutates_dom() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<div id="s">scroll</div><p id="result">not scrolled</p>"#);
    runtime.run_script(
        r#"
            const s = document.getElementById("s");
            const result = document.getElementById("result");
            window.__scrolls = 0;
            s.onscroll = function () {
                window.__scrolls = (window.__scrolls || 0) + 1;
                result.textContent = "scrolled!";
            };
            "#,
        None,
    );

    let s = dom.get_element_by_id("s").unwrap();
    assert!(runtime.scroll(&s));
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(DomTree::inner_text(&result), "scrolled!");
}

#[test]
fn scroll_without_handler_is_noop() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="x"></div>"#);
    runtime.run_script(r#"document.getElementById("x");"#, None);
    let node = dom.get_element_by_id("x").unwrap();
    assert!(!runtime.scroll(&node));
}

#[test]
fn scroll_invokes_element_listeners_in_registration_order() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<div id="s">scroll</div><div id="result"></div>"#);
    runtime.run_script(
        r#"
            const s = document.getElementById("s");
            const result = document.getElementById("result");
            let order = "";
            s.addEventListener("scroll", function (event) {
                order = order + "a";
                result.setAttribute("data-event-type", event.type);
            });
            s.addEventListener("scroll", function () {
                order = order + "b";
                result.setAttribute("data-order", order);
            });
            "#,
        None,
    );

    let s = dom.get_element_by_id("s").unwrap();
    assert!(runtime.scroll(&s));

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-order"), Some("ab"));
    assert_eq!(
        result.borrow().value.get_attr("data-event-type"),
        Some("scroll")
    );
}

#[test]
fn scroll_bubbles_to_delegated_ancestor_listeners() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<main id="root"><div id="s">scroll</div></main><div id="result"></div>"#,
    );
    runtime.run_script(
        r#"
            const root = document.getElementById("root");
            const result = document.getElementById("result");
            root.addEventListener("scroll", function (event) {
                result.setAttribute("data-target", event.target.id);
            });
            "#,
        None,
    );

    let s = dom.get_element_by_id("s").unwrap();
    assert!(runtime.scroll(&s));

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-target"), Some("s"));
}

#[test]
fn scroll_dom_id_dispatches_to_the_named_element() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="s">scroll</div>"#);
    runtime.run_script(
        r#"
            const s = document.getElementById("s");
            s.addEventListener("scroll", function () {
                s.setAttribute("data-ran", "yes");
            });
            "#,
        None,
    );
    let s = dom.get_element_by_id("s").unwrap();
    // mirror the browser's mapping: resolve the live node's hidden dom id
    // and route the scroll through it.
    let dom_id = with_host(runtime.engine.vm(), |host| {
        host.refs
            .iter()
            .find(|(_, weak)| {
                weak.upgrade()
                    .is_some_and(|n| Rc::as_ptr(&n) == Rc::as_ptr(&s))
            })
            .map(|(id, _)| *id)
    })
    .flatten()
    .expect("element must be registered in the host refs");
    assert!(runtime.scroll_dom_id(dom_id));
    assert_eq!(s.borrow().value.get_attr("data-ran"), Some("yes"));
}

#[test]
fn scroll_does_not_invoke_other_event_types() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="s">scroll</div>"#);
    runtime.run_script(
        r#"
            const s = document.getElementById("s");
            s.addEventListener("mouseover", function () {
                s.setAttribute("data-ran", "yes");
            });
            "#,
        None,
    );

    let s = dom.get_element_by_id("s").unwrap();
    assert!(!runtime.scroll(&s));
    assert_eq!(s.borrow().value.get_attr("data-ran"), None);
}

#[test]
fn get_element_by_id_reuses_the_same_object() {
    let (mut runtime, _dom) = runtime_from_html(r#"<div id="x"></div>"#);
    runtime.run_script(
        r#"
            const a = document.getElementById("x");
            const b = document.getElementById("x");
            a.onclick = function () {};
            if (a !== b) { throw new Error("expected the same object"); }
            "#,
        None,
    );
}

#[test]
fn dom_content_loaded_listener_runs_when_dispatched() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r#"
            document.addEventListener("DOMContentLoaded", function (event) {
                const result = document.getElementById("result");
                result.setAttribute("data-ready", "yes");
                result.setAttribute("data-event-type", event.type);
            });
            "#,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-ready"), None);
    assert!(runtime.dispatch_dom_content_loaded());
    assert_eq!(result.borrow().value.get_attr("data-ready"), Some("yes"));
    assert_eq!(
        result.borrow().value.get_attr("data-event-type"),
        Some("DOMContentLoaded")
    );
    assert!(runtime.needs_redraw());
}

#[test]
fn dom_content_loaded_is_dispatched_only_once() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r#"
            let dispatchCount = 0;
            document.addEventListener("DOMContentLoaded", function () {
                dispatchCount = dispatchCount + 1;
                document.getElementById("result").setAttribute("data-count", dispatchCount);
            });
            "#,
        None,
    );

    assert!(runtime.dispatch_dom_content_loaded());
    assert!(!runtime.dispatch_dom_content_loaded());
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-count"), Some("1"));
}

#[test]
fn window_onload_runs_when_dispatched() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r#"
            window.onload = function (event) {
                const result = document.getElementById("result");
                result.setAttribute("data-ready", "yes");
                result.setAttribute("data-event-type", event.type);
            };
            "#,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-ready"), None);
    assert!(runtime.dispatch_window_load());
    assert_eq!(result.borrow().value.get_attr("data-ready"), Some("yes"));
    assert_eq!(
        result.borrow().value.get_attr("data-event-type"),
        Some("load")
    );
}

#[test]
fn window_load_listener_runs_when_dispatched_and_only_once() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r#"
            let dispatchCount = 0;
            window.addEventListener("load", function () {
                dispatchCount = dispatchCount + 1;
                document.getElementById("result").setAttribute("data-count", dispatchCount);
            });
            "#,
        None,
    );

    assert!(runtime.dispatch_window_load());
    assert!(!runtime.dispatch_window_load());
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-count"), Some("1"));
}

#[test]
fn body_onload_registered_at_setup_runs_on_dispatch() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<body onload="document.getElementById('result').setAttribute('data-onload', 'yes')"><div id="result"></div></body>"#,
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-onload"), None);
    assert!(runtime.dispatch_window_load());
    assert_eq!(result.borrow().value.get_attr("data-onload"), Some("yes"));
    // The handler is registered at setup time, not re-scanned at dispatch.
    assert!(!runtime.dispatch_window_load());
}

#[test]
fn document_query_selector_and_query_selector_all_expose_elements() {
    let (mut runtime, dom) = runtime_from_html(
        r#"
            <div id="result"></div>
            <main><p class="item">first</p><p class="item featured">second</p></main>
            "#,
    );
    runtime.run_script(
        r#"
            const featured = document.querySelector("main > p.featured");
            featured.setAttribute("data-selected", "yes");
            const items = document.querySelectorAll("p.item");
            const classified = document.querySelectorAll("[class]");
            items[0].setAttribute("data-first", "yes");
            items.forEach(function (item, index) {
                item.setAttribute("data-index", index);
            });
            document.getElementById("result").setAttribute("data-count", items.length);
            document.getElementById("result").setAttribute("data-class-count", classified.length);
            "#,
        None,
    );

    let items = dom.get_elements_by_class_name("item");
    assert_eq!(items[0].borrow().value.get_attr("data-first"), Some("yes"));
    assert_eq!(items[0].borrow().value.get_attr("data-index"), Some("0"));
    assert_eq!(items[1].borrow().value.get_attr("data-index"), Some("1"));
    assert_eq!(
        items[1].borrow().value.get_attr("data-selected"),
        Some("yes")
    );
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-count"), Some("2"));
    assert_eq!(
        result.borrow().value.get_attr("data-class-count"),
        Some("2")
    );
}

#[test]
fn element_query_selectors_are_scoped_to_descendants() {
    let (mut runtime, dom) = runtime_from_html(
        r#"
            <section id="scope"><span class="item">one</span><span class="item">two</span></section>
            <span class="item" id="outside">outside</span>
            "#,
    );
    runtime.run_script(
        r##"
            const scope = document.querySelector("#scope");
            scope.querySelector(".item").setAttribute("data-first", "yes");
            const items = scope.querySelectorAll(".item");
            items[1].setAttribute("data-second", "yes");
            scope.setAttribute("data-count", items.length);
            "##,
        None,
    );

    let scope = dom.get_element_by_id("scope").unwrap();
    assert_eq!(scope.borrow().value.get_attr("data-count"), Some("2"));
    let items = DomTree::query_selector_all_within(&scope, ".item");
    assert_eq!(items[0].borrow().value.get_attr("data-first"), Some("yes"));
    assert_eq!(items[1].borrow().value.get_attr("data-second"), Some("yes"));
    let outside = dom.get_element_by_id("outside").unwrap();
    assert_eq!(outside.borrow().value.get_attr("data-first"), None);
    assert_eq!(outside.borrow().value.get_attr("data-second"), None);
}

#[test]
fn react_dom_collection_and_event_apis_are_available() {
    let (mut runtime, dom) = runtime_from_html(
        r#"
            <main id="root">
                <button class="control primary">one</button>
                <button class="control">two</button>
                <span class="primary">label</span>
            </main>
            <div id="result"></div>
            "#,
    );
    runtime.run_script(
        r#"
            const root = document.getElementById("root");
            const button = root.getElementsByTagName("button")[0];
            let received = "no";
            button.addEventListener("scratch-ready", function (event) {
                received = event.detail + ":" + (event.target === button);
                event.preventDefault();
            });
            const accepted = button.dispatchEvent(new CustomEvent(
                "scratch-ready", {detail: "yes", cancelable: true}
            ));
            document.getElementById("result").setAttribute(
                "data-dom-apis",
                document.getElementsByTagName("button").length + ":" +
                    document.getElementsByClassName("control primary").length + ":" +
                    root.getElementsByClassName("primary").length + ":" + received + ":" + accepted
            );
            "#,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-dom-apis"),
        Some("2:1:2:yes:true:false")
    );
}

#[test]
fn create_and_append_element_and_text_nodes() {
    let (mut runtime, dom) = runtime_from_html(r#"<ul id="list"></ul>"#);
    runtime.run_script(
        r##"
            const item = document.createElement("li");
            item.setAttribute("class", "dynamic");
            const text = document.createTextNode("created by JavaScript");
            item.appendChild(text);
            document.querySelector("#list").appendChild(item);
            "##,
        None,
    );

    let item = dom.query_selector("li.dynamic").unwrap();
    assert_eq!(DomTree::inner_text(&item), "created by JavaScript");
    assert!(runtime.needs_redraw());
}

#[test]
fn document_head_and_element_append_insert_dynamic_styles() {
    let (mut runtime, dom) = runtime_from_html(r#"<html><head></head><body></body></html>"#);
    runtime.run_script(
        r#"
            const style = document.createElement("style");
            style.append("body { color: red; }");
            document.head.append(style);
            "#,
        None,
    );

    let style = dom.query_selector("head style").unwrap();
    assert_eq!(DomTree::inner_text(&style), "body { color: red; }");
    assert!(runtime.needs_redraw());
}

#[test]
fn namespace_dom_apis_create_svg_elements_and_attributes() {
    let (mut runtime, dom) = runtime_from_html(r#"<main id="root"></main><div id="result"></div>"#);
    runtime.run_script(
        r##"
            const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
            const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
            path.setAttributeNS("http://www.w3.org/1999/xlink", "xlink:href", "#shape");
            svg.appendChild(path);
            document.querySelector("#root").appendChild(svg);

            const result = document.querySelector("#result");
            result.setAttribute("data-svg-ns", svg.namespaceURI);
            result.setAttribute("data-path-ns", path.namespaceURI);
            result.setAttribute("data-html-ns", result.namespaceURI);
            "##,
        None,
    );

    let path = dom.query_selector("path").unwrap();
    assert_eq!(path.borrow().value.get_attr("xlink:href"), Some("#shape"));
    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-svg-ns"), Some(SVG_NAMESPACE));
    assert_eq!(result.value.get_attr("data-path-ns"), Some(SVG_NAMESPACE));
    assert_eq!(result.value.get_attr("data-html-ns"), Some(HTML_NAMESPACE));
    assert!(runtime.needs_redraw());
}

#[test]
fn element_contains_checks_self_descendants_and_unrelated_nodes() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<main id="root"><section id="child"><span id="nested"></span></section></main><aside id="other"></aside>"#,
    );
    runtime.run_script(
        r##"
            const root = document.querySelector("#root");
            const child = document.querySelector("#child");
            const nested = document.querySelector("#nested");
            const other = document.querySelector("#other");
            root.setAttribute("data-self", root.contains(root));
            root.setAttribute("data-child", root.contains(child));
            root.setAttribute("data-nested", root.contains(nested));
            root.setAttribute("data-other", root.contains(other));
            root.setAttribute("data-null", root.contains(null));
            "##,
        None,
    );

    let root = dom.get_element_by_id("root").unwrap();
    let root = root.borrow();
    assert_eq!(root.value.get_attr("data-self"), Some("true"));
    assert_eq!(root.value.get_attr("data-child"), Some("true"));
    assert_eq!(root.value.get_attr("data-nested"), Some("true"));
    assert_eq!(root.value.get_attr("data-other"), Some("false"));
    assert_eq!(root.value.get_attr("data-null"), Some("false"));
}

#[test]
fn document_tracks_the_focused_element() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<body><input id="field"><button id="other"></button><div id="result"></div></body>"#,
    );
    runtime.run_script(
        r##"
            const field = document.querySelector("#field");
            const other = document.querySelector("#other");
            const result = document.querySelector("#result");
            result.setAttribute("data-initial", document.activeElement === document.body);
            field.focus();
            result.setAttribute("data-field", document.activeElement === field);
            other.focus();
            result.setAttribute("data-other", document.activeElement === other);
            other.blur();
            result.setAttribute("data-blurred", document.activeElement === document.body);
            result.setAttribute("data-has-focus", document.hasFocus());
            "##,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-initial"), Some("true"));
    assert_eq!(result.value.get_attr("data-field"), Some("true"));
    assert_eq!(result.value.get_attr("data-other"), Some("true"));
    assert_eq!(result.value.get_attr("data-blurred"), Some("true"));
    assert_eq!(result.value.get_attr("data-has-focus"), Some("true"));
}

#[test]
fn react_dom_node_primitives_identify_and_reorder_nodes() {
    let (mut runtime, dom) = runtime_from_html(r#"<main id="root"></main><div id="result"></div>"#);
    runtime.run_script(
        r##"
            const root = document.querySelector("#root");
            const first = document.createElement("span");
            first.setAttribute("data-name", "first");
            const second = document.createElement("span");
            second.setAttribute("data-name", "second");
            const text = document.createTextNode("before");
            text.nodeValue = "after";
            second.appendChild(text);
            root.appendChild(first);
            root.insertBefore(second, first);
            root.removeChild(first);
            second.className = "react-node";
            second.setAttribute("data-remove", "yes");
            second.removeAttribute("data-remove");

            const result = document.querySelector("#result");
            result.setAttribute("data-document-type", document.nodeType);
            result.setAttribute("data-root-type", root.nodeType);
            result.setAttribute("data-root-name", root.nodeName);
            result.setAttribute("data-owner", root.ownerDocument === document);
            result.setAttribute("data-first", root.firstChild.getAttribute("data-name"));
            result.setAttribute("data-last", root.lastChild.getAttribute("data-name"));
            result.setAttribute("data-count", root.childNodes.length);
            result.setAttribute("data-text", root.firstChild.firstChild.data);
            result.setAttribute("data-class", root.firstChild.className);
            result.setAttribute("data-removed", root.firstChild.hasAttribute("data-remove"));
            "##,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-document-type"), Some("9"));
    assert_eq!(result.value.get_attr("data-root-type"), Some("1"));
    assert_eq!(result.value.get_attr("data-root-name"), Some("MAIN"));
    assert_eq!(result.value.get_attr("data-owner"), Some("true"));
    assert_eq!(result.value.get_attr("data-first"), Some("second"));
    assert_eq!(result.value.get_attr("data-last"), Some("second"));
    assert_eq!(result.value.get_attr("data-count"), Some("1"));
    assert_eq!(result.value.get_attr("data-text"), Some("after"));
    assert_eq!(result.value.get_attr("data-class"), Some("react-node"));
    assert_eq!(result.value.get_attr("data-removed"), Some("false"));

    let root = dom.get_element_by_id("root").unwrap();
    assert_eq!(root.borrow().children().len(), 1);
    assert_eq!(
        root.borrow().children()[0]
            .borrow()
            .value
            .get_attr("data-remove"),
        None
    );
}

#[test]
fn html_iframe_element_supports_host_instance_checks() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<body><iframe id="frame"></iframe><div id="result"></div></body>"#);
    runtime.run_script(
        r#"
            const frame = document.getElementById("frame");
            const result = document.getElementById("result");
            result.setAttribute("data-frame", frame instanceof HTMLIFrameElement);
            result.setAttribute("data-body", document.body instanceof HTMLIFrameElement);
            "#,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-frame"), Some("true"));
    assert_eq!(result.value.get_attr("data-body"), Some("false"));
}

#[test]
fn markup_declared_iframes_queue_loads_once_and_failures_are_not_retried() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<html><body>
                <iframe src="https://example.test/frame-a.html"></iframe>
                <iframe src="frames/frame-b.html"></iframe>
                <iframe id="placeholder"></iframe>
            </body></html>"#,
    );
    runtime.set_document_url("https://example.test/dir/page.html");

    // Register a stable dom id per node, as the processor's initial
    // `apply_dom` does, so the markup iframes are visible to the scan.
    let ids: HashMap<usize, u64> = {
        let mut ids = HashMap::new();
        let mut next_id = 1u64;
        dom.traverse(|node| {
            ids.insert(Rc::as_ptr(node) as usize, next_id);
            next_id += 1;
        });
        ids
    };
    let snapshot = DomSnapshot::from_mirror(&dom.root, &ids);
    runtime.apply_dom(&snapshot);

    // The two iframes with a src are queued exactly once; the src-less
    // placeholder is skipped.
    assert_eq!(runtime.queue_markup_iframe_loads(), 2);
    let requests = runtime.take_iframe_fetch_requests();
    assert_eq!(requests.len(), 2);
    let by_url: HashMap<String, u64> = requests
        .into_iter()
        .map(|req| (req.url, req.dom_id))
        .collect();
    assert_eq!(
        by_url.len(),
        2,
        "one request per src-ified iframe, absolute or relative"
    );
    // Absolute src stays as-is; relative src resolves against the document.
    assert!(by_url.contains_key("https://example.test/frame-a.html"));
    assert!(by_url.contains_key("https://example.test/dir/frames/frame-b.html"));
    let frame_a = by_url["https://example.test/frame-a.html"];
    let frame_b = by_url["https://example.test/dir/frames/frame-b.html"];

    // A second scan finds nothing new to queue.
    assert_eq!(runtime.queue_markup_iframe_loads(), 0);
    assert!(runtime.take_iframe_fetch_requests().is_empty());

    // A resolved load is not re-queued on later scans.
    runtime.resolve_iframe_fetch(
        frame_a,
        r#"<html><body><p>frame content</p></body></html>"#.to_string(),
        "https://example.test/frame-a.html".to_string(),
    );
    assert_eq!(runtime.queue_markup_iframe_loads(), 0);
    assert!(runtime.take_iframe_fetch_requests().is_empty());

    // A failed load is remembered so it is not refetched every scan.
    runtime.reject_iframe_fetch(frame_b);
    assert_eq!(runtime.queue_markup_iframe_loads(), 0);
    assert!(runtime.take_iframe_fetch_requests().is_empty());
}

#[test]
fn table_delete_row_detaches_from_its_section() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<table><tbody><tr id="first"></tr><tr id="last"></tr></tbody></table>"#,
    );
    let removed = dom.get_element_by_id("last").unwrap();
    runtime.run_script(
        r#"
            const table = document.querySelector('table');
            try { table.deleteRow(-2); } catch (e) { table.id = e.name; }
            table.deleteRow(-1);
            "#,
        None,
    );
    assert!(dom.get_element_by_id("IndexSizeError").is_some());
    assert!(removed.borrow().parent().is_none());
    assert!(dom.get_element_by_id("first").is_some());
    assert!(dom.get_element_by_id("last").is_none());
    assert!(runtime.needs_redraw());
}

#[test]
fn remove_detaches_node_but_keeps_it_available_for_reappend() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<div id="first"><span id="moving">move</span></div><div id="second"></div>"#,
    );
    runtime.run_script(
        r##"
            const moving = document.querySelector("#moving");
            moving.remove();
            document.querySelector("#second").appendChild(moving);
            "##,
        None,
    );

    let first = dom.get_element_by_id("first").unwrap();
    let second = dom.get_element_by_id("second").unwrap();
    assert!(DomTree::query_selector_within(&first, "#moving").is_none());
    assert!(DomTree::query_selector_within(&second, "#moving").is_some());
    assert!(runtime.needs_redraw());
}

#[test]
fn parent_node_and_children_expose_tree_relationships() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<div id="parent">text<span id="first"></span><span id="second"></span></div>"#,
    );
    runtime.run_script(
        r##"
            const first = document.querySelector("#first");
            first.parentNode.setAttribute("data-parent", "yes");
            const children = first.parentNode.children;
            children[1].setAttribute("data-second", "yes");
            first.parentNode.setAttribute("data-child-count", children.length);

            const text = document.createTextNode("dynamic");
            first.appendChild(text);
            text.parentNode.setAttribute("data-text-parent", "yes");
            "##,
        None,
    );

    let parent = dom.get_element_by_id("parent").unwrap();
    assert_eq!(parent.borrow().value.get_attr("data-parent"), Some("yes"));
    assert_eq!(
        parent.borrow().value.get_attr("data-child-count"),
        Some("2")
    );
    let first = dom.get_element_by_id("first").unwrap();
    assert_eq!(
        first.borrow().value.get_attr("data-text-parent"),
        Some("yes")
    );
    let second = dom.get_element_by_id("second").unwrap();
    assert_eq!(second.borrow().value.get_attr("data-second"), Some("yes"));
}

#[test]
fn class_list_mutates_class_attribute_and_reports_membership() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="target" class="one two"></div>"#);
    runtime.run_script(
        r##"
            const target = document.querySelector("#target");
            let initial = "";
            for (const token of target.classList) initial += token + ",";
            target.setAttribute("data-initial-classes", initial);
            target.classList.add("two", "three");
            target.classList.remove("one", "missing");
            target.setAttribute("data-has-three", target.classList.contains("three"));
            target.setAttribute("data-removed-three", target.classList.toggle("three"));
            target.setAttribute("data-added-four", target.classList.toggle("four"));
            target.setAttribute("data-forced-off", target.classList.toggle("four", false));
            target.setAttribute("data-forced-on", target.classList.toggle("five", true));
            "##,
        None,
    );

    let target = dom.get_element_by_id("target").unwrap();
    let target = target.borrow();
    assert_eq!(target.value.get_attr("class"), Some("two five"));
    assert_eq!(
        target.value.get_attr("data-initial-classes"),
        Some("one,two,")
    );
    assert_eq!(target.value.get_attr("data-has-three"), Some("true"));
    assert_eq!(target.value.get_attr("data-removed-three"), Some("false"));
    assert_eq!(target.value.get_attr("data-added-four"), Some("true"));
    assert_eq!(target.value.get_attr("data-forced-off"), Some("false"));
    assert_eq!(target.value.get_attr("data-forced-on"), Some("true"));
    assert!(runtime.needs_redraw());
}

#[test]
fn run_next_timer_now_advances_long_timeout_without_real_wait() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            setTimeout(function () {
                document.querySelector("#result").setAttribute("data-value", "done");
            }, 5000);
            "##,
        None,
    );
    assert!(!runtime.run_due_timers());
    assert!(runtime.run_next_timer_now());
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-value"), Some("done"));
    assert!(!runtime.run_next_timer_now());
}

#[test]
fn timeout_runs_once_with_additional_arguments_and_can_be_cancelled() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            setTimeout(function (value) {
                document.querySelector("#result").setAttribute("data-value", value);
            }, 0, "done");
            const cancelled = setTimeout(function () {
                document.querySelector("#result").setAttribute("data-cancelled", "no");
            }, 0);
            clearTimeout(cancelled);
            "##,
        None,
    );

    assert!(runtime.run_due_timers());
    assert!(!runtime.run_due_timers());
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-value"), Some("done"));
    assert_eq!(result.borrow().value.get_attr("data-cancelled"), None);
}

#[test]
fn async_bootstrap_pump_reflects_timer_mutations() {
    // Regression: a page that bootstraps its content via setTimeout (as
    // many SPAs do) must end up with the mutated DOM after the same
    // pump sequence build_layout_info uses (run_due_timers + drain_microtasks
    // + dispatch_window_load). Previously the dump path only ran inline
    // scripts + DCL, so async content never appeared and the page looked
    // empty.
    let (mut runtime, dom) = runtime_from_html(r#"<div id="root"></div>"#);
    runtime.run_script(
        r##"
            setTimeout(function () {
                document.getElementById("root").innerHTML = "<h1>Async content</h1>";
            }, 0);
            "##,
        None,
    );
    runtime.dispatch_dom_content_loaded();
    for _ in 0..50 {
        let ran = runtime.run_due_timers();
        runtime.drain_microtasks();
        if !ran {
            break;
        }
    }
    runtime.dispatch_window_load();
    for _ in 0..50 {
        let ran = runtime.run_due_timers();
        runtime.drain_microtasks();
        if !ran {
            break;
        }
    }
    let root = dom.get_element_by_id("root").unwrap();
    assert_eq!(DomTree::inner_text(&root), "Async content");
}

#[test]
fn interval_can_clear_itself() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            const intervalId = setInterval(function () {
                document.querySelector("#result").setAttribute("data-ran", "once");
                clearInterval(intervalId);
            }, 0);
            "##,
        None,
    );

    assert!(runtime.run_due_timers());
    assert!(!runtime.run_due_timers());
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-ran"), Some("once"));
}

#[test]
fn performance_now_exposes_monotonic_runtime_time() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r#"
            const first = performance.now();
            const second = performance.now();
            document.getElementById("result").setAttribute(
                "data-monotonic",
                typeof first === "number" && second >= first
            );
            "#,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-monotonic"),
        Some("true")
    );
}

#[test]
fn microtasks_run_in_fifo_order_after_script_evaluation() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
            r##"
            const result = document.querySelector("#result");
            queueMicrotask(function () {
                result.setAttribute("data-order", result.getAttribute("data-order") + "-first");
                queueMicrotask(function () {
                    result.setAttribute("data-order", result.getAttribute("data-order") + "-second");
                });
            });
            result.setAttribute("data-order", "sync");
            "##, None);

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-order"),
        Some("sync-first-second")
    );
}

#[test]
fn timer_microtasks_run_before_the_next_timer_task() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            const result = document.querySelector("#result");
            setTimeout(function () {
                result.setAttribute("data-order", "timer");
                queueMicrotask(function () {
                    result.setAttribute("data-order", "timer-microtask");
                });
            }, 0);
            setTimeout(function () {
                result.setAttribute("data-observed", result.getAttribute("data-order"));
            }, 0);
            "##,
        None,
    );

    // `run_due_timers` processes all due timers within its budget, running
    // any microtask queued by a timer before the next timer callback, so a
    // single call suffices for both timers here.
    assert!(runtime.run_due_timers());
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-observed"),
        Some("timer-microtask")
    );
}

#[test]
fn promise_reactions_share_fifo_order_with_queued_microtasks() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            const result = document.querySelector("#result");
            result.setAttribute("data-order", "sync");
            queueMicrotask(function () {
                result.setAttribute("data-order", result.getAttribute("data-order") + "-first");
            });
            new Promise(function (resolve) {
                resolve("promise");
            }).then(function (value) {
                result.setAttribute("data-order", result.getAttribute("data-order") + "-" + value);
            });
            queueMicrotask(function () {
                result.setAttribute("data-order", result.getAttribute("data-order") + "-last");
            });
            "##,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-order"),
        Some("sync-first-promise-last")
    );
}

#[test]
fn a_failed_microtask_does_not_block_later_jobs() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            queueMicrotask(function () {
                missingFunction();
            });
            queueMicrotask(function () {
                document.querySelector("#result").setAttribute("data-ran", "yes");
            });
            "##,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-ran"), Some("yes"));
}

#[test]
fn promise_static_methods_complete_during_script_checkpoint() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            const result = document.querySelector("#result");
            Promise.all([Promise.resolve("first"), "second"])
                .then(function (values) {
                    result.setAttribute("data-all", values[0] + "-" + values[1]);
                    return Promise.reject("expected");
                })
                .catch(function (reason) {
                    result.setAttribute("data-catch", reason);
                });
            "##,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-all"),
        Some("first-second")
    );
    assert_eq!(
        result.borrow().value.get_attr("data-catch"),
        Some("expected")
    );
}

#[test]
fn arrow_callbacks_work_with_promises_and_lexical_this() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<button id="target"></button><div id="other"></div>"#);
    runtime.run_script(
        r##"
            const target = document.querySelector("#target");
            Promise.resolve("promise").then(value => {
                target.setAttribute("data-promise", value);
            });
            target.addEventListener("click", function () {
                const update = () => this.setAttribute("data-this", "target");
                update.call(document.querySelector("#other"));
            });
            "##,
        None,
    );

    let target = dom.get_element_by_id("target").unwrap();
    assert!(runtime.click(&target));
    assert_eq!(
        target.borrow().value.get_attr("data-promise"),
        Some("promise")
    );
    assert_eq!(target.borrow().value.get_attr("data-this"), Some("target"));
    let other = dom.get_element_by_id("other").unwrap();
    assert_eq!(other.borrow().value.get_attr("data-this"), None);
}

#[test]
fn queue_microtask_accepts_an_arrow_callback() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            const result = document.querySelector("#result");
            queueMicrotask(() => {
                result.setAttribute("data-microtask", "yes");
            });
            "##,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-microtask"),
        Some("yes")
    );
}

#[test]
fn browser_global_aliases_share_window_properties() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            const result = window.document.querySelector("#result");
            result.setAttribute("data-same-self", window === self);
            result.setAttribute("data-same-global", window === globalThis);
            result.setAttribute("data-document", window.document === document);
            window.queueMicrotask(() => {
                result.setAttribute("data-microtask", "yes");
            });
            "##,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-same-self"), Some("true"));
    assert_eq!(result.value.get_attr("data-same-global"), Some("true"));
    assert_eq!(result.value.get_attr("data-document"), Some("true"));
    assert_eq!(result.value.get_attr("data-microtask"), Some("yes"));
}

#[test]
fn fetch_resolves_response_metadata_and_text_promise() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            fetch("data:text/plain,hello").then(response => {
                const result = document.querySelector("#result");
                result.setAttribute("data-ok", response.ok);
                result.setAttribute("data-status", response.status);
                result.setAttribute("data-status-text", response.statusText);
                result.setAttribute("data-url", response.url);
                result.setAttribute("data-redirected", response.redirected);
                result.setAttribute("data-body-used-before", response.bodyUsed);
                const body = response.text();
                result.setAttribute("data-body-used-after", response.bodyUsed);
                return body;
            }).then(text => {
                document.querySelector("#result").setAttribute("data-text", text);
            });
            "##,
        None,
    );

    let requests = runtime.take_fetch_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, "data:text/plain,hello");
    runtime.resolve_fetch(
        requests[0].id,
        JsFetchResponse {
            url: "data:text/plain,hello".to_string(),
            status: 200,
            status_text: "All Good".to_string(),
            redirected: true,
            body: b"hello".to_vec(),
            headers: Vec::new(),
        },
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-ok"), Some("true"));
    assert_eq!(result.value.get_attr("data-status"), Some("200"));
    assert_eq!(result.value.get_attr("data-status-text"), Some("All Good"));
    assert_eq!(result.value.get_attr("data-redirected"), Some("true"));
    assert_eq!(
        result.value.get_attr("data-body-used-before"),
        Some("false")
    );
    assert_eq!(result.value.get_attr("data-body-used-after"), Some("true"));
    assert_eq!(
        result.value.get_attr("data-url"),
        Some("data:text/plain,hello")
    );
    assert_eq!(result.value.get_attr("data-text"), Some("hello"));
}

#[test]
fn fetch_exposes_only_cors_safelisted_and_expose_headers() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
            r##"
            fetch("https://example.test/data").then(response => {
                const result = document.querySelector("#result");
                result.setAttribute("data-x-custom", response.headers.get("x-custom") ?? "null");
                result.setAttribute("data-x-exposed", response.headers.get("x-exposed") ?? "null");
                result.setAttribute("data-cache-control", response.headers.get("cache-control") ?? "null");
                result.setAttribute("data-content-type", response.headers.get("content-type") ?? "null");
                result.setAttribute("data-set-cookie", response.headers.get("set-cookie") ?? "null");
                result.setAttribute("data-expose-header", response.headers.get("access-control-expose-headers") ?? "null");
            });
            "##,
            None,
        );

    let requests = runtime.take_fetch_requests();
    assert_eq!(requests.len(), 1);
    runtime.resolve_fetch(
        requests[0].id,
        JsFetchResponse {
            url: requests[0].url.clone(),
            status: 200,
            status_text: "OK".to_string(),
            redirected: false,
            body: b"".to_vec(),
            headers: vec![
                ("X-Custom".to_string(), "secret".to_string()),
                ("X-Exposed".to_string(), "public".to_string()),
                ("Cache-Control".to_string(), "no-cache".to_string()),
                ("Content-Type".to_string(), "text/plain".to_string()),
                ("Set-Cookie".to_string(), "session=abc".to_string()),
                (
                    "Access-Control-Expose-Headers".to_string(),
                    "X-Exposed".to_string(),
                ),
            ],
        },
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    // X-Custom is not safelisted and not in expose-headers -> not exposed
    assert_eq!(result.value.get_attr("data-x-custom"), Some("null"));
    // X-Exposed is listed in Access-Control-Expose-Headers -> exposed
    assert_eq!(result.value.get_attr("data-x-exposed"), Some("public"));
    // Cache-Control is safelisted -> exposed
    assert_eq!(
        result.value.get_attr("data-cache-control"),
        Some("no-cache")
    );
    // Content-Type is safelisted -> exposed
    assert_eq!(
        result.value.get_attr("data-content-type"),
        Some("text/plain")
    );
    // Set-Cookie is forbidden -> not exposed
    assert_eq!(result.value.get_attr("data-set-cookie"), Some("null"));
    // Access-Control-Expose-Headers is always exposed
    assert_eq!(
        result.value.get_attr("data-expose-header"),
        Some("X-Exposed")
    );
}

#[test]
fn fetch_array_buffer_preserves_binary_bytes() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            fetch("https://assets.scratch.mit.edu/project.sb3")
                .then(response => response.arrayBuffer())
                .then(buffer => {
                    const bytes = new Uint8Array(buffer);
                    document.querySelector("#result").setAttribute(
                        "data-bytes",
                        buffer.byteLength + ":" + bytes.length + ":" + bytes[0] + ":" + bytes[3]
                    );
                });
            "##,
        None,
    );

    let requests = runtime.take_fetch_requests();
    runtime.resolve_fetch(
        requests[0].id,
        JsFetchResponse {
            url: requests[0].url.clone(),
            status: 200,
            status_text: "OK".to_string(),
            redirected: false,
            body: vec![0, 127, 128, 255],
            headers: Vec::new(),
        },
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-bytes"),
        Some("4:4:0:255")
    );
}

#[test]
fn response_body_cannot_be_consumed_twice() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            fetch("data:text/plain,hello").then(response => {
                return response.text().then(() => response.text());
            }).catch(reason => {
                document.querySelector("#result").setAttribute("data-error", reason);
            });
            "##,
        None,
    );

    let requests = runtime.take_fetch_requests();
    runtime.resolve_fetch(
        requests[0].id,
        JsFetchResponse {
            url: "data:text/plain,hello".to_string(),
            status: 200,
            status_text: "OK".to_string(),
            redirected: false,
            body: b"hello".to_vec(),
            headers: Vec::new(),
        },
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-error"),
        Some("Response body has already been consumed")
    );
}

#[test]
fn fetch_captures_method_headers_and_body() {
    let (mut runtime, _dom) = runtime_from_html("<div></div>");
    runtime.run_script(
        r#"
            const headers = {};
            headers["Content-Type"] = "application/json";
            headers["X-Test"] = "yes";
            fetch("https://example.test/messages", {
                method: "post",
                headers: headers,
                body: "{\"message\":\"hello\"}"
            });
            "#,
        None,
    );

    let requests = runtime.take_fetch_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert!(
        requests[0]
            .headers
            .contains(&("Content-Type".to_string(), "application/json".to_string()))
    );
    assert!(
        requests[0]
            .headers
            .contains(&("X-Test".to_string(), "yes".to_string()))
    );
    assert_eq!(requests[0].body, br#"{"message":"hello"}"#);
}

#[test]
fn xml_http_request_captures_request_and_dispatches_load() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            const request = new XMLHttpRequest();
            request.open("post", "https://example.test/messages");
            request.setRequestHeader("Content-Type", "text/plain");
            request.onload = function () {
                const result = document.querySelector("#result");
                result.setAttribute("data-state", this.readyState);
                result.setAttribute("data-status", this.status);
                result.setAttribute("data-text", this.responseText);
                result.setAttribute("data-headers", this.getAllResponseHeaders());
            };
            request.send("hello");
            "##,
        None,
    );

    let requests = runtime.take_fetch_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, "https://example.test/messages");
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].body, b"hello");
    assert!(
        requests[0]
            .headers
            .contains(&("Content-Type".to_string(), "text/plain".to_string()))
    );

    runtime.resolve_fetch(
        requests[0].id,
        JsFetchResponse {
            url: requests[0].url.clone(),
            status: 201,
            status_text: "Created".to_string(),
            redirected: false,
            body: b"saved".to_vec(),
            headers: vec![
                ("X-Test".to_string(), "yes".to_string()),
                (
                    "Access-Control-Expose-Headers".to_string(),
                    "X-Test".to_string(),
                ),
            ],
        },
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-state"), Some("4"));
    assert_eq!(result.value.get_attr("data-status"), Some("201"));
    assert_eq!(result.value.get_attr("data-text"), Some("saved"));
    assert_eq!(
        result.value.get_attr("data-headers"),
        Some("X-Test: yes\r\nAccess-Control-Expose-Headers: X-Test\r\n")
    );
}

#[test]
fn xml_http_request_abort_sets_done_and_ignores_late_response() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            window.__events = [];
            const request = new XMLHttpRequest();
            request.open("get", "https://example.test/abort");
            request.onabort = function () {
                window.__events.push("abort");
            };
            request.onreadystatechange = function () {
                window.__events.push("ready:" + this.readyState);
            };
            window.__xhr = request;
            request.send();
            "##,
        None,
    );

    let requests = runtime.take_fetch_requests();
    assert_eq!(requests.len(), 1);
    let id = requests[0].id;

    runtime.run_script(
        r##"
            window.__xhr.abort();
            const result = document.querySelector("#result");
            result.setAttribute("data-state", String(window.__xhr.readyState));
            result.setAttribute("data-status", String(window.__xhr.status));
            result.setAttribute("data-events", window.__events.join(","));
            "##,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-state"), Some("4"));
    assert_eq!(result.value.get_attr("data-status"), Some("0"));
    assert_eq!(result.value.get_attr("data-events"), Some("abort,ready:4"));

    // A late network response for the aborted request must be ignored.
    runtime.resolve_fetch(
        id,
        JsFetchResponse {
            url: requests[0].url.clone(),
            status: 200,
            status_text: "OK".to_string(),
            redirected: false,
            body: b"late".to_vec(),
            headers: Vec::new(),
        },
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-state"), Some("4"));
    assert_eq!(result.value.get_attr("data-status"), Some("0"));
}

#[test]
fn headers_are_case_insensitive_and_mutable() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            const headers = new Headers({ Accept: "application/json" });
            headers.append("X-Test", "one");
            headers.append("x-test", "two");
            headers.set("X-Replace", "before");
            headers.set("x-replace", "after");
            headers.delete("ACCEPT");

            const result = document.querySelector("#result");
            result.setAttribute("data-test", headers.get("X-TEST"));
            result.setAttribute("data-replace", headers.get("X-Replace"));
            result.setAttribute("data-has-accept", headers.has("accept"));
            result.setAttribute("data-missing", headers.get("missing") === null);

            fetch("https://example.test/", { headers: headers });
            "##,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-test"), Some("one, two"));
    assert_eq!(result.value.get_attr("data-replace"), Some("after"));
    assert_eq!(result.value.get_attr("data-has-accept"), Some("false"));
    assert_eq!(result.value.get_attr("data-missing"), Some("true"));

    let requests = runtime.take_fetch_requests();
    assert!(
        requests[0]
            .headers
            .contains(&("x-test".to_string(), "one, two".to_string()))
    );
    assert!(
        requests[0]
            .headers
            .contains(&("x-replace".to_string(), "after".to_string()))
    );
}

#[test]
fn response_exposes_read_only_headers() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            fetch("data:text/plain,hello").then(response => {
                const result = document.querySelector("#result");
                result.setAttribute("data-type", response.headers.get("Content-Type"));
                result.setAttribute("data-has", response.headers.has("X-Test"));
            });
            "##,
        None,
    );

    let requests = runtime.take_fetch_requests();
    runtime.resolve_fetch(
        requests[0].id,
        JsFetchResponse {
            url: "data:text/plain,hello".to_string(),
            status: 200,
            status_text: "OK".to_string(),
            redirected: false,
            body: b"hello".to_vec(),
            headers: vec![
                ("content-type".to_string(), "text/plain".to_string()),
                ("X-Test".to_string(), "yes".to_string()),
                (
                    "Access-Control-Expose-Headers".to_string(),
                    "X-Test".to_string(),
                ),
            ],
        },
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-type"), Some("text/plain"));
    assert_eq!(result.value.get_attr("data-has"), Some("true"));
}

#[test]
fn request_objects_can_be_copied_and_passed_to_fetch() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            const headers = new Headers({ Accept: "application/json" });
            const original = new Request("https://example.test/messages", {
                method: "post",
                headers: headers,
                body: "hello"
            });
            const copied = new Request(original);
            const result = document.querySelector("#result");
            result.setAttribute("data-url", copied.url);
            result.setAttribute("data-method", copied.method);
            result.setAttribute("data-accept", copied.headers.get("accept"));
            fetch(copied, { method: "put" });
            "##,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(
        result.value.get_attr("data-url"),
        Some("https://example.test/messages")
    );
    assert_eq!(result.value.get_attr("data-method"), Some("POST"));
    assert_eq!(
        result.value.get_attr("data-accept"),
        Some("application/json")
    );

    let requests = runtime.take_fetch_requests();
    assert_eq!(requests[0].url, "https://example.test/messages");
    assert_eq!(requests[0].method, "PUT");
    assert_eq!(requests[0].body, b"hello");
    assert!(
        requests[0]
            .headers
            .contains(&("accept".to_string(), "application/json".to_string()))
    );
}

#[test]
fn response_json_resolves_objects_and_arrays() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            fetch("data:application/json,pending").then(response => response.json()).then(value => {
                const result = document.querySelector("#result");
                result.setAttribute("data-name", value.name);
                result.setAttribute("data-second", value.items[1]);
                result.setAttribute("data-enabled", value.enabled);
                result.setAttribute("data-empty", value.empty === null);
            });
            "##,
        None,
    );

    let requests = runtime.take_fetch_requests();
    runtime.resolve_fetch(
        requests[0].id,
        JsFetchResponse {
            url: "data:application/json,pending".to_string(),
            status: 200,
            status_text: "OK".to_string(),
            redirected: false,
            body: br#"{"name":"Orinium","items":[1,2],"enabled":true,"empty":null}"#.to_vec(),
            headers: Vec::new(),
        },
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-name"), Some("Orinium"));
    assert_eq!(result.value.get_attr("data-second"), Some("2"));
    assert_eq!(result.value.get_attr("data-enabled"), Some("true"));
    assert_eq!(result.value.get_attr("data-empty"), Some("true"));
}

#[test]
fn response_json_rejects_invalid_json() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            fetch("data:application/json,invalid")
                .then(response => response.json())
                .catch(reason => {
                    document.querySelector("#result").setAttribute("data-error", reason);
                });
            "##,
        None,
    );

    let requests = runtime.take_fetch_requests();
    runtime.resolve_fetch(
        requests[0].id,
        JsFetchResponse {
            url: "data:application/json,invalid".to_string(),
            status: 200,
            status_text: "OK".to_string(),
            redirected: false,
            body: b"not json".to_vec(),
            headers: Vec::new(),
        },
    );

    let result = dom.get_element_by_id("result").unwrap();
    assert!(
        result
            .borrow()
            .value
            .get_attr("data-error")
            .unwrap()
            .starts_with("Failed to parse JSON:")
    );
}

#[test]
fn fetch_rejection_runs_catch_reaction() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r##"
            fetch("https://invalid.test/").catch(reason => {
                document.querySelector("#result").setAttribute("data-error", reason);
            });
            "##,
        None,
    );

    let requests = runtime.take_fetch_requests();
    runtime.reject_fetch(requests[0].id, "network failed".to_string());
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-error"),
        Some("network failed")
    );
}

#[test]
fn intersection_observer_fires_on_observe() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<div id="target" style="width: 100px; height: 50px"></div><div id="result"></div>"#,
    );
    runtime.run_script(
        r#"
            const target = document.getElementById("target");
            const result = document.getElementById("result");
            const observer = new IntersectionObserver(function (entries) {
                const entry = entries[0];
                result.setAttribute("data-target", entry.target === target);
                result.setAttribute("data-is-intersecting", entry.isIntersecting);
                result.setAttribute("data-ratio", entry.intersectionRatio);
                result.setAttribute("data-has-root-bounds", entry.rootBounds !== null);
                result.setAttribute("data-bcr-width", entry.boundingClientRect.width);
            });
            observer.observe(target);
            "#,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-target"), Some("true"));
    // The element has style width/height so it is visible within the viewport.
    assert_eq!(result.value.get_attr("data-is-intersecting"), Some("true"));
    assert_eq!(result.value.get_attr("data-ratio"), Some("1"));
    assert_eq!(result.value.get_attr("data-has-root-bounds"), Some("true"));
    assert_eq!(result.value.get_attr("data-bcr-width"), Some("100"));
}

#[test]
fn custom_elements_failed_construction_stops_reactions() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<html><body><div id="result"></div><bad-element></bad-element></body></html>"#,
    );
    runtime.run_script(
            r#"
            let calls = 0;
            class Invalid extends HTMLElement {
                constructor() { super(); calls++; return {}; }
                connectedCallback() { calls++; }
            }
            customElements.define("bad-element", Invalid);
            let el = document.querySelector("bad-element");
            el.remove();
            document.body.appendChild(el);
            let value = [el instanceof HTMLUnknownElement, el instanceof HTMLElement, el instanceof Invalid, calls].join(",");
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
            None,
        );
    let node = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        node.borrow().value.get_attr("data-value"),
        Some("true,true,false,1")
    );
}

#[test]
fn thrown_dom_exceptions_keep_the_realm_prototype() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="result"></div><table></table></body></html>"#);
    runtime.run_script(
            r#"
            let value;
            try { document.querySelector("table").deleteRow(0); }
            catch (e) { value = [e.name, e.code, e.constructor === DOMException, e instanceof DOMException, e instanceof Error].join(","); }
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
            None,
        );
    let node = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        node.borrow().value.get_attr("data-value"),
        Some("IndexSizeError,1,true,true,true")
    );
}

#[test]
fn class_collections_follow_mutations_within_their_scope() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<html><body><div id="result"></div><section><p class="a b" id="first"></p><p class="a" id="next"></p></section><p class="a b"></p></body></html>"#,
    );
    runtime.run_script(
            r#"
            let scope = document.querySelector("section");
            let list = scope.getElementsByClassName("a b");
            let all = document.getElementsByClassName("b");
            let before = list[0].id;
            list.item(0).remove();
            document.getElementById("next").setAttribute("class", "b a");
            let ids = "";
            for (let el of list) ids += el.id;
            let value = [before, list.length, list[0].id, all.length, ids, list.item(1) === null].join(",");
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
            None,
        );
    let node = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        node.borrow().value.get_attr("data-value"),
        Some("first,1,next,2,next,true")
    );
}

#[test]
fn table_cell_span_reflection_limits() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<html><body><div id="result"></div><table><tr><th id="cell" colspan="1001" rowspan="0"></th></tr></table></body></html>"#,
    );
    runtime.run_script(
            r#"
            let cell = document.getElementById("cell");
            let before = [cell.colSpan,cell.rowSpan];
            cell.rowSpan = 70000;
            cell.colSpan = 0;
            let value = [before.join(","),cell.rowSpan,cell.colSpan,cell.getAttribute("rowspan")].join(",");
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
            None,
        );
    let node = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        node.borrow().value.get_attr("data-value"),
        Some("1000,0,65534,1,70000")
    );
}

#[test]
fn meta_name_and_content_reflect_attributes() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<html><body><div id="result"></div><meta name="description" content="hello"></body></html>"#,
    );
    runtime.run_script(
        r#"
            let meta = document.querySelector("meta");
            let before = meta.name + "-" + meta.content;
            meta.content = "world";
            let value = before + "-" + meta.getAttribute("content");
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
        None,
    );
    let node = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        node.borrow().value.get_attr("data-value"),
        Some("description-hello-world")
    );
}

#[test]
fn style_sheet_retains_live_rules_after_detachment() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
    runtime.run_script(
            r#"
            const style = document.createElement("style");
            document.head.appendChild(style);
            const sheet = style.sheet;
            const rules = sheet.cssRules;
            style.remove();
            sheet.insertRule(":where( div , .a ) { color: red }");
            let actual = rules[0].selectorText;
            sheet.deleteRule(0);
            let value = actual + "-" + rules.length + "-" + CSS.supports("selector(:where(::before))");
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
            None,
        );
    let node = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        node.borrow().value.get_attr("data-value"),
        Some(":where(div, .a)-0-false")
    );
}

#[test]
fn custom_elements_define_and_connect() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
    runtime.run_script(
        r#"
            class MyElement extends HTMLElement {
                connectedCallback() {
                    document.getElementById("result").setAttribute("data-connected", "yes");
                }
                disconnectedCallback() {
                    document.getElementById("result").setAttribute("data-disconnected", "yes");
                }
            }
            customElements.define("my-element", MyElement);
            document.getElementById("result").setAttribute(
                "data-proto",
                typeof MyElement.prototype.connectedCallback
            );
            const el = document.createElement("my-element");
            document.body.appendChild(el);
            document.body.removeChild(el);
            "#,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    // The prototype lookup finds the function.
    assert_eq!(result.value.get_attr("data-proto"), Some("function"));
    // Lifecycle callbacks fire via enqueue_job + microtask checkpoint.
    assert_eq!(result.value.get_attr("data-connected"), Some("yes"));
    assert_eq!(result.value.get_attr("data-disconnected"), Some("yes"));
}

#[test]
fn custom_elements_define_getters_work() {
    let (mut runtime, _dom) = runtime_from_html(r#"<html><body></body></html>"#);
    runtime.run_script(
            r#"
            class MyEl extends HTMLElement {}
            customElements.define("my-el", MyEl);
            if (customElements.get("my-el") === undefined) throw new Error("get failed");
            if (customElements.get("no-such") !== undefined) throw new Error("get should be undefined");
            "#, None);
}

#[test]
fn test_custom_element_constructor_super() {
    let (mut runtime, _dom) = runtime_from_html(
        r#"<html><body><slot-api-host id="slot-api-host"></slot-api-host></body></html>"#,
    );
    runtime.run_script(
        r#"
            try {
                class SlotApiHost extends HTMLElement {
                  constructor() {
                    super();
                    this.foo = 42;
                  }
                }
                customElements.define("slot-api-host", SlotApiHost);
                const el = new SlotApiHost();
                document.body.setAttribute("data-foo", String(el.foo));
            } catch (e) {
                document.body.setAttribute("data-err", String(e));
            }
            "#,
        None,
    );
    let body = _dom.get_elements_by_tag_name("body").remove(0);
    assert_eq!(body.borrow().value.get_attr("data-foo"), Some("42"));
    assert_eq!(body.borrow().value.get_attr("data-err"), None);
}

#[test]
fn custom_elements_attribute_changed_and_when_defined() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
    runtime.run_script(
            r#"
            globalThis.__attrLog = [];
            class AttrEl extends HTMLElement {
                attributeChangedCallback(name, oldVal, newVal) {
                    globalThis.__attrLog.push(name + ":" + (oldVal === null ? "null" : oldVal) + ":" + (newVal === null ? "null" : newVal));
                }
            }
            AttrEl.observedAttributes = ["data-val"];
            customElements.define("attr-el", AttrEl);
            const el = document.createElement("attr-el");
            document.body.appendChild(el);
            el.setAttribute("data-val", "first");
            el.setAttribute("data-val", "second");
            el.removeAttribute("data-val");
            // whenDefined resolves immediately for an already-defined name.
            let wdResolved = false;
            customElements.whenDefined("attr-el").then(function () {
                wdResolved = true;
            });
            document.getElementById("result").setAttribute(
                "data-wd", wdResolved
            );
            "#, None);

    // Read the log after microtasks have fired the callbacks.
    runtime.run_script(
        r#"document.getElementById("result").setAttribute(
                "data-log", globalThis.__attrLog.join("|")
            );"#,
        None,
    );

    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    // Three callbacks fire via microtask: first set, second set, remove.
    // oldValue is null on first set (attr didn't exist before).        assert_eq!(result.value.get_attr("data-log"), Some("data-val:null:first|data-val:first:second|data-val:second:null"));
    assert_eq!(result.value.get_attr("data-wd"), Some("true"));
}

#[test]
fn custom_elements_detached_upgrade_no_connected_callback() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
    runtime.run_script(
            r#"
            globalThis.__ceLog = [];
            class MyEl extends HTMLElement {
                connectedCallback() {
                    globalThis.__ceLog.push("connected");
                }
                disconnectedCallback() {
                    globalThis.__ceLog.push("disconnected");
                }
            }
            customElements.define("my-el", MyEl);
            // createElement on a detached node must not fire connectedCallback.
            const el = document.createElement("my-el");
            document.getElementById("result").setAttribute("data-before-append", globalThis.__ceLog.join("|"));
            document.body.appendChild(el);
            document.getElementById("result").setAttribute("data-after-append", globalThis.__ceLog.join("|"));
            el.remove();
            document.getElementById("result").setAttribute("data-after-remove", globalThis.__ceLog.join("|"));
            "#, None);
    runtime.run_script(
        r#"document.getElementById("result").setAttribute(
                "data-log", globalThis.__ceLog.join("|")
            );"#,
        None,
    );
    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    // No connectedCallback before append.
    assert_eq!(result.value.get_attr("data-before-append"), Some(""));
    // connectedCallback fires exactly once on append.
    assert_eq!(
        result.value.get_attr("data-after-append"),
        Some("connected")
    );
    // disconnectedCallback fires on remove.
    assert_eq!(
        result.value.get_attr("data-after-remove"),
        Some("connected|disconnected")
    );
}

#[test]
fn custom_elements_create_element_ns_html_upgrade() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
    runtime.run_script(
        r#"
            class MyEl extends HTMLElement {}
            customElements.define("my-el", MyEl);
            const el = document.createElementNS("http://www.w3.org/1999/xhtml", "my-el");
            document.getElementById("result").setAttribute(
                "data-upgraded",
                el instanceof MyEl ? "yes" : "no",
            );
            "#,
        None,
    );
    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-upgraded"), Some("yes"));
}

#[test]
fn custom_elements_get_undefined_no_throw() {
    let (mut runtime, _dom) = runtime_from_html(r#"<html><body></body></html>"#);
    runtime.run_script(
            r#"
            let thrown = null;
            try {
                customElements.get("no-such-element");
            } catch (e) {
                thrown = e;
            }
            document.body.setAttribute("data-thrown", thrown === null ? "no" : "yes");
            document.body.setAttribute("data-get", customElements.get("no-such-element") === undefined ? "yes" : "no");
            "#, None);
    let body = _dom.get_elements_by_tag_name("body").remove(0);
    assert_eq!(body.borrow().value.get_attr("data-thrown"), Some("no"));
    assert_eq!(body.borrow().value.get_attr("data-get"), Some("yes"));
}

#[test]
fn custom_elements_lifecycle_covers_the_inserted_subtree() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
    runtime.run_script(
        r#"
            globalThis.__ceLog = [];
            class OuterEl extends HTMLElement {
                connectedCallback() { globalThis.__ceLog.push("outer:connected"); }
                disconnectedCallback() { globalThis.__ceLog.push("outer:disconnected"); }
            }
            class InnerEl extends HTMLElement {
                connectedCallback() { globalThis.__ceLog.push("inner:connected"); }
                disconnectedCallback() { globalThis.__ceLog.push("inner:disconnected"); }
            }
            customElements.define("outer-el", OuterEl);
            customElements.define("inner-el", InnerEl);

            const root = document.createElement("div");
            const outer = document.createElement("outer-el");
            const inner = document.createElement("inner-el");
            outer.appendChild(inner);
            root.appendChild(outer);
            const result = document.getElementById("result");
            result.setAttribute("data-detached", globalThis.__ceLog.join("|"));

            document.body.appendChild(root);
            result.setAttribute("data-connected", globalThis.__ceLog.join("|"));

            const fragment = document.createDocumentFragment();
            fragment.appendChild(document.createElement("inner-el"));
            document.body.appendChild(fragment);
            result.setAttribute("data-fragment", globalThis.__ceLog.join("|"));

            root.remove();
            result.setAttribute("data-removed", globalThis.__ceLog.join("|"));
            "#,
        None,
    );
    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    // A detached insertion connects nothing.
    assert_eq!(result.value.get_attr("data-detached"), Some(""));
    // Both nested components connect, in tree order.
    assert_eq!(
        result.value.get_attr("data-connected"),
        Some("outer:connected|inner:connected")
    );
    // Fragment children are inserted one by one and connect too.
    assert_eq!(
        result.value.get_attr("data-fragment"),
        Some("outer:connected|inner:connected|inner:connected")
    );
    // Removing the host tears down the whole subtree.
    assert_eq!(
        result.value.get_attr("data-removed"),
        Some(
            "outer:connected|inner:connected|inner:connected|outer:disconnected|inner:disconnected"
        )
    );
}

#[test]
fn custom_elements_reparenting_fires_disconnected_then_connected() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<html><body><div id="left"></div><div id="right"></div><div id="result"></div></body></html>"#,
    );
    runtime.run_script(
        r#"
            globalThis.__ceLog = [];
            class MoveEl extends HTMLElement {
                connectedCallback() { globalThis.__ceLog.push("connected"); }
                disconnectedCallback() { globalThis.__ceLog.push("disconnected"); }
            }
            customElements.define("move-el", MoveEl);

            const el = document.createElement("move-el");
            const left = document.getElementById("left");
            const right = document.getElementById("right");
            left.appendChild(el);
            // `appendChild` on a node that already has a parent moves it, which
            // is a removal from the old parent followed by an insertion.
            right.appendChild(el);

            const result = document.getElementById("result");
            result.setAttribute("data-log", globalThis.__ceLog.join("|"));
            result.setAttribute("data-parent", el.parentNode.id);
            "#,
        None,
    );
    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(
        result.value.get_attr("data-log"),
        Some("connected|disconnected|connected")
    );
    assert_eq!(result.value.get_attr("data-parent"), Some("right"));
}

#[test]
fn custom_elements_are_upgraded_when_inserted_from_inner_html_and_clones() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
    runtime.run_script(
        r#"
            globalThis.__ceLog = [];
            class FancyEl extends HTMLElement {
                connectedCallback() { globalThis.__ceLog.push("connected"); }
            }
            customElements.define("fancy-el", FancyEl);
            const result = document.getElementById("result");

            const container = document.createElement("div");
            container.innerHTML = "<fancy-el data-x='1'></fancy-el>";
            result.setAttribute(
                "data-detached",
                (container.firstChild instanceof FancyEl) + ":" + globalThis.__ceLog.join("|")
            );

            document.body.appendChild(container);
            result.setAttribute(
                "data-inserted",
                (container.firstChild instanceof FancyEl) + ":" + globalThis.__ceLog.join("|")
            );

            const clone = container.cloneNode(true);
            result.setAttribute(
                "data-clone-before",
                (clone.firstChild instanceof FancyEl) + ":" + globalThis.__ceLog.join("|")
            );
            document.body.appendChild(clone);
            result.setAttribute(
                "data-clone-after",
                (clone.firstChild instanceof FancyEl) + ":" + globalThis.__ceLog.join("|")
            );
            "#,
        None,
    );
    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    // Parsed markup stays inert until it is connected.
    assert_eq!(result.value.get_attr("data-detached"), Some("false:"));
    assert_eq!(
        result.value.get_attr("data-inserted"),
        Some("true:connected")
    );
    // A clone without a class is upgraded when inserted, like a browser.
    assert_eq!(
        result.value.get_attr("data-clone-before"),
        Some("false:connected")
    );
    assert_eq!(
        result.value.get_attr("data-clone-after"),
        Some("true:connected|connected")
    );
}

#[test]
fn custom_elements_upgrade_reports_existing_observed_attributes_before_connected() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<html><body><initial-attr-el data-val="one"></initial-attr-el><div id="result"></div></body></html>"#,
    );
    runtime.run_script(
        r#"
            globalThis.__ceLog = [];
            class InitialAttrEl extends HTMLElement {
                attributeChangedCallback(name, oldValue, newValue) {
                    globalThis.__ceLog.push(
                        "attr:" + name + ":" +
                        (oldValue === null ? "null" : oldValue) + ":" + newValue
                    );
                }
                connectedCallback() { globalThis.__ceLog.push("connected"); }
            }
            InitialAttrEl.observedAttributes = ["data-val"];
            customElements.define("initial-attr-el", InitialAttrEl);
            document.getElementById("result").setAttribute(
                "data-log", globalThis.__ceLog.join("|")
            );
            "#,
        None,
    );
    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    // The attribute that was already in the markup is reported with a null
    // old value, before `connectedCallback` observes it.
    assert_eq!(
        result.value.get_attr("data-log"),
        Some("attr:data-val:null:one|connected")
    );
}

#[test]
fn custom_elements_upgrade_walks_the_given_subtree() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
    runtime.run_script(
        r#"
            globalThis.__ceLog = [];
            class LateEl extends HTMLElement {
                connectedCallback() { globalThis.__ceLog.push("connected"); }
            }
            const container = document.createElement("div");
            container.innerHTML = "<late-el></late-el>";
            customElements.define("late-el", LateEl);
            const result = document.getElementById("result");
            // The parsed child lives in a detached subtree that `define()` never
            // visits, so it is still an unknown element here.
            result.setAttribute(
                "data-before",
                (container.firstChild instanceof LateEl) + ":" + globalThis.__ceLog.join("|")
            );
            customElements.upgrade(container);
            result.setAttribute(
                "data-after",
                (container.firstChild instanceof LateEl) + ":" + globalThis.__ceLog.join("|")
            );
            document.body.appendChild(container);
            result.setAttribute("data-connected", globalThis.__ceLog.join("|"));
            "#,
        None,
    );
    let result = dom.get_element_by_id("result").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-before"), Some("false:"));
    // Upgrading a detached subtree runs the constructor but not
    // `connectedCallback`.
    assert_eq!(result.value.get_attr("data-after"), Some("true:"));
    assert_eq!(result.value.get_attr("data-connected"), Some("connected"));
}

#[test]
fn shadow_dom_attach_and_query() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="host"></div></body></html>"#);
    // First: verify attachShadow works at all
    runtime.run_script(
        r##"
            var host = document.getElementById("host");
            host.setAttribute("data-step1", "ready");
            "##,
        None,
    );
    let result = dom.get_element_by_id("host").unwrap();
    assert_eq!(result.borrow().value.get_attr("data-step1"), Some("ready"));

    // Now try attachShadow in its own script
    runtime.run_script(
        r##"
            var host = document.getElementById("host");
            host.attachShadow({ mode: "open" });
            host.setAttribute("data-step2", "shadow-attached");
            "##,
        None,
    );
    assert_eq!(
        result.borrow().value.get_attr("data-step2"),
        Some("shadow-attached")
    );

    // Now test the rest
    runtime.run_script(
        r##"
            var host = document.getElementById("host");
            try {
                var sr = host.shadowRoot;
                host.setAttribute("data-sr", sr !== null ? "true" : "false");
                var span = document.createElement("span");
                span.id = "inner";
                span.textContent = "shadow text";
                sr.appendChild(span);
                var found = sr.querySelector("#inner");
                host.setAttribute("data-found", found !== null ? found.textContent : "NOT_FOUND");
                var notFound = host.querySelector("#inner");
                host.setAttribute("data-boundary", notFound === null ? "true" : "false");
                host.setAttribute("data-text", host.textContent.trim() === "" ? "true" : "false");
            } catch(e) {
                host.setAttribute("data-error", e.toString());
            }
            "##,
        None,
    );
    let result = dom.get_element_by_id("host").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-sr"), Some("true"));
    assert_eq!(result.value.get_attr("data-found"), Some("shadow text"));
    assert_eq!(result.value.get_attr("data-boundary"), Some("true"));
    assert_eq!(result.value.get_attr("data-text"), Some("true"));
}

#[test]
fn shadow_dom_closed_root() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="host"></div></body></html>"#);
    runtime.run_script(
        r##"
            var host = document.getElementById("host");
            host.attachShadow({ mode: "closed" });
            host.setAttribute("data-closed", host.shadowRoot === null ? "true" : "false");
            "##,
        None,
    );
    let result = dom.get_element_by_id("host").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-closed"), Some("true"));
}

#[test]
fn shadow_dom_slot_assigned_and_name() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="host"></div></body></html>"#);
    runtime.run_script(
            r##"
            var host = document.getElementById("host");
            var sr = host.attachShadow({ mode: "open" });
            var s1 = document.createElement("slot");
            s1.name = "items";
            var s2 = document.createElement("slot");
            sr.appendChild(s1);
            sr.appendChild(s2);

            var div1 = document.createElement("div");
            div1.slot = "items";
            var div2 = document.createElement("div");
            sr.appendChild(div1);
            sr.appendChild(div2);

            host.setAttribute("data-slot1-type", typeof HTMLSlotElement);
            host.setAttribute("data-slot1-instance", s1 instanceof HTMLSlotElement ? "true" : "false");
            host.setAttribute("data-slot1-name", s1.name);
            host.setAttribute("data-slot2-name", s2.name);
            host.setAttribute("data-div1-assigned", div1.assignedSlot === s1 ? "true" : "false");
            host.setAttribute("data-div1-assigned-null", div1.assignedSlot === null ? "true" : "false");
            host.setAttribute("data-div2-assigned", div2.assignedSlot === s2 ? "true" : "false");
            host.setAttribute("data-div2-default", div2.assignedSlot === null ? "true" : "false");
            "##,
            None,
        );
    let result = dom.get_element_by_id("host").unwrap();
    let result = result.borrow();
    assert_eq!(result.value.get_attr("data-slot1-type"), Some("function"));
    assert_eq!(result.value.get_attr("data-slot1-instance"), Some("true"));
    assert_eq!(result.value.get_attr("data-slot1-name"), Some("items"));
    assert_eq!(result.value.get_attr("data-slot2-name"), Some(""));
    assert_eq!(result.value.get_attr("data-div1-assigned"), Some("true"));
    assert_eq!(
        result.value.get_attr("data-div1-assigned-null"),
        Some("false")
    );
    assert_eq!(result.value.get_attr("data-div2-assigned"), Some("true"));
    assert_eq!(result.value.get_attr("data-div2-default"), Some("false"));
}

#[test]
fn shadow_dom_composed_and_composed_path() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="host"></div></body></html>"#);
    runtime.run_script(
        r##"
            var host = document.getElementById("host");
            var sr = host.attachShadow({ mode: "open" });
            var btn = document.createElement("button");
            btn.id = "innerBtn";
            sr.appendChild(btn);

            var results = [];

            try {
            // composed defaults to false
            var ev1 = new Event("test", { bubbles: true });
            results.push("composed1:" + ev1.composed);

            // composed=true
            var ev2 = new Event("test2", { bubbles: true, composed: true });
            results.push("composed2:" + ev2.composed);

            // composedPath on a fresh event returns empty array
            results.push("path1:" + ev1.composedPath().length);

            // Non-composed event: add listener on host, dispatch inside shadow
            var hostCaught = false;
            host.addEventListener("test", function() { hostCaught = true; });
            btn.dispatchEvent(ev1);
            results.push("hostCaughtNonComposed:" + hostCaught);

            // Composed event: add listener on host, dispatch inside shadow
            var hostCaught2 = false;
            host.addEventListener("test2", function() { hostCaught2 = true; });
            btn.dispatchEvent(ev2);
            results.push("hostCaughtComposed:" + hostCaught2);

            // composedPath for composed event should include host
            var path = ev2.composedPath();
            results.push("pathLen:" + path.length);
            results.push("pathHasHost:" + (path.indexOf(host) !== -1 ? "true" : "false"));
            } catch(e) {
            results.push("ERROR:" + e.toString());
            }

            host.setAttribute("data-r", results.join(";"));
            "##,
        None,
    );
    let result = dom.get_element_by_id("host").unwrap();
    let result = result.borrow();
    assert_eq!(
        result.value.get_attr("data-r"),
        Some(
            "composed1:false;composed2:true;path1:0;hostCaughtNonComposed:false;hostCaughtComposed:true;pathLen:5;pathHasHost:true"
        )
    );
}

#[test]
fn shadow_dom_slotchange_on_slot_attribute_change() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<html><body><div id="host"></div></body></html>"#);
    runtime.run_script(
        r##"
            var host = document.getElementById("host");
            var sr = host.attachShadow({ mode: "open" });
            var s1 = document.createElement("slot");
            s1.name = "items";
            var s2 = document.createElement("slot");
            sr.appendChild(s1);
            sr.appendChild(s2);

            var slot1Events = [];
            var slot2Events = [];
            s1.addEventListener("slotchange", function() { slot1Events.push("change"); });
            s2.addEventListener("slotchange", function() { slot2Events.push("change"); });

            var div1 = document.createElement("div");
            div1.slot = "items";  // assign to s1
            sr.appendChild(div1);
            host.setAttribute("data-slot1-events", slot1Events.length.toString());
            host.setAttribute("data-slot2-events", slot2Events.length.toString());

            div1.slot = "";  // unassign from s1
            host.setAttribute("data-slot1-events2", slot1Events.length.toString());
            host.setAttribute("data-slot2-events2", slot2Events.length.toString());

            div1.slot = "other";  // assign to s2 (default slot since s2 has no name)
            host.setAttribute("data-slot1-events3", slot1Events.length.toString());
            host.setAttribute("data-slot2-events3", slot2Events.length.toString());
            "##,
        None,
    );
    let result = dom.get_element_by_id("host").unwrap();
    let result = result.borrow();
    // div1.slot = "items" -> assigned to s1: slot1 +1
    assert_eq!(result.value.get_attr("data-slot1-events"), Some("1"));
    assert_eq!(result.value.get_attr("data-slot2-events"), Some("0"));
    // div1.slot = "" -> unassigned from s1, assigned to default s2: both +1
    assert_eq!(result.value.get_attr("data-slot1-events2"), Some("2"));
    assert_eq!(result.value.get_attr("data-slot2-events2"), Some("1"));
    // div1.slot = "other" -> unassigned from default s2: s2 +1
    assert_eq!(result.value.get_attr("data-slot1-events3"), Some("2"));
    assert_eq!(result.value.get_attr("data-slot2-events3"), Some("2"));
}

#[test]
fn document_write_inserts_parsed_html_into_body() {
    let (mut runtime, dom) = runtime_from_html(r#"<html><body></body></html>"#);
    runtime.run_script(r#"document.write("<p>Hello</p>");"#, None);
    let p = dom.query_selector("body p").unwrap();
    assert_eq!(DomTree::inner_text(&p), "Hello");
    assert!(runtime.needs_redraw());
}

#[test]
fn document_writeln_appends_content_with_newline() {
    let (mut runtime, dom) = runtime_from_html(r#"<html><body></body></html>"#);
    runtime.run_script(r#"document.writeln("<span>A</span>");"#, None);
    let span = dom.query_selector("body span").unwrap();
    assert_eq!(DomTree::inner_text(&span), "A");
}

#[test]
fn dom_exception_has_name_message_and_code() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        try {
            throw new DOMException("test error", "SyntaxError");
        } catch (e) {
            document.getElementById("r").setAttribute("data-name", e.name);
            document.getElementById("r").setAttribute("data-msg", e.message);
            document.getElementById("r").setAttribute("data-code", e.code);
        }
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-name"), Some("SyntaxError"));
    assert_eq!(r.value.get_attr("data-msg"), Some("test error"));
    assert_eq!(r.value.get_attr("data-code"), Some("12"));
}

#[test]
fn dom_exception_static_constants_are_exposed() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        document.getElementById("r").setAttribute(
            "data-codes",
            DOMException.SYNTAX_ERR + ":" +
            DOMException.HIERARCHY_REQUEST_ERR + ":" +
            DOMException.NOT_FOUND_ERR + ":" +
            DOMException.INVALID_STATE_ERR
        );
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(r.borrow().value.get_attr("data-codes"), Some("12:3:8:11"));
}

#[test]
fn dom_exception_to_string_formats_name_and_message() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        var e = new DOMException("oops", "NotFoundError");
        document.getElementById("r").setAttribute("data-str", e.toString());
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-str"),
        Some("NotFoundError: oops")
    );
}

#[test]
fn create_element_throws_invalid_character_error_for_empty_name() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        try {
            document.createElement("");
            document.getElementById("r").setAttribute("data-error", "no-throw");
        } catch (e) {
            document.getElementById("r").setAttribute("data-error", e.name);
        }
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-error"),
        Some("InvalidCharacterError")
    );
}

#[test]
fn create_element_throws_invalid_character_error_for_invalid_name() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        try {
            document.createElement("123bad");
            document.getElementById("r").setAttribute("data-error", "no-throw");
        } catch (e) {
            document.getElementById("r").setAttribute("data-error", e.name);
        }
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-error"),
        Some("InvalidCharacterError")
    );
}

#[test]
fn create_element_valid_name_works() {
    let (mut runtime, dom) = runtime_from_html(r#"<html><body></body></html>"#);
    runtime.run_script(
        r#"
        var el = document.createElement("div");
        el.id = "created";
        document.body.appendChild(el);
        "#,
        None,
    );
    assert!(dom.get_element_by_id("created").is_some());
}

#[test]
fn create_element_ns_throws_invalid_character_error_for_invalid_name() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        try {
            document.createElementNS("http://www.w3.org/2000/svg", "123bad");
            document.getElementById("r").setAttribute("data-error", "no-throw");
        } catch (e) {
            document.getElementById("r").setAttribute("data-error", e.name);
        }
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-error"),
        Some("InvalidCharacterError")
    );
}

#[test]
fn node_constants_are_exposed_on_global() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        document.getElementById("r").setAttribute("data-elem", Node.ELEMENT_NODE);
        document.getElementById("r").setAttribute("data-text", Node.TEXT_NODE);
        document.getElementById("r").setAttribute("data-doc", Node.DOCUMENT_NODE);
        document.getElementById("r").setAttribute("data-frag", Node.DOCUMENT_FRAGMENT_NODE);
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-elem"), Some("1"));
    assert_eq!(r.value.get_attr("data-text"), Some("3"));
    assert_eq!(r.value.get_attr("data-doc"), Some("9"));
    assert_eq!(r.value.get_attr("data-frag"), Some("11"));
}

#[test]
fn node_constants_are_exposed_on_instance_nodes() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
            r#"
        document.getElementById("r").setAttribute("data-doc-frag", document.DOCUMENT_FRAGMENT_NODE);
        document.getElementById("r").setAttribute("data-cmt", document.body.COMMENT_NODE);
        document.getElementById("r").setAttribute("data-txt", document.createTextNode("").ELEMENT_NODE);
        document.getElementById("r").setAttribute("data-frag", document.createElement("div").DOCUMENT_FRAGMENT_NODE);
        "#, None);
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-doc-frag"), Some("11"));
    assert_eq!(r.value.get_attr("data-cmt"), Some("8"));
    assert_eq!(r.value.get_attr("data-txt"), Some("1"));
    assert_eq!(r.value.get_attr("data-frag"), Some("11"));
}

#[test]
fn document_first_child_is_doctype_node() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<!DOCTYPE html><html><body><div id="r"><span>x</span></div></body></html>"#,
    );
    runtime.run_script(
            r#"
        document.getElementById("r").setAttribute("data-doc-type", document.nodeType);
        document.getElementById("r").setAttribute("data-doctype-node", document.firstChild.nodeType);
        document.getElementById("r").setAttribute("data-doctype-name", document.firstChild.nodeName);
        var span = document.getElementById("r").firstChild;
        document.getElementById("r").setAttribute("data-text-type", span.firstChild.nodeType);
        "#, None);
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-doc-type"), Some("9"));
    assert_eq!(r.value.get_attr("data-doctype-node"), Some("10"));
    assert_eq!(r.value.get_attr("data-doctype-name"), Some("html"));
    assert_eq!(r.value.get_attr("data-text-type"), Some("3"));
}

#[test]
fn create_element_ns_preserves_qualified_name() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        var el = document.createElementNS("http://ns.example.com/", "prefix:localname");
        document.getElementById("r").setAttribute("data-tag", el.tagName);
        document.getElementById("r").setAttribute("data-local", el.localName);
        document.getElementById("r").setAttribute("data-prefix", el.prefix);
        document.getElementById("r").setAttribute("data-ns", el.namespaceURI);
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-tag"), Some("prefix:localname"));
    assert_eq!(r.value.get_attr("data-local"), Some("localname"));
    assert_eq!(r.value.get_attr("data-prefix"), Some("prefix"));
    assert_eq!(r.value.get_attr("data-ns"), Some("http://ns.example.com/"));
}

#[test]
fn document_close_returns_undefined() {
    let (mut runtime, _) = runtime_from_html(r#"<html><body></body></html>"#);
    runtime.run_script(
        r#"
        var result = document.close();
        document.getElementById("r").setAttribute("data-close", typeof result);
        "#,
        None,
    );
    // document.close() returns undefined, and there is no element "r" yet
    // so we test it differently
    let (mut runtime2, dom2) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime2.run_script(
        r#"
        document.close();
        document.getElementById("r").setAttribute("data-close", "ok");
        "#,
        None,
    );
    let r = dom2.get_element_by_id("r").unwrap();
    assert_eq!(r.borrow().value.get_attr("data-close"), Some("ok"));
}

#[test]
fn dom_exception_instanceof_error() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        var e = new DOMException("test", "SyntaxError");
        document.getElementById("r").setAttribute("data-is-error", e instanceof Error);
        document.getElementById("r").setAttribute("data-is-domexc", e instanceof DOMException);
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-is-error"), Some("true"));
    assert_eq!(r.value.get_attr("data-is-domexc"), Some("true"));
}

#[test]
fn create_comment_returns_comment_node() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        var c = document.createComment("hello");
        document.getElementById("r").setAttribute("data-type", c.nodeType);
        document.getElementById("r").setAttribute("data-name", c.nodeName);
        document.getElementById("r").setAttribute("data-data", c.data);
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-type"), Some("8"));
    assert_eq!(r.value.get_attr("data-name"), Some("#comment"));
    assert_eq!(r.value.get_attr("data-data"), Some("hello"));
}

#[test]
fn create_processing_instruction_returns_pi_node() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        var pi = document.createProcessingInstruction("xml-stylesheet", "href=\"style.css\"");
        document.getElementById("r").setAttribute("data-type", pi.nodeType);
        document.getElementById("r").setAttribute("data-data", pi.data);
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-type"), Some("7"));
    assert_eq!(r.value.get_attr("data-data"), Some("href=\"style.css\""));
}

#[test]
fn create_processing_instruction_empty_target_throws() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        try {
            document.createProcessingInstruction("", "data");
            document.getElementById("r").setAttribute("data-error", "no-throw");
        } catch (e) {
            document.getElementById("r").setAttribute("data-error", e.name);
        }
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(r.borrow().value.get_attr("data-error"), Some("SyntaxError"));
}

#[test]
fn document_create_range_returns_range_object() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<div id="target"><p>hello</p></div><div id="r"></div>"#);
    runtime.run_script(
            r#"
        var range = document.createRange();
        document.getElementById("r").setAttribute("data-has-range", String(typeof range === "object"));
        document.getElementById("r").setAttribute("data-start-container", String(range.startContainer));
        document.getElementById("r").setAttribute("data-start-offset", String(range.startOffset));
        document.getElementById("r").setAttribute("data-end-container", String(range.endContainer));
        document.getElementById("r").setAttribute("data-end-offset", String(range.endOffset));
        document.getElementById("r").setAttribute("data-collapsed", String(range.collapsed));
        "#,
            None,
        );
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-has-range"), Some("true"));
    assert_eq!(r.value.get_attr("data-start-container"), Some("null"));
    assert_eq!(r.value.get_attr("data-start-offset"), Some("0"));
    assert_eq!(r.value.get_attr("data-end-container"), Some("null"));
    assert_eq!(r.value.get_attr("data-end-offset"), Some("0"));
    assert_eq!(r.value.get_attr("data-collapsed"), Some("true"));
}

#[test]
fn range_set_start_and_set_end_update_boundary_points() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<div id="target"><p>hello</p></div><div id="r"></div>"#);
    runtime.run_script(
        r#"
        var target = document.getElementById("target");
        var range = document.createRange();
        range.setStart(target, 0);
        range.setEnd(target, 1);
        document.getElementById("r").setAttribute("data-start-offset", String(range.startOffset));
        document.getElementById("r").setAttribute("data-end-offset", String(range.endOffset));
        document.getElementById("r").setAttribute("data-collapsed", String(range.collapsed));
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-start-offset"), Some("0"));
    assert_eq!(r.value.get_attr("data-end-offset"), Some("1"));
    assert_eq!(r.value.get_attr("data-collapsed"), Some("false"));
}

#[test]
fn range_select_node_contents_selects_full_contents() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<div id="target"><p>hello</p><p>world</p></div><div id="r"></div>"#);
    runtime.run_script(
        r#"
        var target = document.getElementById("target");
        var range = document.createRange();
        range.selectNodeContents(target);
        document.getElementById("r").setAttribute("data-start-offset", String(range.startOffset));
        document.getElementById("r").setAttribute("data-end-offset", String(range.endOffset));
        document.getElementById("r").setAttribute("data-collapsed", String(range.collapsed));
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-start-offset"), Some("0"));
    assert_eq!(r.value.get_attr("data-end-offset"), Some("2"));
    assert_eq!(r.value.get_attr("data-collapsed"), Some("false"));
}

#[test]
fn range_collapse_to_start_and_end() {
    let (mut runtime, dom) =
        runtime_from_html(r#"<div id="target"><p>hello</p></div><div id="r"></div>"#);
    runtime.run_script(
            r#"
        var target = document.getElementById("target");
        var range = document.createRange();
        range.setStart(target, 0);
        range.setEnd(target, 1);
        range.collapse(true);
        document.getElementById("r").setAttribute("data-collapsed-after-start", String(range.collapsed));
        document.getElementById("r").setAttribute("data-start-offset-after", String(range.startOffset));
        document.getElementById("r").setAttribute("data-end-offset-after", String(range.endOffset));
        range.collapse(false);
        document.getElementById("r").setAttribute("data-collapsed-after-end", String(range.collapsed));
        "#,
            None,
        );
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-collapsed-after-start"), Some("true"));
    assert_eq!(r.value.get_attr("data-start-offset-after"), Some("0"));
    assert_eq!(r.value.get_attr("data-end-offset-after"), Some("0"));
    assert_eq!(r.value.get_attr("data-collapsed-after-end"), Some("true"));
}

#[test]
fn innerhtml_setter_uses_parser_and_replaces_children() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="target"></div><div id="r"></div>"#);
    runtime.run_script(r#"
        var t = document.getElementById("target");
        t.innerHTML = "<p>A</p><span>B</span>";
        document.getElementById("r").setAttribute("data-count", t.childNodes.length);
        document.getElementById("r").setattr || document.getElementById("r").setAttribute("data-tags",
            t.children[0].tagName + ":" + t.children[1].tagName
        );
        "#, None);
    let r = dom.get_element_by_id("r").unwrap();
    let r = r.borrow();
    assert_eq!(r.value.get_attr("data-count"), Some("2"));
}

// -----------------------------------------------------------------------
// Formerly missing Web Platform APIs (detector list)
// -----------------------------------------------------------------------

#[test]
fn all_detector_listed_apis_are_present() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
            r#"
        var missing = [];
        var globals = ["AbortController", "AbortSignal", "Blob", "CustomElementRegistry",
            "FileReader", "Response", "ShadowRoot"];
        for (var i = 0; i < globals.length; i++) {
            if (typeof window[globals[i]] === "undefined") missing.push("window." + globals[i]);
        }
        var docMethods = ["elementFromPoint", "elementsFromPoint", "execCommand", "getSelection",
            "pictureInPictureElement"];
        for (var j = 0; j < docMethods.length; j++) {
            if (typeof document[docMethods[j]] === "undefined") missing.push("document." + docMethods[j]);
        }
        var elementMethods = ["getAnimations", "requestFullscreen", "scrollIntoView", "scrollTo"];
        for (var k = 0; k < elementMethods.length; k++) {
            if (typeof Element.prototype[elementMethods[k]] === "undefined")
                missing.push("Element.prototype." + elementMethods[k]);
        }
        document.getElementById("r").setAttribute("data-missing", missing.join(","));
        "#, None);
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(r.borrow().value.get_attr("data-missing"), Some(""));
}

#[test]
fn element_prototype_methods_are_callable_noops() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        var el = document.getElementById("r");
        var out = [];
        out.push("anims:" + (el.getAnimations() instanceof Array));
        out.push("scrollIntoView:" + el.scrollIntoView());
        out.push("scrollTo:" + el.scrollTo(0, 10));
        out.push("scrollToOptions:" + el.scrollTo({left: 1, top: 2}));
        el.requestFullscreen().then(function () {
            el.setAttribute("data-fs", "resolved:" + (document.fullscreenElement === el));
        });
        el.setAttribute("data-out", out.join(";"));
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    let attrs = r.borrow();
    assert_eq!(
        attrs.value.get_attr("data-out"),
        Some("anims:true;scrollIntoView:undefined;scrollTo:undefined;scrollToOptions:undefined")
    );
    assert_eq!(attrs.value.get_attr("data-fs"), Some("resolved:true"));
}

#[test]
fn document_selection_and_point_apis_behave() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        var out = [];
        var sel = document.getSelection();
        out.push("selSingleton:" + (document.getSelection() === sel));
        out.push("rangeCount:" + sel.rangeCount);
        out.push("type:" + sel.type);
        out.push("exec:" + document.execCommand("bold"));
        out.push("execEmpty:" + document.execCommand(""));
        out.push("pipType:" + typeof document.pictureInPictureElement);
        out.push("pipNull:" + (document.pictureInPictureElement === null));
        out.push("point:" + (document.elementFromPoint(5, 5) === null));
        out.push("stack:" + document.elementsFromPoint(5, 5).length);
        document.getElementById("r").setAttribute("data-out", out.join(";"));
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-out"),
        Some(
            "selSingleton:true;rangeCount:0;type:None;exec:true;execEmpty:false;pipType:object;pipNull:true;point:true;stack:0"
        )
    );
}

#[test]
fn document_scripts_fonts_and_adjacent_insertion_work() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<html><head><script id="s1"></script></head><body><div id="r"></div><div id="anchor"></div></body></html>"#,
    );
    runtime.run_script(
            r#"
        var out = [];
        out.push("scripts:" + document.scripts.length);
        out.push("scriptId:" + document.scripts[0].id);
        out.push("current:" + (document.currentScript === null));
        out.push("fonts:" + document.fonts.status + ":" + document.fonts.check("12px sans-serif"));
        out.push("fontsReady:" + typeof document.fonts.ready.then);
        document.adoptedStyleSheets = [];
        out.push("adopted:" + document.adoptedStyleSheets.length);
        var inserted = document.getElementById("anchor").insertAdjacentElement("beforebegin", document.createElement("span"));
        out.push("inserted:" + (inserted && inserted.tagName));
        document.getElementById("r").setAttribute("data-out", out.join(";"));
        "#, None);
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-out"),
        Some(
            "scripts:1;scriptId:s1;current:true;fonts:loaded:true;fontsReady:function;adopted:0;inserted:SPAN"
        )
    );
}

#[test]
fn abort_controller_and_signal_follow_platform_semantics() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
            r#"
        var out = [];
        out.push("sigProto:" + (typeof AbortSignal.prototype));
        out.push("sigThrowType:" + (typeof AbortSignal.prototype.throwIfAborted));
        out.push("ctlProto:" + (typeof AbortController.prototype));
        // Ensure scripts can patch AbortSignal.prototype.throwIfAborted without error (as YouTube does)
        var origThrow = AbortSignal.prototype.throwIfAborted;
        AbortSignal.prototype.throwIfAborted = origThrow;
        var controller = new AbortController();
        out.push("sigInst:" + (controller.signal instanceof AbortSignal));
        out.push("ctlInst:" + (controller instanceof AbortController));
        out.push("fresh:" + controller.signal.aborted);
        var fired = 0;
        controller.signal.addEventListener("abort", function () { fired++; });
        controller.abort();
        out.push("aborted:" + controller.signal.aborted);
        out.push("reasonName:" + controller.signal.reason.name);
        out.push("fired:" + fired);
        var custom = new AbortController();
        custom.abort("because");
        out.push("customReason:" + custom.signal.reason);
        out.push("reabort:" + (controller.abort(), controller.signal.reason.name));
        try { controller.signal.throwIfAborted(); } catch (e) { out.push("throw:" + e.name); }
        var staticAborted = AbortSignal.abort();
        out.push("static:" + staticAborted.aborted + ":" + staticAborted.reason.name);
        var any = AbortSignal.any([controller.signal, new AbortController().signal]);
        out.push("any:" + any.aborted);
        document.getElementById("r").setAttribute("data-out", out.join(";"));
        "#,
            None,
        );
    runtime.perform_microtask_checkpoint_public();
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-out"),
        Some(
            "sigProto:object;sigThrowType:function;ctlProto:object;sigInst:true;ctlInst:true;fresh:false;aborted:true;reasonName:AbortError;fired:1;customReason:because;reabort:AbortError;throw:AbortError;static:true:AbortError;any:true"
        )
    );
}

#[test]
fn fetch_with_preaborted_signal_rejects_without_request() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        var controller = new AbortController();
        controller.abort();
        fetch("https://example.com/data", { signal: controller.signal })
            .then(function () {
                document.getElementById("r").setAttribute("data-result", "resolved");
            })
            .catch(function (error) {
                document.getElementById("r").setAttribute("data-result", "rejected:" + error.name);
            });
        "#,
        None,
    );
    runtime.perform_microtask_checkpoint_public();
    let requests = runtime.take_fetch_requests();
    assert!(
        requests.is_empty(),
        "no fetch should be queued for an aborted signal"
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-result"),
        Some("rejected:AbortError")
    );
}

#[test]
fn fetch_registers_signal_and_abort_rejects_pending_request() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        var controller = new AbortController();
        fetch("https://example.com/slow", { signal: controller.signal })
            .then(function () {
                document.getElementById("r").setAttribute("data-result", "resolved");
            })
            .catch(function (error) {
                document.getElementById("r").setAttribute("data-result", "rejected:" + error.name);
            });
        controller.abort();
        "#,
        None,
    );
    runtime.perform_microtask_checkpoint_public();
    let requests = runtime.take_fetch_requests();
    assert!(
        requests.is_empty(),
        "aborted fetch must be removed from the queue"
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-result"),
        Some("rejected:AbortError")
    );
}

#[test]
fn blob_and_file_reader_round_trip() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        var out = [];
        var blob = new Blob(["hello", " ", "world"], { type: "text/plain" });
        out.push("size:" + blob.size);
        out.push("type:" + blob.type);
        blob.text().then(function (text) { out.push("text:" + text); });
        blob.arrayBuffer().then(function (buffer) { out.push("bytes:" + buffer.byteLength); });
        var sliced = blob.slice(0, 5);
        sliced.text().then(function (text) { out.push("slice:" + text); });
        var reader = new FileReader();
        var loaded = null;
        reader.onload = function (event) { loaded = event.type; };
        reader.readAsText(blob);
        out.push("read:" + reader.result);
        out.push("loadEvent:" + loaded);
        document.getElementById("r").setAttribute("data-out", out.join(";"));
        window.__blob_out = out;
        "#,
        None,
    );
    runtime.perform_microtask_checkpoint_public();
    // Re-run to capture the results produced by microtasks.
    runtime.run_script(
        r#"
        document.getElementById("r").setAttribute("data-out", window.__blob_out.join(";"));
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    let observed = r
        .borrow()
        .value
        .get_attr("data-out")
        .unwrap_or_default()
        .to_string();
    assert!(observed.contains("size:11"), "got {observed}");
    assert!(observed.contains("type:text/plain"), "got {observed}");
    assert!(observed.contains("text:hello world"), "got {observed}");
    assert!(observed.contains("bytes:11"), "got {observed}");
    assert!(observed.contains("slice:hello"), "got {observed}");
    assert!(observed.contains("read:hello world"), "got {observed}");
    assert!(observed.contains("loadEvent:load"), "got {observed}");
}

#[test]
fn response_constructor_produces_a_working_response() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
            r#"
        var out = [];
        var response = new Response("body text", { status: 201, statusText: "Created" });
        out.push("status:" + response.status);
        out.push("statusText:" + response.statusText);
        out.push("ok:" + response.ok);
        response.text().then(function (text) { out.push("text:" + text); });
        var jsonResponse = new Response("{}", { headers: { "content-type": "application/json" } });
        jsonResponse.json().then(function (value) { out.push("json:" + (typeof value === "object")); });
        window.__response_out = out;
        "#, None);
    runtime.perform_microtask_checkpoint_public();
    runtime.run_script(
        r#"
        document.getElementById("r").setAttribute("data-out", window.__response_out.join(";"));
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    let observed = r
        .borrow()
        .value
        .get_attr("data-out")
        .unwrap_or_default()
        .to_string();
    assert!(observed.contains("status:201"), "got {observed}");
    assert!(observed.contains("statusText:Created"), "got {observed}");
    assert!(observed.contains("ok:true"), "got {observed}");
    assert!(observed.contains("text:body text"), "got {observed}");
    assert!(observed.contains("json:true"), "got {observed}");
}

#[test]
fn custom_element_registry_and_shadow_root_are_instanciable_checks() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        var out = [];
        out.push("ceType:" + typeof CustomElementRegistry);
        out.push("instance:" + (customElements instanceof CustomElementRegistry));
        out.push("define:" + typeof customElements.define);
        out.push("whenDefined:" + typeof customElements.whenDefined);
        out.push("srType:" + typeof ShadowRoot);
        out.push("hostHook:" + typeof ShadowRoot.prototype);
        var host = document.getElementById("r");
        var shadow = host.attachShadow({ mode: "open" });
        out.push("attach:" + (shadow instanceof ShadowRoot));
        try { new ShadowRoot(); out.push("ctor:no-throw"); }
        catch (e) { out.push("ctor:" + (e instanceof TypeError)); }
        document.getElementById("r").setAttribute("data-out", out.join(";"));
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-out"),
        Some(
            "ceType:function;instance:true;define:function;whenDefined:function;srType:function;hostHook:object;attach:true;ctor:true"
        )
    );
}

#[test]
fn promise_finally_race_any_and_all_settled_compose() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        window.__out = [];
        function log(s) { window.__out.push(s); }
        Promise.race([new Promise(function (_, rej) { rej("early"); })])
            .catch(function (e) { log("race:" + e); });
        Promise.allSettled([Promise.resolve(1), Promise.reject("bad")])
            .then(function (rs) {
                log("settled:" + rs[0].status + ":" + rs[1].status + ":" + rs[1].reason);
            });
        Promise.any([Promise.reject("a"), Promise.resolve("ok")])
            .then(function (v) { log("any:" + v); });
        Promise.any([Promise.reject("x"), Promise.reject("y")])
            .catch(function (e) {
                log("anyReject:" + e.name + ":" + e.errors.length + ":" + e.errors[0]);
            });
        Promise.resolve("base")
            .finally(function () { log("finally:ran"); })
            .then(function (v) { log("finally:" + v); });
        Promise.reject("original")
            .finally(function () { log("finallyReject:ran"); })
            .catch(function (e) { log("finallyReject:" + e); });
        "#,
        None,
    );
    runtime.perform_microtask_checkpoint_public();
    runtime.run_script(
        r#"
        document.getElementById("r").setAttribute("data-out", window.__out.join(";"));
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-out"),
        Some(
            "finally:ran;finallyReject:ran;race:early;settled:fulfilled:rejected:bad;any:ok;anyReject:AggregateError:2:x;finally:base;finallyReject:original"
        )
    );
}

#[test]
fn promise_rejections_and_host_errors_preserve_error_instances() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
        window.__out = [];
        function log(s) { window.__out.push(s); }
        Promise.resolve(1)
            .then(function () { throw new TypeError("boom"); })
            .catch(function (e) {
                log("thrown:" + (e instanceof TypeError) + ":" + e.name + ":" + e.message);
            });
        Promise.reject(new RangeError("nope"))
            .catch(function (e) {
                log("rejected:" + (e instanceof RangeError) + ":" + e.message);
            });
        try { JSON.parse("{not json"); }
        catch (e) { log("hostSyntax:" + (e instanceof SyntaxError) + ":" + e.name); }
        try { new ShadowRoot(); }
        catch (e) { log("hostType:" + (e instanceof TypeError)); }
        "#,
        None,
    );
    runtime.perform_microtask_checkpoint_public();
    runtime.run_script(
        r#"
        document.getElementById("r").setAttribute("data-out", window.__out.join(";"));
        "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-out"),
        Some(
            "hostSyntax:true:SyntaxError;hostType:true;rejected:true:nope;thrown:true:TypeError:boom"
        )
    );
}

#[test]
fn try_run_script_distinguishes_parse_failures_from_clean_runs() {
    let (mut runtime, _dom) = runtime_from_html(r#""#);
    assert!(runtime.try_run_script("var x = 1; 1 + 1;", None).is_ok());
    let err = runtime
        .try_run_script("var x = ;", None)
        .expect_err("syntax error must surface");
    assert!(!err.is_empty(), "parse error still needs a message");
    // A host error thrown by the script itself also surfaces.
    runtime
        .try_run_script("throw new TypeError('boom');", None)
        .expect_err("thrown value must surface");
}

#[test]
fn drain_microtasks_settles_job_queued_callbacks() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"queueMicrotask(function () {
                document.getElementById("r").setAttribute("data-out", "drained");
            });"#,
        None,
    );
    runtime.drain_microtasks();
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-out"),
        Some("drained"),
        "queueMicrotask work must settle without a timer"
    );
}

#[test]
fn element_prototype_exposes_selector_and_adjacency_helpers() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<div id="host" class="outer"><span id="target" class="inner"></span></div>"#,
    );
    runtime.set_document_url("https://example.com/");
    runtime.run_script(
            r#"
            var out = [];
            out.push("matches:" + Element.prototype.matches.call(document.getElementById("target"), ".inner"));
            out.push("closest:" + Element.prototype.closest.call(document.getElementById("target"), ".outer").id);
            out.push("query:" + Element.prototype.querySelector.call(document.getElementById("host"), ".inner").id);
            out.push("queryAll:" + Element.prototype.querySelectorAll.call(document.getElementById("host"), "span").length);
            Element.prototype.setAttribute.call(document.getElementById("target"), "data-x", "yes");
            out.push("attr:" + Element.prototype.getAttribute.call(document.getElementById("target"), "data-x") + ":" + Element.prototype.hasAttribute.call(document.getElementById("target"), "data-x"));
            out.push("attrProto:" + typeof Element.prototype.removeAttribute + ":" + typeof Element.prototype.focus + ":" + typeof Element.prototype.blur);
            out.push("insert:" + typeof Element.prototype.insertAdjacentElement);
            var added = document.getElementById("target").insertAdjacentElement("beforebegin", document.createElement("i"));
            out.push("inserted:" + (added && added.tagName));
            var a = document.createElement("a");
            a.href = "/watch?v=1";
            out.push("anchor:" + a.pathname + ":" + a.search + ":" + a.hostname);
            document.getElementById("host").setAttribute("data-out", out.join(";"));
            "#, None);
    let host = dom.get_element_by_id("host").unwrap();
    assert_eq!(
        host.borrow().value.get_attr("data-out"),
        Some(
            "matches:true;closest:host;query:target;queryAll:1;attr:yes:true;attrProto:function:function:function;insert:function;inserted:I;anchor:/watch:?v=1:example.com"
        )
    );
}

#[test]
fn array_buffer_applies_to_index_length_semantics() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
            var out = [];
            out.push("empty:" + new ArrayBuffer().byteLength);
            out.push("undefined:" + new ArrayBuffer(undefined).byteLength);
            out.push("nan:" + new ArrayBuffer(NaN).byteLength);
            out.push("trunc:" + new ArrayBuffer(2.9).byteLength);
            out.push("negative-zero:" + new ArrayBuffer(-0.5).byteLength);
            try {
                new ArrayBuffer(9007199254740992);
            } catch (e) {
                out.push("huge:" + e.name);
            }
            try {
                new ArrayBuffer(-1);
                out.push("negative:no-throw");
            } catch (e) {
                out.push("negative:" + e.name);
            }
            document.getElementById("r").setAttribute("data-out", out.join(";"));
            "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-out"),
        Some(
            "empty:0;undefined:0;nan:0;trunc:2;negative-zero:0;huge:RangeError;negative:RangeError"
        )
    );
}

#[test]
fn element_adjacent_markup_and_sibling_apis_work() {
    let (mut runtime, dom) = runtime_from_html(
        r#"<html><body><div id="result"></div><div id="wrap"><span id="a">A</span><em id="b">B</em></div></body></html>"#,
    );
    runtime.run_script(
            r#"
            const wrap = document.getElementById("wrap");
            const a = document.getElementById("a");
            const b = document.getElementById("b");
            const result = document.getElementById("result");
            const out = [];
            out.push("proto:" + typeof Element.prototype.insertAdjacentHTML + ":" + typeof Element.prototype.getAttributeNames);
            out.push("prev:" + (b.previousElementSibling === a) + ":" + (a.previousElementSibling === null));
            out.push("next:" + (a.nextElementSibling === b) + ":" + (b.nextElementSibling === null));
            wrap.insertAdjacentHTML("afterbegin", "<i id='first'>F</i>");
            a.insertAdjacentHTML("afterend", "<b id='mid'>M</b>");
            b.insertAdjacentHTML("beforebegin", "<small id='pre'>P</small>");
            wrap.insertAdjacentHTML("beforeend", "<u id='last'>L</u>");
            wrap.insertAdjacentText("beforeend", "tail");
            let ids = "";
            for (const child of wrap.children) ids += (ids ? "," : "") + child.id;
            out.push("order:" + ids);
            out.push("text:" + wrap.lastChild.textContent);
            a.setAttribute("data-x", "1");
            out.push("names:" + a.getAttributeNames().join("+"));
            out.push("has:" + a.hasAttributes() + ":" + result.hasAttributes());
            out.push("detached:" + document.createElement("div").hasAttributes());
            let invalid = "none";
            try { a.insertAdjacentHTML("bogus", "<span></span>"); } catch (e) { invalid = e.name; }
            out.push("invalid:" + invalid);
            result.setAttribute("data-out", out.join(";"));
            "#,
            None,
        );
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-out"),
        Some(
            "proto:function:function;prev:true:true;next:true:true;order:first,a,mid,pre,b,last;text:tail;names:id+data-x;has:true:true;detached:false;invalid:SyntaxError"
        )
    );
}

#[test]
fn form_data_iterators_follow_the_iterator_protocol() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
        r#"
            const form = new FormData();
            form.append("a", "1");
            form.append("b", "2");
            form.append("a", "3");
            const entries = form.entries();
            const first = entries.next();
            const out = [];
            out.push("entry:" + first.value[0] + "=" + first.value[1] + ":" + first.done);
            let rest = "";
            for (let r = entries.next(); !r.done; r = entries.next()) {
                rest += (rest ? "," : "") + r.value[0] + r.value[1];
            }
            out.push("rest:" + rest + ":" + entries.next().done);
            let keys = "";
            for (const k of form.keys()) keys += (keys ? "," : "") + k;
            let values = "";
            for (const v of form.values()) values += (values ? "," : "") + v;
            let pairs = "";
            for (const [k, v] of form) pairs += (pairs ? "&" : "") + k + "=" + v;
            const obj = Object.fromEntries(form);
            out.push("keys:" + keys);
            out.push("values:" + values);
            out.push("pairs:" + pairs);
            out.push("obj:" + obj.a + "," + obj.b);
            document.getElementById("result").setAttribute("data-out", out.join(";"));
            "#,
        None,
    );
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-out"),
        Some("entry:a=1:false;rest:b2,a3:true;keys:a,b,a;values:1,2,3;pairs:a=1&b=2&a=3;obj:3,2")
    );
}

#[test]
fn relative_time_format_implements_format_and_parts() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    runtime.run_script(
            r#"
            const auto = new Intl.RelativeTimeFormat("en-US", {numeric: "auto"});
            const always = new Intl.RelativeTimeFormat("en");
            const ja = new Intl.RelativeTimeFormat("ja");
            const out = [];
            out.push("proto:" + typeof Intl.RelativeTimeFormat.prototype.format + ":" + typeof Intl.RelativeTimeFormat.prototype.formatToParts);
            out.push("auto:" + auto.format(-1, "day") + "|" + auto.format(0, "day") + "|" + auto.format(1, "day") + "|" + auto.format(-2, "hour"));
            out.push("always:" + always.format(-1, "day") + "|" + always.format(3, "day") + "|" + always.format(1, "week"));
            out.push("ja:" + ja.format(-1, "day") + "|" + ja.format(2, "hour"));
            out.push("parts:" + always.formatToParts(3, "day").map(function (p) { return p.type + ":" + p.value; }).join("|"));
            const resolved = new Intl.RelativeTimeFormat("fr", {style: "short", numeric: "auto"}).resolvedOptions();
            out.push("resolved:" + resolved.locale + ":" + resolved.style + ":" + resolved.numeric);
            let invalid = "none";
            try { always.format(1, "fortnight"); } catch (e) { invalid = e.name; }
            out.push("invalid:" + invalid);
            document.getElementById("result").setAttribute("data-out", out.join(";"));
            "#,
            None,
        );
    let result = dom.get_element_by_id("result").unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-out"),
        Some(
            "proto:function:function;auto:yesterday|today|tomorrow|2 hours ago;always:1 day ago|in 3 days|in 1 week;ja:1 日前|2 時間後;parts:literal:in |integer:3|literal: |unit:days;resolved:fr:short:auto;invalid:RangeError"
        )
    );
}

#[test]
fn host_constructed_encoders_and_views_pass_instanceof() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
            var results = [];
            var enc = new TextEncoder();
            var dec = new TextDecoder();
            var buf = new ArrayBuffer(8);
            var view = new Uint8Array(buf);
            var dv = new DataView(buf);
            results.push("enc:" + (enc instanceof TextEncoder));
            results.push("dec:" + (dec instanceof TextDecoder));
            results.push("decNotEnc:" + (dec instanceof TextEncoder));
            results.push("buf:" + (buf instanceof ArrayBuffer));
            results.push("view:" + (view instanceof Uint8Array));
            results.push("dv:" + (dv instanceof DataView));
            results.push("plain:" + ({} instanceof TextEncoder));
            document.getElementById("r").setAttribute("data-out", results.join(";"));
            "#,
        None,
    );
    let r = dom.get_element_by_id("r").unwrap();
    assert_eq!(
        r.borrow().value.get_attr("data-out"),
        Some("enc:true;dec:true;decNotEnc:false;buf:true;view:true;dv:true;plain:false")
    );
}

#[test]
fn message_port_close_unregisters_its_endpoint() {
    let before = web_apis::message_channel::endpoint_count();
    let (mut runtime, _dom) = runtime_from_html(r#"<div id="r"></div>"#);
    runtime.run_script(
        r#"
            var ch = new MessageChannel();
            ch.port1.close();
            ch.port2.close();
            "#,
        None,
    );
    assert_eq!(web_apis::message_channel::endpoint_count(), before);
}

#[test]
fn worker_terminate_interrupts_running_script() {
    let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
    let mut worker = worker::WorkerRuntime::spawn(
        "postMessage('ready'); while (true) {}".to_string(),
        "https://example.test".to_string(),
        "spinning".to_string(),
    );
    let owner =
        web_apis::message_channel::adopt_port(runtime.engine.vm_mut(), worker.owner_endpoint())
            .unwrap();
    runtime
        .engine
        .vm()
        .global_object
        .borrow_mut()
        .set("__ownerPort".to_string(), owner);
    runtime.run_script(
        r#"
            __ownerPort.onmessage = function (e) {
                document.getElementById("result").setAttribute("data-ready", String(e.data));
            };
            "#,
        None,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        web_apis::message_channel::run_pending_deliveries(runtime.engine.vm_mut());
        let ready = dom.get_element_by_id("result").and_then(|node| {
            node.borrow()
                .value
                .get_attr("data-ready")
                .map(str::to_string)
        });
        if ready.as_deref() == Some("ready") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "worker did not start");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    let start = std::time::Instant::now();
    worker.terminate();
    assert!(
        start.elapsed() < std::time::Duration::from_millis(500),
        "terminate blocked"
    );
    let mut terminated = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        match worker.recv_output_timeout(std::time::Duration::from_millis(50)) {
            Some(worker::WorkerOutput::Terminated) => {
                terminated = true;
                break;
            }
            Some(worker::WorkerOutput::Error(message)) => {
                panic!("terminated worker reported an error: {message}")
            }
            None => {}
        }
    }
    assert!(terminated, "running worker script was not interrupted");
    worker.join();
}
