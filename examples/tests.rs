use orinium_browser::{
    ProcessHandler,
    browser::core::resource_loader::BrowserResourceLoader,
    engine::{
        css::matcher::ElementChain,
        css::parser::Parser as CssParser,
        html::{
            HtmlNodeType,
            parser::{ClassicScriptExecution, DomTree, Parser as HtmlParser},
        },
        js::{
            JsFetchResponse, JsRuntime, ModuleFetcher, loader::DocumentScriptRunner,
            missing_api_detector,
        },
        layouter::{
            InheritedCss, align_table_columns, build_layout_and_info,
            constrain_auto_grid_track_items, correct_atomic_inline_spacing_with_info,
            css_resolver::{
                CssResolver, MediaEnvironment, ResolvedStyles, StyleOrigin, append_resolved_styles,
            },
            types::{TextFlowStyle, TextStyle},
        },
        renderer_model::{AffineTransform, DrawCommand, Rect as DrawRect, generate_draw_commands},
        tree::NodeRef,
    },
    platform::{
        audio::default_audio_sink_factory,
        network::{NetworkConfig, NetworkCore},
        renderer::text_measurer::PlatformTextMeasurer,
    },
};

use colored::*;

use anyhow::Result;
use std::{env, rc::Rc, sync::Arc};
use ui_layout::{LayoutBox, LayoutChild, LayoutEngine, LayoutNode};

/// Fetches script and module source synchronously through the browser network
/// stack. The headless harnesses are single-threaded, so a blocking fetch is
/// the correct shape here.
struct NetworkScriptFetcher {
    loader: std::rc::Rc<BrowserResourceLoader>,
}

impl ModuleFetcher for NetworkScriptFetcher {
    fn fetch(&mut self, url: &str) -> Result<String, String> {
        let url: url::Url = url
            .parse()
            .map_err(|error| format!("invalid script URL {url:?}: {error}"))?;
        let response = self
            .loader
            .fetch_blocking(url.clone())
            .map_err(|error| format!("script fetch failed: {error} url={}", url.as_str()))?;
        Ok(String::from_utf8_lossy(&response.body).to_string())
    }
}

/// Dispatches the `fetch()` calls a document's scripts made. The headless
/// harness has no browser thread to do it, so the dump/test commands resolve
/// them synchronously through the same loader that fetched the scripts.
fn pump_fetches(runtime: &mut JsRuntime, loader: &BrowserResourceLoader) {
    loop {
        let requests = runtime.take_fetch_requests();
        if requests.is_empty() {
            break;
        }
        for request in requests {
            let Ok(url) = request.url.parse() else {
                continue;
            };
            match loader.fetch_blocking(url) {
                Ok(response) => runtime.resolve_fetch(
                    request.id,
                    JsFetchResponse {
                        url: response.url,
                        status: response.status.as_u16(),
                        status_text: response.status_text,
                        redirected: false,
                        body: response.body,
                        headers: response.headers,
                    },
                ),
                Err(error) => log::info!("fetch failed for {}: {error}", request.url),
            }
        }
    }

    // `<link>` resources: stylesheets and module preloads load as soon as the
    // element is in the document. The host fetches them here and the runtime
    // queues the element's load/error event as a later task.
    for link in runtime.take_link_loads() {
        let wanted = matches!(link.rel.as_str(), "stylesheet" | "modulepreload");
        if !wanted {
            continue;
        }
        let result = link
            .url
            .parse()
            .ok()
            .and_then(|url| loader.fetch_blocking(url).ok());
        match result {
            Some(response) => {
                let source = String::from_utf8_lossy(&response.body).to_string();
                runtime.complete_link_load(link.dom_id, &link.rel, &link.url, true, Some(source));
            }
            None => {
                runtime.complete_link_load(link.dom_id, &link.rel, &link.url, false, None);
            }
        }
    }
    runtime.run_link_events();
}

fn main() -> Result<()> {
    // JS execution recurses natively per JS frame (the bytecode interpreter
    // is one large match), and deep component trees (e.g. a Svelte app)
    // exceed both the default 8 MiB main-thread stack and pixi_byte's old
    // 256-frame call-depth guard. Run the harness on a thread with a large
    // stack so the VM's own depth guard (2048) is the limiting factor.
    let child = std::thread::Builder::new()
        .name("orinium-tests".to_string())
        .stack_size(512 * 1024 * 1024)
        .spawn(run)
        .expect("failed to spawn test harness thread");
    match child.join() {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn run() -> Result<()> {
    #[cfg(feature = "dhat-heap")]
    let _profiler = dhat::Profiler::new_heap();

    env_logger::init();

    if let Some(handler) = ProcessHandler::current() {
        handler.handle();
    }

    let args: Vec<String> = env::args().collect();
    if args.len() >= 2 {
        match args[1].as_str() {
            "help" => {
                if args.len() == 3 {
                    let command = &args[2];
                    let commands = get_commands();
                    if let Some((description, args, delail)) = commands.get(command.as_str()) {
                        println!(
                            "{}",
                            format!("Help for command: {}", command).bold().underline()
                        );
                        println!("\n{}:", "Description".bold());
                        println!("  {}", description);
                        println!("\n{}:", "Usage".bold());
                        println!("  cargo run --example tests {} {}", command, args);
                        if !delail.is_empty() {
                            println!("\n{}:", "Details".bold());
                            println!("  {}", delail);
                        }
                    } else {
                        eprintln!("Unknown command: {}", command);
                        let command_list: Vec<&str> = commands.keys().copied().collect();
                        if let Some(suggested) = suggest_command(command, &command_list) {
                            eprintln!("Did you mean: {} ?", suggested);
                        }
                    }
                } else {
                    let commands = get_commands();
                    println!("{}", "Orinium Browser Test Application".bold().underline());
                    println!("\n{}", "Usage:".bold());
                    println!("  cargo run --example tests [COMMAND] [ARGS]\n");

                    println!("{}", "Available Commands:".bold());
                    for (name, (description, args, _detail)) in &commands {
                        println!(
                            "  {:<15} {:<8} - {}",
                            name.green().bold(),
                            args.cyan(),
                            description
                        );
                    }

                    println!("\n{}", "Note:".bold());
                    println!("  - URLs must include the scheme (e.g. http://, https://, data:).");

                    println!("\nTo see more details about a specific command, run:");
                    println!("  cargo run --example tests help [COMMAND]");
                }
            }
            "parse_dom" => {
                if args.len() == 3 || args.len() == 4 || args.len() == 5 {
                    let url = &args[2];
                    println!("Parsing DOM for URL: {}", url);
                    let net = NetworkCore::new().expect("Failed to create NetworkCore instansce");
                    let loader = BrowserResourceLoader::with_network(net);
                    let resp = loader
                        .fetch_blocking(url.parse()?)
                        .expect("Failed to fetch URL");
                    let html = String::from_utf8_lossy(&resp.body).to_string();
                    println!(
                        "Fetched HTML (first 50 chars):\n{}",
                        html.chars().take(50).collect::<String>()
                    );
                    let mut parser = HtmlParser::new(&html);
                    let dom = parser.parse();
                    if args.len() >= 4 {
                        let hide_tag_names: Vec<String> =
                            args[3].split(',').map(|s| s.to_ascii_lowercase()).collect();

                        let hidden_attr = if args.len() == 5 {
                            args[4].eq_ignore_ascii_case("true")
                        } else {
                            false
                        };

                        dom.traverse(&mut |node_rc: &NodeRef<HtmlNodeType>| {
                            let mut node = node_rc.borrow_mut();

                            if let Some(tag_name) = node.value.tag_name()
                                && hide_tag_names
                                    .iter()
                                    .any(|hide: &String| hide == &tag_name.to_ascii_lowercase())
                            {
                                node.clear_children();
                            }

                            if hidden_attr
                                && let HtmlNodeType::Element { attributes, .. } = &mut node.value
                            {
                                attributes.clear();
                            }
                        });
                    }
                    println!("DOM Tree:\n{}", dom);
                } else {
                    eprintln!("Please provide a URL for DOM parsing test.");
                }
            }
            "parse_cssom" => {
                if args.len() == 3 {
                    let url = &args[2];
                    println!("Parsing CSSOM for URL: {}", url);
                    let net = NetworkCore::new().expect("Failed to create NetworkCore instansce");
                    let loader = BrowserResourceLoader::with_network(net);
                    let resp = loader
                        .fetch_blocking(url.parse()?)
                        .expect("Failed to fetch URL");
                    let css = String::from_utf8_lossy(&resp.body).to_string();
                    println!(
                        "Fetched CSS (first 50 chars):\n{}",
                        css.chars().take(50).collect::<String>()
                    );
                    let mut parser = orinium_browser::engine::css::parser::Parser::new(&css);
                    let cssom = parser.parse()?;
                    println!("CSSOM Tree:\n{}", cssom);
                } else {
                    eprintln!("Please provide a URL for CSSOM parsing test.");
                }
            }
            "send_request" => {
                if args.len() == 3 {
                    let url = &args[2];
                    println!("Sending request to URL: {}", url);
                    let net = NetworkCore::new().expect("Failed to create NetworkCore instansce");
                    net.set_network_config(NetworkConfig {
                        follow_redirects: false,
                        ..Default::default()
                    });
                    match net.fetch_blocking(url) {
                        Ok(resp) => {
                            println!("Response Status: {}", resp.status.as_u16());
                            println!("Response Headers:");
                            for (key, value) in &resp.headers {
                                println!("{}: {}", key, value);
                            }
                            println!("Response Body:");
                            println!("Body size: {} bytes", resp.body.len());

                            if let Ok(text) =
                                std::str::from_utf8(&resp.body[..resp.body.len().min(1024)])
                            {
                                println!("Preview:\n{}", text);
                            }
                        }
                        Err(e) => {
                            eprintln!("Failed to send request: {}", e);
                        }
                    }
                } else {
                    eprintln!("Please provide a URL for sending request test.");
                }
            }
            "fetch_url" => {
                if args.len() == 3 {
                    let url = &args[2];
                    println!("Fetching URL: {}", url);
                    let net = NetworkCore::new().expect("Failed to create NetworkCore instansce");
                    match net.fetch_blocking(url) {
                        Ok(resp) => {
                            println!("Response Reason-Phrase: {}", resp.reason_phrase);
                            println!("Response Headers:");
                            for (key, value) in &resp.headers {
                                println!("{}: {}", key, value);
                            }
                            println!("Response Body:");
                            println!("Body size: {} bytes", resp.body.len());

                            if let Ok(text) =
                                std::str::from_utf8(&resp.body[..resp.body.len().min(1024)])
                            {
                                println!("Preview:\n{}", text);
                            }
                        }
                        Err(e) => {
                            eprintln!("Failed to fetch URL: {}", e);
                        }
                    }
                } else {
                    eprintln!("Please provide a URL for fetching test.");
                }
            }
            "dump_infonode" => {
                if args.len() == 3 {
                    let raw_url = &args[2];
                    println!("Dumping InfoNode for URL: {}", raw_url);

                    let info = build_layout_info(raw_url, (1440.0, 600.0))?.info;

                    println!("\nInfoNode:\n{:#?}", info);
                } else {
                    eprintln!("Please provide a URL for dump_infonode test.");
                }
            }
            "dump_domnode" => {
                if args.len() == 3 {
                    let raw_url = &args[2];
                    println!("Dumping DOM node for URL: {}", raw_url);

                    let parsed_url: url::Url = raw_url.parse()?;
                    let net = NetworkCore::new().expect("Failed to create NetworkCore instansce");
                    let loader = Rc::new(BrowserResourceLoader::with_network(net));
                    let resp = loader
                        .fetch_blocking(parsed_url.clone())
                        .expect("Failed to fetch URL");
                    let html = String::from_utf8_lossy(&resp.body).to_string();

                    let mut parser = HtmlParser::new(&html);
                    let dom = Rc::new(parser.parse());

                    // Run the document's scripts in browser order, including
                    // module scripts and dynamic imports.
                    let mut js_runtime = JsRuntime::new(Rc::clone(&dom));
                    js_runtime.set_document_url(parsed_url.as_str());
                    let runner = DocumentScriptRunner::new(
                        dom.collect_scripts(),
                        parsed_url.to_string(),
                        Box::new(NetworkScriptFetcher {
                            loader: Rc::clone(&loader),
                        }),
                    );
                    if let Err(error) = runner.run(&mut js_runtime) {
                        eprintln!("script runner failed: {error}");
                    }
                    // Pump fetches, timers/rAF and microtasks so SvelteKit's
                    // async boot can replace the shell before the tree is
                    // dumped.
                    pump_fetches(&mut js_runtime, &loader);
                    for _ in 0..50 {
                        let ran_timers = js_runtime.run_due_timers();
                        pump_fetches(&mut js_runtime, &loader);
                        js_runtime.settle();
                        if !ran_timers {
                            // Give 16ms animation-frame timers a chance to
                            // become due.
                            std::thread::sleep(std::time::Duration::from_millis(16));
                        }
                    }
                    js_runtime.dispatch_window_load();
                    for _ in 0..50 {
                        let ran_timers = js_runtime.run_due_timers();
                        pump_fetches(&mut js_runtime, &loader);
                        js_runtime.settle();
                        if !ran_timers {
                            // Give 16ms animation-frame timers a chance to
                            // become due.
                            std::thread::sleep(std::time::Duration::from_millis(16));
                        }
                    }

                    println!("DOM Tree:\n{}", dom);
                } else {
                    eprintln!("Please provide a URL for dump_domnode test.");
                }
            }
            "probe_js" => {
                if args.len() >= 4 {
                    let raw_url = &args[2];
                    let script = args[3..].join(" ");
                    let parsed_url: url::Url = raw_url.parse()?;
                    let net = NetworkCore::new().expect("Failed to create NetworkCore instance");
                    let loader = Rc::new(BrowserResourceLoader::with_network(net));
                    let resp = loader
                        .fetch_blocking(parsed_url.clone())
                        .expect("Failed to fetch URL");
                    let html = String::from_utf8_lossy(&resp.body).to_string();
                    let mut parser = HtmlParser::new(&html);
                    let dom = Rc::new(parser.parse());
                    let mut js_runtime = JsRuntime::new(Rc::clone(&dom));
                    js_runtime.set_document_url(parsed_url.as_str());
                    let runner = DocumentScriptRunner::new(
                        dom.collect_scripts(),
                        parsed_url.to_string(),
                        Box::new(NetworkScriptFetcher {
                            loader: Rc::clone(&loader),
                        }),
                    );
                    if let Ok(pre) = std::env::var("ORINIUM_PRE_SCRIPT") {
                        js_runtime.eval_value(&pre);
                    }
                    if let Err(error) = runner.run(&mut js_runtime) {
                        eprintln!("script runner failed: {error}");
                    }
                    for _ in 0..60 {
                        js_runtime.run_due_timers();
                        pump_fetches(&mut js_runtime, &loader);
                        js_runtime.settle();
                        // React's MessageChannel scheduler and frame-based
                        // work need the host clock to advance between pumps.
                        std::thread::sleep(std::time::Duration::from_millis(16));
                    }
                    js_runtime.dispatch_window_load();
                    let first = js_runtime.eval_value(&script);
                    for _ in 0..200 {
                        js_runtime.run_due_timers();
                        pump_fetches(&mut js_runtime, &loader);
                        js_runtime.settle();
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    let after = js_runtime.eval_value("window.__probe");
                    println!("probe first: {first}");
                    println!("probe after: {after}");
                    println!(
                        "probe body text len: {}",
                        js_runtime.eval_value("document.body.textContent.length")
                    );
                } else {
                    eprintln!("usage: probe_js URL SCRIPT");
                }
            }
            "dump_layoutnode" => {
                if args.len() == 3 || args.len() == 5 {
                    let raw_url = &args[2];
                    let (viewport_w, viewport_h) = viewport_args(&args, 1440.0, 600.0)?;
                    println!("Dumping LayoutNode for URL: {}", raw_url);

                    let mut ctx = build_layout_info(raw_url, (viewport_w, viewport_h))?;
                    LayoutEngine::layout(&mut ctx.layout, viewport_w, viewport_h);

                    println!("\nLayoutNode:\n{:#}", ctx.layout);
                } else {
                    eprintln!(
                        "Please provide a URL and optional viewport size (URL [WIDTH HEIGHT])."
                    );
                }
            }
            "dump_layout_geometry" => {
                if args.len() == 3 || args.len() == 5 {
                    let raw_url = &args[2];
                    let (viewport_w, viewport_h) = viewport_args(&args, 1440.0, 600.0)?;
                    println!("Dumping layout box geometry for URL: {}", raw_url);

                    let mut ctx = build_layout_info(raw_url, (viewport_w, viewport_h))?;
                    let passes: usize = std::env::var("ORINIUM_LAYOUT_PASSES")
                        .ok()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(3);
                    for pass in 0..passes {
                        LayoutEngine::layout(&mut ctx.layout, viewport_w, viewport_h);
                        println!("pass {pass} done");
                        if !constrain_auto_grid_track_items(&mut ctx.layout) {
                            break;
                        }
                    }
                    correct_atomic_inline_spacing_with_info(&mut ctx.layout, &ctx.info);
                    align_table_columns(&mut ctx.layout, &ctx.info);
                    dump_dom_layout_geometry(&ctx.info, &ctx.layout, &ctx.dom_labels);
                } else {
                    eprintln!(
                        "Please provide a URL and optional viewport size (URL [WIDTH HEIGHT])."
                    );
                }
            }
            "hit_test_audit" => {
                if (3..=6).contains(&args.len()) {
                    let raw_url = &args[2];
                    let (viewport_w, viewport_h) = viewport_args(&args, 1440.0, 600.0)?;
                    let grid = args.get(5).map_or(Ok(8.0), |value| value.parse::<f32>())?;
                    println!(
                        "Auditing hit testing against painting for URL: {} ({viewport_w}x{viewport_h}, {grid}px grid)",
                        raw_url
                    );
                    run_hit_test_audit(raw_url, (viewport_w, viewport_h), grid, 8)?;
                } else {
                    eprintln!(
                        "Please provide a URL and optional viewport size and grid (URL [WIDTH HEIGHT [GRID]])."
                    );
                }
            }
            "dump_draw_command" => {
                if args.len() == 3 || args.len() == 5 {
                    let raw_url = &args[2];
                    let (viewport_w, viewport_h) = viewport_args(&args, 1440.0, 600.0)?;
                    println!("Dumping draw commands for URL: {}", raw_url);

                    let mut ctx = build_layout_info(raw_url, (viewport_w, viewport_h))?;
                    LayoutEngine::layout(&mut ctx.layout, viewport_w, viewport_h);

                    let mut draw_commands = Vec::new();
                    generate_draw_commands(
                        &mut draw_commands,
                        &ctx.layout,
                        &ctx.info,
                        (viewport_w, viewport_h),
                    );

                    println!("\nGenerated {} draw commands:", draw_commands.len());
                    for (i, cmd) in draw_commands.iter().enumerate() {
                        println!("  [{:>3}] {:?}", i, cmd);
                    }
                } else {
                    eprintln!(
                        "Please provide a URL and optional viewport size (URL [WIDTH HEIGHT])."
                    );
                }
            }
            "dump_relative_draw_tree" => {
                if args.len() == 3 || args.len() == 5 {
                    let raw_url = &args[2];
                    let (viewport_w, viewport_h) = viewport_args(&args, 1440.0, 600.0)?;
                    println!("Dumping relative draw tree for URL: {}", raw_url);

                    let mut ctx = build_layout_info(raw_url, (viewport_w, viewport_h))?;
                    LayoutEngine::layout(&mut ctx.layout, viewport_w, viewport_h);

                    let mut draw_commands = Vec::new();
                    generate_draw_commands(
                        &mut draw_commands,
                        &ctx.layout,
                        &ctx.info,
                        (viewport_w, viewport_h),
                    );
                    dump_relative_draw_tree(&draw_commands)?;
                } else {
                    eprintln!(
                        "Please provide a URL and optional viewport size (URL [WIDTH HEIGHT])."
                    );
                }
            }
            "dump_absolute_draw_positions" => {
                if args.len() == 3 || args.len() == 5 {
                    let raw_url = &args[2];
                    let (viewport_w, viewport_h) = viewport_args(&args, 1440.0, 600.0)?;
                    println!("Dumping absolute draw positions for URL: {}", raw_url);

                    let mut ctx = build_layout_info(raw_url, (viewport_w, viewport_h))?;
                    LayoutEngine::layout(&mut ctx.layout, viewport_w, viewport_h);

                    let mut draw_commands = Vec::new();
                    generate_draw_commands(
                        &mut draw_commands,
                        &ctx.layout,
                        &ctx.info,
                        (viewport_w, viewport_h),
                    );
                    dump_absolute_draw_positions(&draw_commands)?;
                } else {
                    eprintln!(
                        "Please provide a URL and optional viewport size (URL [WIDTH HEIGHT])."
                    );
                }
            }
            "run_layout" => {
                if args.len() == 3 || args.len() == 5 {
                    let raw_url = &args[2];
                    let (viewport_w, viewport_h) = viewport_args(&args, 1440.0, 600.0)?;
                    println!("Running layout for URL: {}", raw_url);

                    let mut ctx = build_layout_info(raw_url, (viewport_w, viewport_h))?;
                    LayoutEngine::layout(&mut ctx.layout, viewport_w, viewport_h);

                    println!("Done!");
                } else {
                    eprintln!(
                        "Please provide a URL and optional viewport size (URL [WIDTH HEIGHT])."
                    );
                }
            }
            "webcompat" => {
                if args.len() == 3 {
                    run_webcompat(&args[2])?;
                } else {
                    eprintln!("Please provide a URL for the webcompat report.");
                }
            }
            "bench_layout_cache" => {
                if args.len() >= 3 {
                    let raw_url = &args[2];
                    let (viewport_w, viewport_h) = viewport_args(&args, 1440.0, 600.0)?;
                    bench_layout_cache(raw_url, (viewport_w, viewport_h))?;
                } else {
                    eprintln!("Please provide a URL (URL [WIDTH HEIGHT]).");
                }
            }
            "parse_js" => {
                if args.len() == 3 {
                    let target = &args[2];
                    println!("Parsing JS for: {}", target);
                    let source = if target.starts_with("http://")
                        || target.starts_with("https://")
                        || target.starts_with("data:")
                        || target.starts_with("file://")
                    {
                        let net =
                            NetworkCore::new().expect("Failed to create NetworkCore instance");
                        let loader = BrowserResourceLoader::with_network(net);
                        let resp = loader
                            .fetch_blocking(target.parse()?)
                            .expect("Failed to fetch JS");
                        String::from_utf8_lossy(&resp.body).to_string()
                    } else {
                        std::fs::read_to_string(target)?
                    };
                    println!(
                        "Source (first 120 chars): {}",
                        source
                            .chars()
                            .take(120)
                            .collect::<String>()
                            .replace('\n', "\\n")
                    );
                    let parse_result = (|| -> Result<pixi_byte::parser::Program, String> {
                        let lexer = pixi_byte::Lexer::new(&source);
                        let mut parser =
                            pixi_byte::Parser::new(lexer).map_err(|e| e.to_string())?;
                        parser.parse().map_err(|e| e.to_string())
                    })();
                    match parse_result {
                        Ok(program) => {
                            println!(
                                "{} ({} top-level statements)",
                                "Parse OK".green().bold(),
                                program.body.len()
                            );
                            print_js_program(&program);
                        }
                        Err(err) => {
                            eprintln!("{}: {err}", "Parse error".red().bold());
                            std::process::exit(1);
                        }
                    }
                } else {
                    eprintln!("Please provide a URL or file path for parse_js.");
                }
            }
            _ => {
                eprintln!("Unknown argument: {}", args[1]);
                let commands: Vec<&str> = get_commands().keys().copied().collect();
                if let Some(suggested) = suggest_command(&args[1], &commands) {
                    eprintln!("Did you mean: {} ?", suggested);
                }
                eprintln!("Use `help` for usage information.");
            }
        }
    } else {
        eprintln!("No arguments provided. Use `help` for usage information.");
    }
    println!();

    Ok(())
}

use orinium_browser::engine::layouter::{DomSnapshot, types::InfoNode};

/// Result of building layout for a page, keeping the DOM and JS runtime alive
/// so callers can dispatch clicks and inspect the mutated tree.
struct LayoutInfo {
    layout: LayoutNode,
    info: InfoNode,
    dom_labels: Vec<String>,
}

#[derive(Debug)]
struct DrawTreeNode {
    label: String,
    children: Vec<DrawTreeNode>,
}

fn dump_relative_draw_tree(commands: &[DrawCommand]) -> Result<()> {
    let mut index = 0;
    let tree = parse_draw_tree_level(commands, &mut index, false)?;
    if index != commands.len() {
        anyhow::bail!("unexpected trailing draw commands at index {index}");
    }

    println!("Draw tree (coordinates are relative to enclosing Transform nodes):");
    print_draw_tree(&tree, 0);
    Ok(())
}

fn dump_absolute_draw_positions(commands: &[DrawCommand]) -> Result<()> {
    let mut index = 0;
    let tree = parse_absolute_draw_level(commands, &mut index, false, AffineTransform::identity())?;
    if index != commands.len() {
        anyhow::bail!("unexpected trailing draw commands at index {index}");
    }

    println!("Draw tree (positions include the full enclosing transform stack):");
    print_draw_tree(&tree, 0);
    Ok(())
}

fn parse_absolute_draw_level(
    commands: &[DrawCommand],
    index: &mut usize,
    nested: bool,
    parent_transform: AffineTransform,
) -> Result<Vec<DrawTreeNode>> {
    let mut nodes = Vec::new();
    while let Some(command) = commands.get(*index) {
        match command {
            DrawCommand::PushTransform { transform } => {
                let local = *transform;
                let transform_index = *index;
                let absolute = parent_transform.then(&local);
                *index += 1;
                let children = parse_absolute_draw_level(commands, index, true, absolute)?;
                nodes.push(DrawTreeNode {
                    label: format!(
                        "[{transform_index}] Transform local=({:.2}, {:.2}), absolute_origin=({:.2}, {:.2})",
                        local.dx,
                        local.dy,
                        absolute.dx,
                        absolute.dy
                    ),
                    children,
                });
            }
            DrawCommand::PopTransform => {
                if !nested {
                    anyhow::bail!("unbalanced PopTransform at draw command {}", *index);
                }
                *index += 1;
                return Ok(nodes);
            }
            DrawCommand::Fill { path, .. } => {
                let command_index = *index;
                *index += 1;
                if let Some(bounds) = path.bounding_box() {
                    let absolute = transformed_rect_bounds(&parent_transform, bounds);
                    nodes.push(DrawTreeNode {
                        label: format!(
                            "[{command_index}] Fill absolute @({:.2}, {:.2}) {:.2}x{:.2}",
                            absolute.x, absolute.y, absolute.width, absolute.height
                        ),
                        children: Vec::new(),
                    });
                }
            }
            DrawCommand::DrawText { x, y, text, .. } => {
                let (absolute_x, absolute_y) = parent_transform.apply(*x, *y);
                nodes.push(DrawTreeNode {
                    label: format!(
                        "[{}] Text absolute @({absolute_x:.2}, {absolute_y:.2}): {text:?}",
                        *index
                    ),
                    children: Vec::new(),
                });
                *index += 1;
            }
            DrawCommand::DrawTextPath { path, text, .. } => {
                let command_index = *index;
                *index += 1;
                let label = path.bounding_box().map_or_else(
                    || format!("[{command_index}] TextPath: {text:?}"),
                    |bounds| {
                        format!(
                            "[{command_index}] TextPath @({:.2}, {:.2}) {:.2}x{:.2}: {text:?}",
                            bounds.x, bounds.y, bounds.width, bounds.height
                        )
                    },
                );
                nodes.push(DrawTreeNode {
                    label,
                    children: Vec::new(),
                });
            }
            DrawCommand::SystemUi { kind, rect } => {
                let absolute = transformed_rect_bounds(&parent_transform, *rect);
                nodes.push(DrawTreeNode {
                    label: format!(
                        "[{}] {kind:?} absolute @({:.2}, {:.2}) {:.2}x{:.2}",
                        *index, absolute.x, absolute.y, absolute.width, absolute.height
                    ),
                    children: Vec::new(),
                });
                *index += 1;
            }
            DrawCommand::PushClip { path, .. } => {
                let label = path.bounding_box().map_or_else(
                    || format!("[{}] PushClip (empty)", *index),
                    |bounds| {
                        let absolute = transformed_rect_bounds(&parent_transform, bounds);
                        format!(
                            "[{}] PushClip absolute @({:.2}, {:.2}) {:.2}x{:.2}",
                            *index, absolute.x, absolute.y, absolute.width, absolute.height
                        )
                    },
                );
                nodes.push(DrawTreeNode {
                    label,
                    children: Vec::new(),
                });
                *index += 1;
            }
            DrawCommand::PopClip => {
                nodes.push(DrawTreeNode {
                    label: format!("[{}] PopClip", *index),
                    children: Vec::new(),
                });
                *index += 1;
            }
        }
    }
    if nested {
        anyhow::bail!("missing PopTransform before end of draw commands");
    }
    Ok(nodes)
}

fn transformed_rect_bounds(transform: &AffineTransform, rect: DrawRect) -> DrawRect {
    let corners = [
        transform.apply(rect.x, rect.y),
        transform.apply(rect.x + rect.width, rect.y),
        transform.apply(rect.x, rect.y + rect.height),
        transform.apply(rect.x + rect.width, rect.y + rect.height),
    ];
    let min_x = corners
        .iter()
        .map(|point| point.0)
        .fold(f32::INFINITY, f32::min);
    let max_x = corners
        .iter()
        .map(|point| point.0)
        .fold(f32::NEG_INFINITY, f32::max);
    let min_y = corners
        .iter()
        .map(|point| point.1)
        .fold(f32::INFINITY, f32::min);
    let max_y = corners
        .iter()
        .map(|point| point.1)
        .fold(f32::NEG_INFINITY, f32::max);
    DrawRect {
        x: min_x,
        y: min_y,
        width: max_x - min_x,
        height: max_y - min_y,
    }
}

fn parse_draw_tree_level(
    commands: &[DrawCommand],
    index: &mut usize,
    nested: bool,
) -> Result<Vec<DrawTreeNode>> {
    let mut nodes = Vec::new();
    while let Some(command) = commands.get(*index) {
        match command {
            DrawCommand::PushTransform { transform } => {
                let transform = *transform;
                let transform_index = *index;
                *index += 1;
                let children = parse_draw_tree_level(commands, index, true)?;
                nodes.push(DrawTreeNode {
                    label: format!(
                        "[{transform_index}] Transform(m11={:.3}, m12={:.3}, m21={:.3}, m22={:.3}, dx={:.2}, dy={:.2})",
                        transform.m11,
                        transform.m12,
                        transform.m21,
                        transform.m22,
                        transform.dx,
                        transform.dy
                    ),
                    children,
                });
            }
            DrawCommand::PopTransform => {
                if !nested {
                    anyhow::bail!("unbalanced PopTransform at draw command {}", *index);
                }
                *index += 1;
                return Ok(nodes);
            }
            DrawCommand::Fill { path, .. } => {
                let command_index = *index;
                *index += 1;
                if let Some(bounds) = path.bounding_box() {
                    nodes.push(DrawTreeNode {
                        label: format!(
                            "[{command_index}] Fill @({:.2}, {:.2}) {:.2}x{:.2}",
                            bounds.x, bounds.y, bounds.width, bounds.height
                        ),
                        children: Vec::new(),
                    });
                }
            }
            DrawCommand::DrawText { x, y, text, .. } => {
                nodes.push(DrawTreeNode {
                    label: format!("[{}] Text @({x:.2}, {y:.2}): {text:?}", *index),
                    children: Vec::new(),
                });
                *index += 1;
            }
            DrawCommand::DrawTextPath { path, text, .. } => {
                let label = path.bounding_box().map_or_else(
                    || format!("[{index}] TextPath: {text:?}"),
                    |bounds| {
                        format!(
                            "[{index}] TextPath @({:.2}, {:.2}) {:.2}x{:.2}: {text:?}",
                            bounds.x, bounds.y, bounds.width, bounds.height
                        )
                    },
                );
                nodes.push(DrawTreeNode {
                    label,
                    children: Vec::new(),
                });
                *index += 1;
            }
            DrawCommand::SystemUi { kind, rect } => {
                nodes.push(DrawTreeNode {
                    label: format!(
                        "[{}] {kind:?} @({:.2}, {:.2}) {:.2}x{:.2}",
                        *index, rect.x, rect.y, rect.width, rect.height
                    ),
                    children: Vec::new(),
                });
                *index += 1;
            }
            DrawCommand::PushClip { path, .. } => {
                let label = path.bounding_box().map_or_else(
                    || format!("[{}] PushClip (empty)", *index),
                    |bounds| {
                        format!(
                            "[{}] PushClip @({:.2}, {:.2}) {:.2}x{:.2}",
                            *index, bounds.x, bounds.y, bounds.width, bounds.height
                        )
                    },
                );
                nodes.push(DrawTreeNode {
                    label,
                    children: Vec::new(),
                });
                *index += 1;
            }
            DrawCommand::PopClip => {
                nodes.push(DrawTreeNode {
                    label: format!("[{}] PopClip", *index),
                    children: Vec::new(),
                });
                *index += 1;
            }
        }
    }
    if nested {
        anyhow::bail!("missing PopTransform before end of draw commands");
    }
    Ok(nodes)
}

fn dump_dom_layout_geometry(info: &InfoNode, layout: &LayoutNode, dom_labels: &[String]) {
    println!("DOM-aligned layout tree (local and accumulated border-box origins):");
    dump_dom_layout_node(info, layout, dom_labels, 0, (0.0, 0.0));
}

fn dump_dom_layout_node(
    info: &InfoNode,
    layout: &LayoutNode,
    dom_labels: &[String],
    depth: usize,
    parent_content_origin: (f32, f32),
) {
    let indent = "|   ".repeat(depth);
    let connector = if depth == 0 { "" } else { "|-- " };
    println!("{indent}{connector}{}", dom_node_label(info, dom_labels));
    println!("{indent}|   display={:?}", layout.style().display);
    println!(
        "{indent}|   margin: left={:?}, top={:?}, right={:?}, bottom={:?}",
        layout.style().spacing.margin_left,
        layout.style().spacing.margin_top,
        layout.style().spacing.margin_right,
        layout.style().spacing.margin_bottom
    );
    dump_layout_box_geometry(&layout.layout_box, &indent);
    let child_parent_content_origin = layout.layout_box.iter().next().map_or(
        parent_content_origin,
        |box_model| {
            let absolute_border_x = parent_content_origin.0 + box_model.border_box.x;
            let absolute_border_y = parent_content_origin.1 + box_model.border_box.y;
            let absolute_content_origin = (
                parent_content_origin.0 + box_model.content_box.x,
                parent_content_origin.1 + box_model.content_box.y,
            );
            println!(
                "{indent}|   absolute border origin=({absolute_border_x:.2}, {absolute_border_y:.2}), content origin=({:.2}, {:.2})",
                absolute_content_origin.0, absolute_content_origin.1
            );
            absolute_content_origin
        },
    );

    if info.children.len() != layout.children.len() {
        println!(
            "{indent}|   CHILD COUNT MISMATCH: DOM={} layout={}",
            info.children.len(),
            layout.children.len()
        );
    }

    for index in 0..info.children.len().max(layout.children.len()) {
        match (info.children.get(index), layout.children.get(index)) {
            (Some(child_info), Some(LayoutChild::Node(child_layout))) => {
                dump_dom_layout_node(
                    child_info,
                    child_layout,
                    dom_labels,
                    depth + 1,
                    child_parent_content_origin,
                );
            }
            (Some(child_info), Some(LayoutChild::Custom(custom))) => {
                let child_indent = "|   ".repeat(depth + 1);
                println!(
                    "{child_indent}|-- {}",
                    dom_node_label(child_info, dom_labels)
                );
                println!("{child_indent}|   custom layout result:");
                if let Some(result) = custom.result() {
                    dump_box_model_geometry(&result.box_model, &child_indent);
                    for (span_index, span) in result.spans.iter().enumerate() {
                        println!(
                            "{child_indent}|   span[{span_index}]: line_pos=({:.2}, {:.2}), x_range={:.2}..{:.2}",
                            span.line_pos.0, span.line_pos.1, span.x_range.start, span.x_range.end
                        );
                    }
                } else {
                    println!("{child_indent}|   no layout result");
                }
            }
            (Some(child_info), Some(LayoutChild::Fragment(fragment))) => {
                let child_indent = "|   ".repeat(depth + 1);
                println!(
                    "{child_indent}|-- {}",
                    dom_node_label(child_info, dom_labels)
                );
                println!(
                    "{child_indent}|   fragment placement=({:.2}, {:.2}), line={}",
                    fragment.placement.offset.0,
                    fragment.placement.offset.1,
                    fragment.placement.line_index
                );
            }
            (Some(child_info), None) => {
                println!(
                    "{}|-- {} [MISSING LAYOUT CHILD]",
                    "|   ".repeat(depth + 1),
                    dom_node_label(child_info, dom_labels)
                );
            }
            (None, Some(_)) => {
                println!("{indent}|-- [LAYOUT CHILD {index} HAS NO DOM NODE]");
            }
            (None, None) => unreachable!(),
        }
    }
}

fn dom_node_label(info: &InfoNode, dom_labels: &[String]) -> String {
    if let Some(dom_id) = info.dom_id {
        return dom_labels
            .get(dom_id as usize)
            .cloned()
            .unwrap_or_else(|| format!("[dom:{dom_id}] <unknown>"));
    }

    match &info.kind {
        orinium_browser::engine::layouter::types::NodeKind::Text { text, .. } => {
            format!("[generated text] {:?}", text.trim())
        }
        orinium_browser::engine::layouter::types::NodeKind::LineBreak => {
            "[generated line break]".to_string()
        }
        _ => "[generated layout slot]".to_string(),
    }
}

fn dump_layout_box_geometry(layout_box: &LayoutBox, prefix: &str) {
    match layout_box {
        LayoutBox::None => println!("{prefix}|   LayoutBox::None"),
        LayoutBox::BlockBox(box_model) => dump_box_model_geometry(box_model, prefix),
        LayoutBox::InlineBox(inline) => {
            dump_box_model_geometry(&inline.box_model, prefix);
            let first_span_matches_border_origin = inline.line_spans.first().is_none_or(|span| {
                span.line_pos.0 == inline.box_model.border_box.x
                    && span.line_pos.1 == inline.box_model.border_box.y
            });
            println!(
                "{prefix}|   first_span_matches_border_origin={first_span_matches_border_origin}"
            );
            for (index, span) in inline.line_spans.iter().enumerate() {
                println!(
                    "{prefix}|   span[{index}]: line_pos=({:.2}, {:.2}), x_range={:.2}..{:.2}",
                    span.line_pos.0, span.line_pos.1, span.x_range.start, span.x_range.end
                );
            }
            for (index, box_model) in layout_box.iter().enumerate() {
                println!("{prefix}|   painted box[{index}]:");
                dump_box_model_geometry(&box_model, prefix);
            }
        }
    }
}

fn dump_box_model_geometry(box_model: &ui_layout::BoxModel, prefix: &str) {
    println!("{prefix}|   border_box: {:?}", box_model.border_box);
    println!("{prefix}|   padding_box: {:?}", box_model.padding_box);
    println!("{prefix}|   content_box: {:?}", box_model.content_box);
}

fn collect_dom_labels(
    root: &orinium_browser::engine::tree::NodeRef<
        orinium_browser::engine::html::parser::HtmlNodeType,
    >,
) -> Vec<String> {
    let (snapshot, _) = DomSnapshot::from_tree(root);
    snapshot
        .nodes()
        .iter()
        .enumerate()
        .map(|(id, node)| {
            use orinium_browser::engine::html::parser::HtmlNodeType;
            match &node.kind {
                HtmlNodeType::Element { tag_name, .. } => {
                    let mut label = format!("[dom:{id}] <{tag_name}");
                    if let Some(element_id) = node.kind.get_attr("id") {
                        label.push_str(&format!(" id=\"{element_id}\""));
                    }
                    if let Some(class) = node.kind.get_attr("class") {
                        label.push_str(&format!(" class=\"{class}\""));
                    }
                    label.push('>');
                    label
                }
                HtmlNodeType::Text(text) => {
                    format!("[dom:{id}] #text {:?}", text.trim())
                }
                HtmlNodeType::Document => format!("[dom:{id}] #document"),
                HtmlNodeType::DocumentFragment => format!("[dom:{id}] #document-fragment"),
                HtmlNodeType::ShadowRoot { .. } => format!("[dom:{id}] #shadow-root"),
                HtmlNodeType::Comment(text) => format!("[dom:{id}] <!--{text}-->"),
                HtmlNodeType::Doctype { name, .. } => {
                    format!("[dom:{id}] <!DOCTYPE {}>", name.as_deref().unwrap_or(""))
                }
                HtmlNodeType::ProcessingInstruction { target, .. } => {
                    format!("[dom:{id}] <?{target}?>")
                }
                HtmlNodeType::InvalidNode(_, description) => {
                    format!("[dom:{id}] <invalid: {description}>")
                }
            }
        })
        .collect()
}

fn print_draw_tree(nodes: &[DrawTreeNode], depth: usize) {
    for (index, node) in nodes.iter().enumerate() {
        let is_last = index + 1 == nodes.len();
        let connector = if is_last { "\\-- " } else { "|-- " };
        println!("{}{}{}", "|   ".repeat(depth), connector, node.label);
        if !node.children.is_empty() {
            print_draw_tree(&node.children, depth + 1);
        }
    }
}

fn build_layout_info(raw_url: &str, viewport: (f32, f32)) -> Result<LayoutInfo> {
    build_layout_info_inner(raw_url, viewport, 0)
}

fn build_layout_info_inner(
    raw_url: &str,
    viewport: (f32, f32),
    depth: usize,
) -> Result<LayoutInfo> {
    let parsed_url: url::Url = raw_url.parse()?;

    let net = NetworkCore::new().expect("Failed to create NetworkCore instansce");
    let loader = Rc::new(BrowserResourceLoader::with_network(net));
    let resp = loader
        .fetch_blocking(parsed_url.clone())
        .expect("Failed to fetch URL");
    let html = String::from_utf8_lossy(&resp.body).to_string();

    let mut parser = HtmlParser::new(&html);
    let dom = Rc::new(parser.parse());

    // Run the document's scripts in browser order so layout dumps reflect JS
    // mutations, including module scripts and dynamic imports.
    let mut js_runtime = JsRuntime::new(Rc::clone(&dom));
    js_runtime.set_document_url(parsed_url.as_str());
    js_runtime.set_viewport(viewport.0, viewport.1);
    js_runtime.set_module_fetcher(Box::new(NetworkScriptFetcher {
        loader: Rc::clone(&loader),
    }));
    let runner = DocumentScriptRunner::new(
        dom.collect_scripts(),
        parsed_url.to_string(),
        Box::new(NetworkScriptFetcher {
            loader: Rc::clone(&loader),
        }),
    );
    if let Err(error) = runner.run(&mut js_runtime) {
        eprintln!("script runner failed: {error}");
    }
    // Pump the JS event loop so async-bootstrapped SPAs (setTimeout /
    // Promise / requestAnimationFrame based) mutate the DOM before layout.
    // Mirrors what the live webview does over multiple frames, but in a
    // bounded one-shot pass for the dump path.
    pump_fetches(&mut js_runtime, &loader);
    for _ in 0..50 {
        let ran_timers = js_runtime.run_due_timers();
        pump_fetches(&mut js_runtime, &loader);
        js_runtime.settle();
        if !ran_timers {
            // Give 16ms animation-frame timers a chance to become due.
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
    }
    js_runtime.dispatch_window_load();
    for _ in 0..50 {
        let ran_timers = js_runtime.run_due_timers();
        pump_fetches(&mut js_runtime, &loader);
        js_runtime.settle();
        if !ran_timers {
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
    }
    // Script-initiated top-level navigations (anti-bot challenge pages):
    // re-fetch the target URL and build the layout for the real page.
    if let Some(navigation) = js_runtime.take_navigation_requests().first().cloned()
        && depth < 4
    {
        let target = url::Url::parse(&navigation)
            .or_else(|_| parsed_url.join(&navigation))
            .expect("navigation URL");
        println!("Following script navigation to {target}");
        return build_layout_info_inner(target.as_str(), viewport, depth + 1);
    }

    let base_url = dom
        .find_all(|n| n.tag_name() == Some("base"))
        .iter()
        .filter_map(|node_ref| {
            let html_node = &node_ref.borrow().value;
            let href = html_node.get_attr("href")?;
            parsed_url.join(href).ok()
        })
        .next()
        .unwrap_or_else(|| parsed_url.clone());

    let style_links: Vec<url::Url> = dom
        .find_all(|n| n.tag_name() == Some("link"))
        .iter()
        .filter_map(|node_ref| {
            let node = node_ref.borrow();
            let html_node = &node.value;
            let rel = html_node.get_attr("rel")?;
            let href = html_node.get_attr("href")?;
            if rel == "stylesheet" {
                base_url.join(href).ok()
            } else {
                None
            }
        })
        .collect();

    let inline_styles = dom.collect_text_by_tag("style");

    let mut resolved_styles = ResolvedStyles::default();

    let ua_css = include_str!("../resource/user-agent.css");
    let ua_sheet = CssParser::new(ua_css)
        .parse()
        .expect("Failed to parse UA CSS");
    append_resolved_styles(
        &mut resolved_styles,
        CssResolver::resolve_with_origin(&ua_sheet, StyleOrigin::UserAgent),
    );

    for css in &inline_styles {
        if let Ok(sheet) = CssParser::new(css).parse() {
            append_resolved_styles(&mut resolved_styles, CssResolver::resolve(&sheet));
        }
    }

    let net = NetworkCore::new().expect("Failed to create NetworkCore instansce");
    let css_loader = BrowserResourceLoader::with_network(net);
    for css_url in &style_links {
        println!("Fetching CSS: {}", css_url);
        if let Ok(css_resp) = css_loader.fetch_blocking(css_url.clone()) {
            let css = String::from_utf8_lossy(&css_resp.body).to_string();
            if let Ok(sheet) = CssParser::new(&css).parse() {
                append_resolved_styles(&mut resolved_styles, CssResolver::resolve(&sheet));
            }
        }
    }

    let measurer = PlatformTextMeasurer::new()
        .expect("Failed to initialize text measurer (no system font found)");
    let measurer = Arc::new(measurer);
    let (layout, info) = build_layout_and_info(
        &dom.root,
        &resolved_styles,
        measurer,
        default_audio_sink_factory(),
        InheritedCss {
            text_style: TextStyle::default(),
            text_flow_style: TextFlowStyle {
                font_size: 16.0,
                ..Default::default()
            },
            ..Default::default()
        },
        ElementChain::default(),
        dark_light::detect().map(Into::into).unwrap_or_else(|e| {
            log::error!("Failed to detect system color scheme, using default: {e}");
            Default::default()
        }),
        orinium_browser::engine::html::ScriptingMode::Enabled,
        viewport,
    );

    let dom_labels = collect_dom_labels(&dom.root);
    Ok(LayoutInfo {
        layout,
        info,
        dom_labels,
    })
}

/// Builds layout from a live (post-JS-mutation) DOM and stylesheet bodies
/// that were already fetched by the webcompat harness, so the layout stage
/// does not re-fetch the page or its CSS. `<style>` blocks are re-collected
/// from the live DOM so scripts that inject styles are reflected.
/// Measures the layout worker's selector match cache on a real page.
///
/// Fetches `raw_url`, builds a `DomSnapshot` and `ResolvedStyles` once, then
/// runs layout builds through a real `LayoutProcessor`. The first populates
/// the caches; the second reports the hit rate that repeat layout runs (scroll,
/// resize, animation) achieve on that page. Run with `--features profile` to
/// see the `[LayoutRun]` cache statistics.
fn bench_layout_cache(raw_url: &str, viewport: (f32, f32)) -> Result<()> {
    use orinium_browser::engine::layouter::{DomSnapshot, LayoutProcessor, LayoutTask};

    let parsed_url: url::Url = raw_url.parse()?;
    let net = NetworkCore::new()?;
    let loader = BrowserResourceLoader::with_network(net);
    let resp = loader
        .fetch_blocking(parsed_url.clone())
        .expect("Failed to fetch URL");
    let html = String::from_utf8_lossy(&resp.body).to_string();

    let dom = HtmlParser::new(&html).parse();
    let (snapshot, _dom_refs) = DomSnapshot::from_tree(&dom.root);
    let snapshot = Arc::new(snapshot);
    let root = snapshot.roots()[0];

    let mut resolved_styles = ResolvedStyles::default();
    let ua_css = include_str!("../resource/user-agent.css");
    let ua_sheet = CssParser::new(ua_css).parse().expect("UA CSS parses");
    append_resolved_styles(
        &mut resolved_styles,
        CssResolver::resolve_with_origin(&ua_sheet, StyleOrigin::UserAgent),
    );
    for css in dom.collect_text_by_tag("style") {
        if let Ok(sheet) = CssParser::new(&css).parse() {
            append_resolved_styles(&mut resolved_styles, CssResolver::resolve(&sheet));
        }
    }

    let media_environment = MediaEnvironment::new(viewport, Default::default());
    let measurer: Arc<dyn orinium_browser::engine::bridge::text::TextMeasurer> = Arc::new(
        PlatformTextMeasurer::new().expect("Failed to initialize text measurer (no system font)"),
    );

    let processor = LayoutProcessor::new();
    let run = |dom_version: u64| -> std::time::Duration {
        let task = LayoutTask {
            snapshot: Arc::clone(&snapshot),
            root,
            resolved_styles: Arc::new(resolved_styles.clone()),
            media_environment,
            measurer: Arc::clone(&measurer),
            audio_sinks: default_audio_sink_factory(),
            system_color_scheme: Default::default(),
            scripting_mode: orinium_browser::engine::html::ScriptingMode::Enabled,
            images: Default::default(),
            audio: Default::default(),
            parent: InheritedCss {
                text_style: TextStyle::default(),
                text_flow_style: TextFlowStyle {
                    font_size: 16.0,
                    ..Default::default()
                },
                ..Default::default()
            },
            chain: ElementChain::default(),
            write_back_sender: None,
            styles_version: 1,
            dom_version,
            version: 0,
            interaction: Arc::new(
                orinium_browser::engine::layouter::types::InteractionState::default(),
            ),
            interaction_version: 0,
            existing_custom_nodes: std::collections::HashMap::new(),
            animated_overrides: std::collections::HashMap::new(),
        };
        let start = std::time::Instant::now();
        processor.send(task);
        let deadline = start + std::time::Duration::from_secs(30);
        loop {
            if processor.try_receive().is_some() {
                return start.elapsed();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "layout result did not arrive"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    };

    println!("Page nodes: {}", snapshot.nodes().len());
    println!("First build:  {:?}", run(1));
    println!(
        "Second build: {:?} (rule set + selector matches reused)",
        run(1)
    );
    println!("Third build (new DOM version): {:?}", run(2));
    Ok(())
}

fn build_layout_for_dom(
    dom: &Rc<DomTree>,
    external_css: &[String],
    viewport: (f32, f32),
) -> Result<LayoutInfo> {
    let mut resolved_styles = ResolvedStyles::default();

    let ua_css = include_str!("../resource/user-agent.css");
    let ua_sheet = CssParser::new(ua_css)
        .parse()
        .expect("Failed to parse UA CSS");
    append_resolved_styles(
        &mut resolved_styles,
        CssResolver::resolve_with_origin(&ua_sheet, StyleOrigin::UserAgent),
    );

    for css in dom.collect_text_by_tag("style") {
        if let Ok(sheet) = CssParser::new(&css).parse() {
            append_resolved_styles(&mut resolved_styles, CssResolver::resolve(&sheet));
        }
    }
    for css in external_css {
        if let Ok(sheet) = CssParser::new(css).parse() {
            append_resolved_styles(&mut resolved_styles, CssResolver::resolve(&sheet));
        }
    }

    let measurer = PlatformTextMeasurer::new()
        .expect("Failed to initialize text measurer (no system font found)");
    let measurer = Arc::new(measurer);
    let (layout, info) = build_layout_and_info(
        &dom.root,
        &resolved_styles,
        measurer,
        default_audio_sink_factory(),
        InheritedCss {
            text_style: TextStyle::default(),
            text_flow_style: TextFlowStyle {
                font_size: 16.0,
                ..Default::default()
            },
            ..Default::default()
        },
        ElementChain::default(),
        dark_light::detect().map(Into::into).unwrap_or_else(|e| {
            log::error!("Failed to detect system color scheme, using default: {e}");
            Default::default()
        }),
        orinium_browser::engine::html::ScriptingMode::Enabled,
        viewport,
    );

    let dom_labels = collect_dom_labels(&dom.root);
    Ok(LayoutInfo {
        layout,
        info,
        dom_labels,
    })
}

/// JS prologue that intercepts `console.*` and records `warn`/`error` messages
/// (including the engine's own reports) so the harness can read them back.
/// Written to avoid engine-unsupported APIs: plain loops, array literals,
/// `push`, `join`, and `typeof` checks only.
const WEBCOMPAT_COLLECTOR: &str = r#"(function () {
  var errors = [];
  var levels = ["log", "warn", "error", "info", "debug"];
  for (var l = 0; l < levels.length; l++) {
    (function (level) {
      var orig = console[level];
      console[level] = function () {
        var msg = [];
        for (var i = 0; i < arguments.length; i++) {
          var a = arguments[i];
          try {
            if (typeof a === "string") msg.push(a);
            else if (a && a.message !== undefined) msg.push(String(a.message));
            else msg.push(String(a));
          } catch (e2) { msg.push("<unprintable>"); }
        }
        var text = msg.join(" ");
        if (level === "warn" || level === "error") errors.push("[" + level + "] " + text);
        try { orig.apply(console, arguments); } catch (e3) {}
      };
    })(levels[l]);
  }
  window.__orinium_errors = errors;
  window.__orinium_flush_errors = function () { return errors.join("\n"); };
  window.onerror = function (msg, src, line, col, err) {
    errors.push("[onerror] " + String(msg || "?") + (src ? " SRC<" + String(src) + ">" : "") + (line != null ? " LINE<" + line + ">" : "") + (col != null ? " COL<" + col + ">" : ""));
    return false;
  };
  window.onunhandledrejection = function (e) {
    errors.push("[unhandledrejection] " + String(e && e.reason || e));
    return false;
  };
})();"#;

struct WebcompatSubresource {
    label: &'static str,
    url: url::Url,
    status: u16,
    content_type: String,
    bytes: usize,
    preview: String,
}

/// A classic script in document order: inline text or an external URL
/// (resolved against the page base URL), plus its parse-time scheduling
/// attributes for diagnostics.
struct WebcompatScript {
    inline_source: Option<String>,
    resolved_url: Option<url::Url>,
    execution: ClassicScriptExecution,
}

/// True when `node` is nested inside a `<template>`; template contents are
/// inert until the template is cloned, so the scripts they hold must not run.
fn is_inside_template(node: &NodeRef<HtmlNodeType>) -> bool {
    let mut current = node.borrow().parent();
    while let Some(ancestor) = current {
        let tag = ancestor
            .borrow()
            .value
            .tag_name()
            .map(|tag| tag.to_ascii_lowercase());
        if tag.as_deref() == Some("template") {
            return true;
        }
        current = ancestor.borrow().parent();
    }
    false
}

fn push_subresource(
    label: &'static str,
    url: url::Url,
    status: u16,
    content_type: String,
    bytes: usize,
    preview: String,
    out: &mut Vec<WebcompatSubresource>,
) {
    out.push(WebcompatSubresource {
        label,
        url,
        status,
        content_type,
        bytes,
        preview,
    });
}

fn record_webcompat_fetch(
    loader: &BrowserResourceLoader,
    label: &'static str,
    url: url::Url,
    out: &mut Vec<WebcompatSubresource>,
) {
    match loader.fetch_blocking(url.clone()) {
        Ok(resp) => {
            let preview = String::from_utf8_lossy(&resp.body)
                .chars()
                .take(48)
                .collect::<String>()
                .replace('\n', " ");
            push_subresource(
                label,
                url,
                resp.status.as_u16(),
                resp.headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default(),
                resp.body.len(),
                preview,
                out,
            );
        }
        Err(e) => push_subresource(label, url, 0, format!("ERROR: {e}"), 0, String::new(), out),
    }
}

/// Diagnostic harness for how well this engine can load a real-world page.
/// Fetches the HTML, parses the DOM, discovers and fetches
/// scripts/stylesheets/fonts, runs the scripts through the JS engine
/// while capturing console errors and missing Web Platform APIs, and finally
/// attempts a full layout build. Used to drive the bsky.app web-tech effort.
fn run_webcompat(raw_url: &str) -> Result<()> {
    run_webcompat_depth(raw_url, 0)
}

/// `depth` bounds how many script-initiated navigations (anti-bot challenge
/// pages) the report will follow before giving up.
fn run_webcompat_depth(raw_url: &str, depth: usize) -> Result<()> {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let parsed_url: url::Url = raw_url.parse()?;
    println!(
        "{}",
        format!("Webcompat report for {parsed_url}")
            .bold()
            .underline()
    );

    // ---- Network stage ----
    println!("\n{}", "== Network ==".bold());
    let net = NetworkCore::new().expect("Failed to create NetworkCore instansce");
    let loader = BrowserResourceLoader::with_network(net);

    let html_resp = match loader.fetch_blocking(parsed_url.clone()) {
        Ok(resp) => resp,
        Err(e) => {
            println!(
                "{}",
                format!("FATAL: could not fetch HTML: {e}").red().bold()
            );
            return Ok(());
        }
    };
    println!("  status: {}", html_resp.status.as_u16());
    println!("  status_text: {}", html_resp.status_text);
    for (key, value) in &html_resp.headers {
        println!("  header: {}: {}", key, value);
    }
    let html = String::from_utf8_lossy(&html_resp.body).to_string();
    println!("  body bytes: {}", html_resp.body.len());
    println!("  decoded chars: {}", html.chars().count());

    // ---- DOM stage ----
    println!("\n{}", "== DOM ==".bold());
    let mut parser = HtmlParser::new(&html);
    let dom = Rc::new(parser.parse());

    let mut node_count = 0usize;
    dom.traverse(&mut |_node_rc: &NodeRef<HtmlNodeType>| node_count += 1);
    let mut top_tags: Vec<String> = dom
        .root
        .borrow()
        .children()
        .iter()
        .filter_map(|child| child.borrow().value.tag_name().map(|tag| tag.to_string()))
        .collect();
    top_tags.sort();
    top_tags.dedup();
    println!("  DOM nodes: {}", node_count);
    println!("  top-level tags: {}", top_tags.join(", "));

    let base_url = dom
        .find_all(|n| n.tag_name() == Some("base"))
        .iter()
        .filter_map(|node_ref| {
            let html_node = &node_ref.borrow().value;
            let href = html_node.get_attr("href")?;
            parsed_url.join(href).ok()
        })
        .next()
        .unwrap_or_else(|| parsed_url.clone());

    // Classic scripts in document order (external + inline interleaved), so
    // `<script src="a.js"></script><script>…</script>` runs a.js before the
    // inline block — not external-first as earlier harness iterations did.
    let mut scripts: Vec<WebcompatScript> = Vec::new();
    let mut module_scripts = 0usize;
    let mut other_script_blocks = 0usize;
    for node_ref in dom.get_elements_by_tag_name("script") {
        if is_inside_template(&node_ref) {
            continue;
        }
        let (src, script_type, has_async, has_defer) = {
            let node = node_ref.borrow();
            let value = &node.value;
            (
                value.get_attr("src").map(str::to_string),
                value
                    .get_attr("type")
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase(),
                value.has_attr("async"),
                value.has_attr("defer"),
            )
        };
        if script_type == "module" {
            module_scripts += 1;
            continue;
        }
        if !script_type.is_empty()
            && script_type != "text/javascript"
            && script_type != "application/javascript"
        {
            other_script_blocks += 1;
            continue;
        }
        let execution = if has_async {
            ClassicScriptExecution::Async
        } else if has_defer {
            ClassicScriptExecution::Defer
        } else {
            ClassicScriptExecution::Default
        };
        if let Some(src) = src.filter(|src| !src.is_empty()) {
            if let Ok(url) = base_url.join(&src) {
                scripts.push(WebcompatScript {
                    inline_source: None,
                    resolved_url: Some(url),
                    execution,
                });
            }
        } else {
            scripts.push(WebcompatScript {
                inline_source: Some(DomTree::inner_text(&node_ref)),
                resolved_url: None,
                execution: ClassicScriptExecution::Default,
            });
        }
    }

    let mut style_urls: Vec<url::Url> = Vec::new();
    let mut font_urls: Vec<url::Url> = Vec::new();
    let mut preload_script_urls: Vec<url::Url> = Vec::new();
    for node_ref in dom.find_all(|n| n.tag_name() == Some("link")) {
        let html_node = &node_ref.borrow().value;
        let rel = html_node.get_attr("rel").unwrap_or("");
        let as_kind = html_node.get_attr("as").unwrap_or("");
        let Some(href) = html_node.get_attr("href") else {
            continue;
        };
        let Ok(url) = base_url.join(href) else {
            continue;
        };
        match rel {
            "stylesheet" => style_urls.push(url),
            "preload" => match as_kind {
                "font" => font_urls.push(url),
                "script" => preload_script_urls.push(url),
                "style" => style_urls.push(url),
                _ => {}
            },
            _ => {}
        }
    }
    // Preload hints may reference scripts that are not otherwise in the DOM;
    // append them (deduped, in hint order) so they are still exercised.
    for url in preload_script_urls {
        if !scripts
            .iter()
            .any(|script| script.resolved_url.as_ref() == Some(&url))
        {
            scripts.push(WebcompatScript {
                inline_source: None,
                resolved_url: Some(url),
                execution: ClassicScriptExecution::Default,
            });
        }
    }

    // ---- Subresource stage ----
    println!("\n{}", "== Subresources ==".bold());
    const SUBRESOURCE_CAP: usize = 48;

    let script_urls: Vec<url::Url> = scripts
        .iter()
        .filter_map(|script| script.resolved_url.clone())
        .collect();
    let tested_scripts = script_urls.len().min(SUBRESOURCE_CAP);
    let tested_styles = style_urls.len().min(SUBRESOURCE_CAP);
    let tested_fonts = font_urls.len().min(SUBRESOURCE_CAP);
    println!(
        "  stylesheets: {} discovered, {} tested",
        style_urls.len(),
        tested_styles
    );
    println!(
        "  classic scripts: {} discovered ({} external, {} inline), {} external tested",
        scripts.len(),
        script_urls.len(),
        scripts.len() - script_urls.len(),
        tested_scripts
    );
    println!(
        "  preloaded fonts: {} discovered, {} tested",
        font_urls.len(),
        tested_fonts
    );
    println!("  module scripts: {module_scripts} (not executed here)");
    if other_script_blocks > 0 {
        println!("  other script blocks: {other_script_blocks} (data / non-JS type)");
    }
    let defer_count = scripts
        .iter()
        .filter(|script| script.execution == ClassicScriptExecution::Defer)
        .count();
    let async_count = scripts
        .iter()
        .filter(|script| script.execution == ClassicScriptExecution::Async)
        .count();
    if defer_count + async_count > 0 {
        println!(
            "  scheduling: defer: {defer_count}, async: {async_count} (executed in document order)"
        );
    }

    // Fetch each discovered subresource exactly once; the JavaScript and
    // layout stages reuse these bodies instead of hammering the network.
    let mut script_bodies: HashMap<url::Url, Result<String, String>> = HashMap::new();
    let mut css_bodies: Vec<String> = Vec::new();
    let mut subresources: Vec<WebcompatSubresource> = Vec::new();
    for url in script_urls.iter().take(SUBRESOURCE_CAP).cloned() {
        match loader.fetch_blocking(url.clone()) {
            Ok(resp) => {
                let preview = String::from_utf8_lossy(&resp.body)
                    .chars()
                    .take(48)
                    .collect::<String>()
                    .replace('\n', " ");
                push_subresource(
                    "script",
                    url.clone(),
                    resp.status.as_u16(),
                    resp.headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default(),
                    resp.body.len(),
                    preview,
                    &mut subresources,
                );
                let body = String::from_utf8_lossy(&resp.body).to_string();
                script_bodies.insert(url, Ok(body));
            }
            Err(e) => {
                push_subresource(
                    "script",
                    url.clone(),
                    0,
                    format!("ERROR: {e}"),
                    0,
                    String::new(),
                    &mut subresources,
                );
                script_bodies.insert(url, Err(e.to_string()));
            }
        }
    }
    for url in style_urls.iter().take(SUBRESOURCE_CAP).cloned() {
        match loader.fetch_blocking(url.clone()) {
            Ok(resp) => {
                let preview = String::from_utf8_lossy(&resp.body)
                    .chars()
                    .take(48)
                    .collect::<String>()
                    .replace('\n', " ");
                push_subresource(
                    "css",
                    url.clone(),
                    resp.status.as_u16(),
                    resp.headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default(),
                    resp.body.len(),
                    preview,
                    &mut subresources,
                );
                css_bodies.push(String::from_utf8_lossy(&resp.body).to_string());
            }
            Err(e) => {
                push_subresource(
                    "css",
                    url,
                    0,
                    format!("ERROR: {e}"),
                    0,
                    String::new(),
                    &mut subresources,
                );
            }
        }
    }
    for url in font_urls.iter().take(SUBRESOURCE_CAP).cloned() {
        record_webcompat_fetch(&loader, "font", url, &mut subresources);
    }
    let mut failed = 0;
    for s in &subresources {
        if s.status != 200 {
            failed += 1;
        }
        let status = if s.status == 200 {
            s.status.to_string().green().to_string()
        } else {
            s.status.to_string().red().to_string()
        };
        println!(
            "  [{:>6}] {:>4} {:>15} {:>8} bytes {}",
            s.label, status, s.content_type, s.bytes, s.url
        );
        if !s.preview.is_empty() {
            println!("           \"{}\"", s.preview);
        }
    }
    println!("  subresource failures: {failed}");

    // ---- JavaScript stage ----
    println!("\n{}", "== JavaScript ==".bold());
    #[cfg(feature = "dhat-heap")]
    {
        std::thread::spawn(|| {
            let mut tick = 0u32;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(5));
                tick += 1;
                let stats = dhat::HeapStats::get();
                let rss = std::fs::read_to_string("/proc/self/status")
                    .ok()
                    .and_then(|s| {
                        s.lines()
                            .find(|l| l.starts_with("VmRSS:"))
                            .map(|l| l.trim().to_string())
                    })
                    .unwrap_or_default();
                println!(
                    "  [mem] t={}s live {} B / {} blocks, total {} B, max {} B | {rss} | opcodes={} callables={} dropped_jobs={} | {}",
                    tick * 5,
                    stats.curr_bytes,
                    stats.curr_blocks,
                    stats.total_bytes,
                    stats.max_bytes,
                    pixi_byte::executed_opcodes(),
                    pixi_byte::cached_callable_objects(),
                    pixi_byte::dropped_jobs(),
                    pixi_byte::live_census()
                );
                let attribution = pixi_byte::leak_attribution(8);
                if !attribution.is_empty() {
                    println!("  [attr]\n{attribution}");
                }
            }
        });
    }
    let mut js = JsRuntime::new(Rc::clone(&dom));
    js.set_document_url(parsed_url.as_str());
    js.run_script(WEBCOMPAT_COLLECTOR, None);
    missing_api_detector::install_missing_api_report(&mut js);

    // Classic script execution follows document order: each `<script>` (inline
    // or external) runs when its position in the source is reached, matching
    // the browser's parse-time scheduling instead of running all externals
    // before all inline blocks.
    let mut ran_scripts = 0usize;
    let mut fetch_failed_scripts = 0usize;
    let mut untested_scripts = 0usize;
    let mut script_errors = 0usize;
    for script in &scripts {
        #[cfg(feature = "dhat-heap")]
        {
            let live = dhat::HeapStats::get().curr_bytes;
            println!(
                "  [mem] before script {}: live {} B {} | {}",
                ran_scripts,
                live,
                script
                    .resolved_url
                    .as_ref()
                    .map(|url| url.as_str())
                    .unwrap_or("<inline>"),
                pixi_byte::live_census()
            );
            println!("  [host] {}", js.host_stats());
        }
        let source = match (&script.inline_source, &script.resolved_url) {
            (Some(source), _) => source.clone(),
            (None, Some(url)) => match script_bodies.get(url) {
                Some(Ok(body)) => body.clone(),
                Some(Err(_)) => {
                    fetch_failed_scripts += 1;
                    continue;
                }
                None => {
                    untested_scripts += 1;
                    continue;
                }
            },
            (None, None) => continue,
        };
        ran_scripts += 1;
        match js.try_run_script(&source, script.resolved_url.as_ref().map(|u| u.as_str())) {
            Err(err) => {
                script_errors += 1;
                let snippet: String = err.chars().take(200).collect();
                let label = script
                    .resolved_url
                    .as_ref()
                    .map(|url| url.as_str())
                    .unwrap_or("<inline>");
                println!("  [script error] {label}: {snippet}");
            }
            Ok(()) => {
                let flush = js.eval_value("__orinium_flush_errors");
                let flush_str = flush.to_console_string();
                if !flush_str.is_empty() {
                    for line in flush_str.lines() {
                        println!("  [console error] {line}");
                    }
                }
            }
        }
    }
    #[cfg(feature = "dhat-heap")]
    println!(
        "  [mem] after scripts: live {} B | {}",
        dhat::HeapStats::get().curr_bytes,
        pixi_byte::live_census()
    );
    js.dispatch_dom_content_loaded();
    js.dispatch_window_load();
    for _iteration in 0..60 {
        js.run_due_timers();
        js.drain_microtasks();
        #[cfg(feature = "dhat-heap")]
        if _iteration % 10 == 9 {
            println!(
                "  [mem] settle1 {}/60: live {} B | {}",
                _iteration + 1,
                dhat::HeapStats::get().curr_bytes,
                js.host_stats()
            );
        }
    }
    // Give React-style async work (scheduler / rAF / microtask chains) more
    // chances to settle, then re-check whether a framework mounted into the
    // initial DOM during the extra loop.
    let mounted_before = js
        .eval_value(
            r#"(function () {
                try {
                    var r = document.getElementById('root');
                    return r ? String(r.children.length) : 'no-root';
                } catch (e) { return 'ERR:' + e; }
            })()"#,
        )
        .to_console_string();
    for _iteration in 0..200 {
        js.run_due_timers();
        js.drain_microtasks();
        #[cfg(feature = "dhat-heap")]
        if _iteration % 20 == 19 {
            println!(
                "  [mem] settle2 {}/200: live {} B | {}",
                _iteration + 1,
                dhat::HeapStats::get().curr_bytes,
                js.host_stats()
            );
        }
    }
    let mounted_after = js
        .eval_value(
            r#"(function () {
                try {
                    var r = document.getElementById('root');
                    return r ? String(r.children.length) : 'no-root';
                } catch (e) { return 'ERR:' + e; }
            })()"#,
        )
        .to_console_string();
    if mounted_before != mounted_after {
        println!("  root children grew after settling: {mounted_before} -> {mounted_after}");
    }
    let navigations = js.take_navigation_requests();
    println!(
        "  scripts ran: {} ({} failed to fetch, {} untested, {} script errors)",
        ran_scripts, fetch_failed_scripts, untested_scripts, script_errors
    );
    if navigations.is_empty() {
        println!("  no script-initiated navigation");
    } else {
        println!("  script-initiated navigations: {}", navigations.join(", "));
    }

    // Script-initiated top-level navigations (anti-bot challenge pages):
    // re-fetch the target URL once and report on the real page.
    if let Some(navigation) = navigations.first().cloned()
        && depth < 4
    {
        let target = url::Url::parse(&navigation)
            .or_else(|_| parsed_url.join(&navigation))
            .expect("navigation URL");
        println!("Following script navigation to {target}");
        return run_webcompat_depth(target.as_str(), depth + 1);
    }

    // ---- CSS usage census (post-script live DOM) ----
    println!("\n{}", "== CSS census (post-script DOM) ==".bold());
    let css_census = js
        .eval_value(
            r#"
(function () {
    var out = {};
    out.nodes = document.querySelectorAll('*').length;
    out.bodyChildren = document.body ? document.body.children.length : 0;
    out.bodyHtml = document.body ? document.body.innerHTML.slice(0, 400) : '(no body)';
    out.rootIds = [];
    var root = document.body && document.body.firstChild;
    for (var r = 0; r < 5 && root; r++, root = root.nextSibling) {
        out.rootIds.push(String(root.id || '') + ':' + (root.className || '').toString().slice(0, 40));
    }
    var styles = {};
    var samples = [];
    var els = document.querySelectorAll('*');
    for (var i = 0; i < els.length && i < 400; i++) {
        var st = els[i].getAttribute && els[i].getAttribute('style');
        if (st) {
            var parts = st.split(';');
            for (var j = 0; j < parts.length; j++) {
                var kv = parts[j].split(':');
                if (kv.length == 2) {
                    var k = kv[0].trim();
                    styles[k] = (styles[k] || 0) + 1;
                }
            }
            if (samples.length < 6) samples.push(els[i].tagName.toLowerCase() + ':' + st.slice(0, 120));
        }
    }
    out.inlineStyles = styles;
    out.inlineSamples = samples;
    var gcs = null;
    try {
        var e = els[0] || document.body;
        var cs = getComputedStyle(e);
        gcs = {};
        gcs.display = cs.getPropertyValue('display');
        gcs.width = cs.getPropertyValue('width');
        gcs.height = cs.getPropertyValue('height');
        gcs.opacity = cs.getPropertyValue('opacity');
        gcs.isInlineDecl = String(cs).slice(0, 40);
    } catch (err) {
        gcs = 'ERR:' + String(err);
    }
    out.computedSample = gcs;
    out.readyState = document.readyState;
    out.onLine = navigator.onLine;
    out.rootInfo = (function () {
        try {
            var r = document.getElementById('root');
            if (!r) return 'no-root';
            return 'children=' + r.children.length + ' html=' + r.innerHTML.length;
        } catch (e) { return 'ERR:' + e; }
    })();
    out.fontsStatus = (function () {
        try {
            var f = document.fonts;
            return f === undefined || f === null ? 'undefined' :
                'status=' + (f.status || '?') + ' length=' + (f.length === undefined ? '?' : f.length);
        } catch (e) { return 'ERR:' + e; }
    })();
    out.reactGlobals = Object.getOwnPropertyNames(window).filter(function (k) {
        return /react|root|hook|hydrat|contain/i.test(k);
    }).slice(0, 40).join('|');
    out.globalKeys = (function () {
        var k = Object.getOwnPropertyNames(window);
        var interesting = k.filter(function (x) {
            return /webpack|hook|scheduler|__REACT|__INTERNAL|globe|preload/i.test(x);
        });
        return "keys=" + k.length + "|" + interesting.slice(0, 40).join('|');
    })();
    out.platformApis = (function () {
        var names = ['requestAnimationFrame', 'ResizeObserver', 'IntersectionObserver',
            'MutationObserver', 'queueMicrotask', 'MessageChannel', 'matchMedia',
            'getComputedStyle', 'FontFace', 'fetch', 'XMLHttpRequest'];
        var out = [];
        for (var i = 0; i < names.length; i++) {
            try { out.push(names[i] + ':' + typeof window[names[i]]); }
            catch (e) { out.push(names[i] + ':ERR'); }
        }
        return out.join(',');
    })();
    try {
        var mm = matchMedia('(max-width: 600px)');
        out.matchMedia = { matches: mm.matches, media: mm.media };
    } catch (err) {
        out.matchMedia = 'ERR:' + String(err);
    }
    return JSON.stringify(out);
})()
"#,
        )
        .to_console_string();
    println!("  {css_census}");

    let console_report = js
        .eval_value(
            "window.__orinium_flush_errors ? window.__orinium_flush_errors() : '(collector not installed)'",
        )
        .to_console_string();

    let mut missing: Vec<String> = Vec::new();
    for line in console_report.lines() {
        if let Some(names) = line.strip_prefix("[warn] [missing-api] ") {
            missing.extend(names.split(',').map(|s| s.trim().to_string()));
        }
    }
    missing.sort();
    missing.dedup();

    println!("\n{}", "== Captured console ==".bold());
    if console_report.trim().is_empty() {
        println!("  (no console.warn/error captured)");
    } else {
        for line in console_report.lines().take(80) {
            println!("  {line}");
        }
    }

    println!(
        "\n{}",
        format!("== Missing Web Platform APIs ({}) ==", missing.len()).bold()
    );
    for name in &missing {
        println!("  - {name}");
    }

    // ---- Layout smoke test ----
    println!("\n{}", "== Layout ==".bold());
    // Layout builds from the same live DOM (post-JS mutations) and the
    // already-fetched stylesheet bodies — nothing is re-fetched here.
    let layout_result = catch_unwind(AssertUnwindSafe(|| {
        build_layout_for_dom(&dom, &css_bodies, (1440.0, 600.0))
    }));
    match layout_result {
        Ok(Ok(ctx)) => {
            let dump_len = format!("{:#?}", ctx.info).len();
            println!(
                "  layout: OK (InfoNode dump {} chars)",
                dump_len.to_string().green()
            );
        }
        Ok(Err(e)) => println!("  {} setup error: {e}", "layout:".red().bold()),
        Err(panic) => {
            let msg = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_string());
            println!("  layout: {} {msg}", "PANIC".red().bold());
        }
    }

    Ok(())
}

/// Reads the optional viewport dimensions (`WIDTH HEIGHT`) from `args`,
/// falling back to `default_w`/`default_h` when they are omitted.
fn viewport_args(args: &[String], default_w: f32, default_h: f32) -> Result<(f32, f32)> {
    if args.len() >= 5 {
        Ok((args[3].parse()?, args[4].parse()?))
    } else {
        Ok((default_w, default_h))
    }
}

use strsim::levenshtein;

fn suggest_command<'a>(input: &'a str, commands: &'a [&'a str]) -> Option<&'a str> {
    commands
        .iter()
        .min_by_key(|cmd| levenshtein(input, cmd))
        .and_then(|&cmd| {
            if levenshtein(input, cmd) <= 4 {
                // Suggest if edit distance is within 4
                Some(cmd)
            } else {
                None
            }
        })
}

fn print_js_program(program: &pixi_byte::parser::Program) {
    println!("JS AST:");
    print_js_body(&program.body, 1);
}

fn print_js_body(body: &[pixi_byte::parser::Statement], indent: usize) {
    let pad = "  ".repeat(indent);
    if body.is_empty() {
        println!("{pad}(empty)");
        return;
    }
    for stmt in body {
        print_js_stmt(stmt, indent);
    }
}

fn print_js_stmt(stmt: &pixi_byte::parser::Statement, indent: usize) {
    use pixi_byte::parser::Statement;
    let pad = "  ".repeat(indent);
    match stmt {
        Statement::Empty => println!("{pad}Empty"),
        Statement::Block(body) | Statement::DeclarationList(body) => {
            let kind = if matches!(stmt, Statement::Block(_)) {
                "Block"
            } else {
                "DeclarationList"
            };
            println!("{pad}{kind}");
            print_js_body(body, indent + 1);
        }
        Statement::Labeled { label, body } => {
            println!("{pad}Labeled {label:?}");
            print_js_stmt(body, indent + 1);
        }
        Statement::Expression(expr) => {
            println!("{pad}Expression");
            print_js_expr(expr, indent + 1);
        }
        Statement::VariableDeclaration { kind, declarations } => {
            println!("{pad}VariableDeclaration {kind:?}");
            for (name, init) in declarations {
                if let Some(init) = init {
                    println!("{pad}  {name}");
                    print_js_expr(init, indent + 2);
                } else {
                    println!("{pad}  {name}");
                }
            }
        }
        Statement::Return(expr) => {
            println!("{pad}Return");
            if let Some(expr) = expr {
                print_js_expr(expr, indent + 1);
            }
        }
        Statement::FunctionDeclaration {
            name,
            params,
            body,
            is_generator,
        } => {
            let g = if *is_generator { "*" } else { "" };
            println!("{pad}FunctionDeclaration {g}{name}({})", params.join(", "));
            print_js_body(body, indent + 1);
        }
        Statement::If {
            test,
            consequent,
            alternate,
        } => {
            println!("{pad}If");
            println!("{pad}  test:");
            print_js_expr(test, indent + 2);
            println!("{pad}  consequent:");
            print_js_body(consequent, indent + 2);
            if let Some(alt) = alternate {
                println!("{pad}  alternate:");
                print_js_body(alt, indent + 2);
            }
        }
        Statement::While { test, body } => {
            println!("{pad}While");
            println!("{pad}  test:");
            print_js_expr(test, indent + 2);
            println!("{pad}  body:");
            print_js_body(body, indent + 2);
        }
        Statement::DoWhile { body, test } => {
            println!("{pad}DoWhile");
            println!("{pad}  body:");
            print_js_body(body, indent + 2);
            println!("{pad}  test:");
            print_js_expr(test, indent + 2);
        }
        Statement::For {
            init,
            test,
            update,
            body,
        } => {
            println!("{pad}For");
            if let Some(init) = init {
                println!("{pad}  init:");
                print_js_stmt(init, indent + 2);
            }
            if let Some(test) = test {
                println!("{pad}  test:");
                print_js_expr(test, indent + 2);
            }
            if !update.is_empty() {
                println!("{pad}  update:");
                for u in update {
                    print_js_expr(u, indent + 2);
                }
            }
            println!("{pad}  body:");
            print_js_body(body, indent + 2);
        }
        Statement::ForIn {
            binding,
            kind,
            right,
            body,
        } => {
            println!("{pad}ForIn kind={kind:?} binding={binding:?}");
            println!("{pad}  right:");
            print_js_expr(right, indent + 2);
            println!("{pad}  body:");
            print_js_body(body, indent + 2);
        }
        Statement::ForOf {
            binding,
            kind,
            right,
            body,
            is_await,
        } => {
            let label = if *is_await { "ForAwaitOf" } else { "ForOf" };
            println!("{pad}{label} kind={kind:?} binding={binding:?}");
            println!("{pad}  right:");
            print_js_expr(right, indent + 2);
            println!("{pad}  body:");
            print_js_body(body, indent + 2);
        }
        Statement::PatternDeclaration {
            kind,
            binding,
            init,
        } => {
            println!("{pad}PatternDeclaration {kind:?} {binding:?}");
            print_js_expr(init, indent + 1);
        }
        Statement::Throw(expr) => {
            println!("{pad}Throw");
            print_js_expr(expr, indent + 1);
        }
        Statement::Try {
            block,
            handler,
            finalizer,
        } => {
            println!("{pad}Try");
            println!("{pad}  block:");
            print_js_body(block, indent + 2);
            if let Some((param, body)) = handler {
                println!("{pad}  catch({})", param.as_deref().unwrap_or("_"));
                print_js_body(body, indent + 2);
            }
            if let Some(fin) = finalizer {
                println!("{pad}  finally:");
                print_js_body(fin, indent + 2);
            }
        }
        Statement::Switch {
            discriminant,
            cases,
        } => {
            println!("{pad}Switch");
            println!("{pad}  discriminant:");
            print_js_expr(discriminant, indent + 2);
            for (test, body) in cases {
                if let Some(test) = test {
                    println!("{pad}  case:");
                    print_js_expr(test, indent + 2);
                } else {
                    println!("{pad}  default:");
                }
                print_js_body(body, indent + 2);
            }
        }
        Statement::With { object, body } => {
            println!("{pad}With");
            println!("{pad}  object:");
            print_js_expr(object, indent + 2);
            println!("{pad}  body:");
            print_js_stmt(body, indent + 2);
        }
        Statement::Break(label) => println!("{pad}Break {:?}", label.as_deref()),
        Statement::Continue(label) => println!("{pad}Continue {:?}", label.as_deref()),
        Statement::ImportDeclaration {
            source,
            default,
            namespace,
            named,
        } => {
            println!(
                "{pad}ImportDeclaration from {source:?} default={default:?} namespace={namespace:?} named={named:?}"
            );
        }
        Statement::ExportNamedDeclaration {
            declaration,
            specifiers,
            source,
        } => {
            println!("{pad}ExportNamedDeclaration specifiers={specifiers:?} source={source:?}");
            if let Some(decl) = declaration {
                print_js_stmt(decl, indent + 1);
            }
        }
        Statement::ExportDefaultDeclaration { declaration } => {
            println!("{pad}ExportDefaultDeclaration");
            print_js_stmt(declaration, indent + 1);
        }
        Statement::ExportAllDeclaration { source } => {
            println!("{pad}ExportAllDeclaration from {source:?}");
        }
        Statement::Debugger => println!("{pad}Debugger"),
    }
}

fn print_js_expr(expr: &pixi_byte::parser::Expression, indent: usize) {
    use pixi_byte::parser::{Expression, Literal};
    let pad = "  ".repeat(indent);
    match expr {
        Expression::Literal(Literal::Null) => println!("{pad}Literal null"),
        Expression::Literal(Literal::Undefined) => println!("{pad}Literal undefined"),
        Expression::Literal(Literal::Boolean(v)) => println!("{pad}Literal {v}"),
        Expression::Literal(Literal::Number(v)) => println!("{pad}Literal {v}"),
        Expression::Literal(Literal::BigInt(v)) => println!("{pad}Literal {v}n"),
        Expression::Literal(Literal::String(v)) => println!("{pad}Literal {v:?}"),
        Expression::Hole => println!("{pad}Hole"),
        Expression::Identifier(name) => println!("{pad}Identifier {name:?}"),
        Expression::This => println!("{pad}This"),
        Expression::Super => println!("{pad}Super"),
        Expression::MetaProperty { meta, property } => {
            println!("{pad}MetaProperty {meta:?} {property:?}");
        }
        Expression::Binary { op, left, right } => {
            println!("{pad}Binary {op:?}");
            print_js_expr(left, indent + 1);
            print_js_expr(right, indent + 1);
        }
        Expression::Unary { op, arg } => {
            println!("{pad}Unary {op:?}");
            print_js_expr(arg, indent + 1);
        }
        Expression::Assignment { left, right } => {
            println!("{pad}Assignment");
            print_js_expr(left, indent + 1);
            print_js_expr(right, indent + 1);
        }
        Expression::Update {
            arg,
            increment,
            prefix,
        } => {
            let op = if *increment { "++" } else { "--" };
            let pos = if *prefix { "prefix" } else { "postfix" };
            println!("{pad}Update {op} {pos}");
            print_js_expr(arg, indent + 1);
        }
        Expression::Conditional {
            test,
            consequent,
            alternate,
        } => {
            println!("{pad}Conditional");
            print_js_expr(test, indent + 1);
            print_js_expr(consequent, indent + 1);
            print_js_expr(alternate, indent + 1);
        }
        Expression::Sequence(exprs) => {
            println!("{pad}Sequence");
            for e in exprs {
                print_js_expr(e, indent + 1);
            }
        }
        Expression::ArrayLiteral(items) => {
            println!("{pad}ArrayLiteral");
            for e in items {
                print_js_expr(e, indent + 1);
            }
        }
        Expression::ObjectLiteral(props) => {
            println!("{pad}ObjectLiteral ({} properties)", props.len());
            for p in props {
                println!("{pad}  {p:?}");
            }
        }
        Expression::MemberAccess {
            object,
            property,
            computed,
        } => {
            println!("{pad}MemberAccess computed={computed}");
            print_js_expr(object, indent + 1);
            print_js_expr(property, indent + 1);
        }
        Expression::OptionalMemberAccess {
            object,
            property,
            computed,
        } => {
            println!("{pad}OptionalMemberAccess computed={computed}");
            print_js_expr(object, indent + 1);
            print_js_expr(property, indent + 1);
        }
        Expression::Call { callee, args } => {
            println!("{pad}Call ({} args)", args.len());
            print_js_expr(callee, indent + 1);
            for a in args {
                print_js_expr(a, indent + 1);
            }
        }
        Expression::OptionalCall { callee, args } => {
            println!("{pad}OptionalCall ({} args)", args.len());
            print_js_expr(callee, indent + 1);
            for a in args {
                print_js_expr(a, indent + 1);
            }
        }
        Expression::New { callee, args } => {
            println!("{pad}New ({} args)", args.len());
            print_js_expr(callee, indent + 1);
            for a in args {
                print_js_expr(a, indent + 1);
            }
        }
        Expression::Function {
            name,
            params,
            body,
            is_generator,
        } => {
            let g = if *is_generator { "*" } else { "" };
            println!(
                "{pad}FunctionExpression {g}{}({})",
                name.as_deref().unwrap_or("<anon>"),
                params.join(", ")
            );
            print_js_body(body, indent + 1);
        }
        Expression::ArrowFunction { params, body } => {
            println!("{pad}ArrowFunction ({})", params.join(", "));
            print_js_body(body, indent + 1);
        }
        Expression::Yield { value, delegate } => {
            println!("{pad}Yield delegate={delegate}");
            print_js_expr(value, indent + 1);
        }
        Expression::Spread(inner) => {
            println!("{pad}Spread");
            print_js_expr(inner, indent + 1);
        }
        Expression::RegExpLiteral { pattern, flags } => {
            println!("{pad}RegExpLiteral /{pattern}/{flags}");
        }
        Expression::TemplateObject { cooked, raw } => {
            println!("{pad}TemplateObject cooked={cooked:?} raw={raw:?}");
        }
        Expression::Class {
            name,
            super_class,
            constructor,
            methods,
            fields,
        } => {
            println!("{pad}Class {}", name.as_deref().unwrap_or("<anon>"));
            if let Some(sc) = super_class {
                println!("{pad}  extends:");
                print_js_expr(sc, indent + 2);
            }
            if constructor.is_some() {
                println!("{pad}  constructor: <present>");
            }
            for m in methods {
                println!(
                    "{pad}  method {:?} static={} kind={:?}",
                    m.name, m.is_static, m.kind
                );
            }
            for f in fields {
                if let Some(block) = &f.static_block {
                    println!("{pad}  static block");
                    print_js_body(block, indent + 2);
                    continue;
                }
                println!("{pad}  field {:?} static={}", f.name, f.is_static);
            }
        }
    }
}

use std::collections::HashMap;

#[rustfmt::skip]
fn get_commands<'a>() -> HashMap<&'a str, (&'a str, &'a str, &'a str)> {
    let mut map = HashMap::new();

    map.insert(
        "parse_dom",
        (
            "Fetch and parse the HTML of the given URL into a DOM tree. Optionally hide specified tag names and their attributes.",
            "URL [..]",
            "If additional arguments are provided, the second argument is a comma-separated list of tag names to hide, and the third argument is a boolean (true/false) indicating whether to hide attributes of those tags."
        ),
    );
    map.insert(
        "parse_cssom",
        (
            "Fetch and parse the CSS of the given URL into a CSSOM tree.",
            "URL",
            "",
        ),
    );
    map.insert(
        "send_request",
        (
            "Send a basic HTTP/HTTPS request (no redirect handling).",
            "URL",
            "",
        ),
    );
    map.insert(
        "fetch_url",
        (
            "Fetch a URL and display status, headers, and body.",
            "URL",
            "",
        ),
    );
    map.insert(
        "dump_infonode",
        (
            "Fetch HTML and CSS, build layout tree, and dump the InfoNode (render info) tree.",
            "URL",
            "",
        ),
    );
    map.insert(
        "dump_domnode",
        (
            "Fetch HTML, run inline scripts, and dump the DOM tree.",
            "URL",
            "",
        ),
    );
    map.insert(
        "dump_layoutnode",
        (
            "Fetch HTML and CSS, build layout tree, run layout engine, and dump the LayoutNode tree.",
            "URL [WIDTH HEIGHT]",
            "The optional WIDTH HEIGHT specify the layout viewport size; it defaults to 800x600.",
        ),
    );
    map.insert(
        "dump_layout_geometry",
        (
            "Print DOM-id-aligned box models, inline spans, margins, and per-line paint boxes.",
            "URL [WIDTH HEIGHT]",
            "Use this to compare LayoutBox base geometry and the boxes yielded to the renderer.",
        ),
    );
    map.insert(
        "hit_test_audit",
        (
            "Compare the topmost painted node with the hit-test answer on a sample of points.",
            "URL [WIDTH HEIGHT [GRID]]",
            "Samples a grid (default 8px) plus every painted box's corners, edge midpoints and centre, then reports how many points disagree between painting and hit testing, split into clip, coordinate, stacking, visible-but-not-clickable and clickable-but-not-visible.",
        ),
    );
    map.insert(
        "dump_draw_command",
        (
            "Fetch HTML and CSS, build layout tree, run layout engine, and generate draw commands.",
            "URL [WIDTH HEIGHT]",
            "The optional WIDTH HEIGHT specify the layout viewport size; it defaults to 800x600.",
        ),
    );
    map.insert(
        "dump_relative_draw_tree",
        (
            "Generate a nested draw-command tree with coordinates relative to each transform.",
            "URL [WIDTH HEIGHT]",
            "Primitive coordinates remain local; each Transform node describes the offset/matrix applied to descendants.",
        ),
    );
    map.insert(
        "dump_absolute_draw_positions",
        (
            "Generate a draw-command tree with positions after composing all enclosing transforms.",
            "URL [WIDTH HEIGHT]",
            "Use this to compare final draw-command coordinates with the DOM-aligned layout geometry.",
        ),
    );
    map.insert(
        "run_layout",
        (
            "Fetch HTML and CSS, build layout tree, and run layout engine.",
            "URL",
            ""
        ),
    );
    map.insert(
        "parse_js",
        (
            "Parse JavaScript source from a URL or local file path and print the parse result.",
            "URL_OR_PATH",
            "Fetches/reads the source, then parses it with pixi_byte (Lexer/Parser). Reports success with the top-level statement count, or prints the parse error.",
        ),
    );
    map.insert(
        "webcompat",
        (
            "Diagnostic report of how well this engine can load a real-world URL.",
            "URL",
            "Fetches the HTML, parses the DOM, discovers and fetches scripts/stylesheets/fonts, runs the scripts through the JS engine while capturing console errors and missing Web Platform APIs, and attempts a full layout build.",
        ),
    );
    map.insert(
        "bench_layout_cache",
        (
            "Measure selector match cache reuse across repeated layout runs of a page.",
            "URL [WIDTH HEIGHT]",
            "Fetches the page, builds a DomSnapshot and resolved styles once, then runs layout builds through a real LayoutProcessor. The first build populates the rule-set and selector-match caches; later builds with the same styles/DOM version report the reuse that scroll, resize and animation frames get. Combine with --features profile for [LayoutRun] cache statistics.",
        ),
    );

    map
}

// ---------------------------------------------------------------------------
// hit_test_audit: compare where things are painted with what hit testing says.
// Temporary diagnostic; remove once it has been promoted to a test.
// ---------------------------------------------------------------------------

use orinium_browser::engine::{input::hit_test, renderer_model::paint_trace};

/// Identity of an info node and its pre-order position, so the audit can talk
/// about the same node across the paint trace and the hit-test path.
#[derive(Default)]
struct AuditTree {
    range: HashMap<usize, (usize, usize)>,
    label: HashMap<usize, String>,
    parent: HashMap<usize, usize>,
    /// Nearest ancestor (including self) that carries a DOM id; used to
    /// normalise painted sub-nodes (text spans, anonymous boxes) onto the
    /// DOM element they belong to.
    element_root: HashMap<usize, usize>,
}

impl AuditTree {
    fn key(info: &InfoNode) -> usize {
        info as *const InfoNode as usize
    }

    fn build(info: &InfoNode, labels: &[String]) -> Self {
        let mut tree = Self::default();
        let mut next = 0;
        tree.collect(info, labels, &mut next, None);
        tree
    }

    fn collect(
        &mut self,
        info: &InfoNode,
        labels: &[String],
        next: &mut usize,
        parent_element_root: Option<usize>,
    ) {
        let key = Self::key(info);
        let start = *next;
        *next += 1;
        self.label.insert(key, dom_node_label(info, labels));
        let this_root = if info.dom_id.is_some() {
            key
        } else {
            parent_element_root.unwrap_or(key)
        };
        self.element_root.insert(key, this_root);
        for child in &info.children {
            self.parent.insert(Self::key(child), key);
            self.collect(child, labels, next, Some(this_root));
        }
        self.range.insert(key, (start, *next));
    }

    fn label_of(&self, key: usize) -> String {
        self.label
            .get(&key)
            .cloned()
            .unwrap_or_else(|| format!("[unknown {key:#x}]"))
    }

    /// Normalise a painted/hit node onto the DOM element it belongs to, so
    /// text spans and anonymous boxes compare against their owning element.
    fn normalize(&self, key: usize) -> usize {
        self.element_root.get(&key).copied().unwrap_or(key)
    }

    /// Ancestors of `key`, nearest first.
    fn ancestors(&self, key: usize) -> Vec<usize> {
        let mut chain = Vec::new();
        let mut current = key;
        while let Some(parent) = self.parent.get(&current).copied() {
            chain.push(parent);
            current = parent;
        }
        chain
    }

    /// Whether `ancestor` is `node` or contains it.
    fn covers(&self, ancestor: usize, node: usize) -> bool {
        match (self.range.get(&ancestor), self.range.get(&node)) {
            (Some(&(a_start, a_end)), Some(&(n_start, n_end))) => {
                a_start <= n_start && n_end <= a_end
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuditClass {
    Blank,
    Match,
    /// Painted node and hit node are in one another's subtree (a wrapper, or text
    /// inside its element); nothing to fix.
    Related,
    /// Same DOM element painted and hit, but a different sub-node (text span,
    /// anonymous box, …) was the frontmost paint target. Not a real mismatch.
    SameElement,
    /// Hit testing reaches a node that paint clips away: "invisible but clickable".
    Clip,
    /// Hit testing returns a node whose own box does not contain the point:
    /// coordinates, scroll or transform are applied differently.
    Coord,
    /// Both boxes contain the point but they are unrelated: paint order and hit
    /// order disagree.
    Stacking,
    /// Hit testing returns a node that paints nothing anywhere (and no ancestor
    /// paints at the point either): "invisible but clickable".
    HitWithoutInk,
    /// Something visible at the point, but hit testing returns nothing.
    PaintedWithoutHit,
}

impl AuditClass {
    const ALL: [AuditClass; 9] = [
        AuditClass::Match,
        AuditClass::Related,
        AuditClass::SameElement,
        AuditClass::Clip,
        AuditClass::Coord,
        AuditClass::Stacking,
        AuditClass::HitWithoutInk,
        AuditClass::PaintedWithoutHit,
        AuditClass::Blank,
    ];

    fn name(self) -> &'static str {
        match self {
            AuditClass::Blank => "blank",
            AuditClass::Match => "match",
            AuditClass::Related => "related",
            AuditClass::SameElement => "same-element",
            AuditClass::Clip => "clip",
            AuditClass::Coord => "coord",
            AuditClass::Stacking => "stacking",
            AuditClass::HitWithoutInk => "hit-without-ink",
            AuditClass::PaintedWithoutHit => "painted-without-hit",
        }
    }

    /// The two counts the report separates: visible pixels that cannot be
    /// clicked, and clickable regions that show nothing.
    fn is_visible_not_clickable(self) -> bool {
        matches!(
            self,
            AuditClass::PaintedWithoutHit | AuditClass::Stacking | AuditClass::Coord
        )
    }

    fn is_clickable_not_visible(self) -> bool {
        matches!(self, AuditClass::Clip | AuditClass::HitWithoutInk)
    }
}

/// Whether the element paints a background (the canvas background propagates
/// `html`→`body`, so it can cover the whole viewport).
fn has_background(info: &InfoNode) -> bool {
    matches!(
        &info.kind,
        orinium_browser::engine::layouter::types::NodeKind::Container { style, .. }
            if style.background.color.is_some_and(|color| color.3 > 0)
                || style.background.layers.iter().any(|layer| layer.image.is_some())
    )
}

/// The element whose background paints the canvas, if any.
fn find_canvas_owner(info: &InfoNode, labels: &[String]) -> Option<usize> {
    let html = info
        .children
        .iter()
        .find(|child| dom_node_label(child, labels).contains("<html"))?;
    if has_background(html) {
        return Some(AuditTree::key(html));
    }
    html.children
        .iter()
        .find(|child| dom_node_label(child, labels).contains("<body"))
        .filter(|body| has_background(body))
        .map(AuditTree::key)
}

fn rect_contains(rect: &DrawRect, x: f32, y: f32) -> bool {
    x >= rect.x && x <= rect.x + rect.width && y >= rect.y && y <= rect.y + rect.height
}

fn paint_event_ink_at(event: &paint_trace::PaintEvent, x: f32, y: f32) -> Option<&DrawRect> {
    if event.hidden {
        return None;
    }
    if let Some(rect) = &event.ink.box_ink
        && rect_contains(rect, x, y)
    {
        return Some(rect);
    }
    if let Some(rect) = &event.ink.content_ink
        && rect_contains(rect, x, y)
    {
        return Some(rect);
    }
    None
}

fn run_hit_test_audit(
    url: &str,
    viewport: (f32, f32),
    grid: f32,
    max_examples: usize,
) -> Result<()> {
    let mut ctx = build_layout_info(url, viewport)?;
    for _ in 0..3 {
        LayoutEngine::layout(&mut ctx.layout, viewport.0, viewport.1);
        if !constrain_auto_grid_track_items(&mut ctx.layout) {
            break;
        }
    }
    correct_atomic_inline_spacing_with_info(&mut ctx.layout, &ctx.info);

    paint_trace::enable();
    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &ctx.layout, &ctx.info, viewport);
    let events = paint_trace::take();
    println!(
        "paint trace: {} nodes, {} draw commands",
        events.len(),
        commands.len()
    );

    let tree = AuditTree::build(&ctx.info, &ctx.dom_labels);
    let canvas_owner = find_canvas_owner(&ctx.info, &ctx.dom_labels);
    let mut border_boxes: HashMap<usize, DrawRect> = HashMap::new();
    for event in &events {
        border_boxes.insert(event.node as usize, event.border_box);
    }

    // Sample points: a regular grid plus every painted box's corners, edge
    // midpoints and centre, so thin and small boxes are not missed.
    let mut points: Vec<(f32, f32)> = Vec::new();
    let mut seen: std::collections::HashSet<(i32, i32)> = std::collections::HashSet::new();
    let mut push_point = |x: f32, y: f32, points: &mut Vec<(f32, f32)>| {
        if x < 0.0 || y < 0.0 || x >= viewport.0 || y >= viewport.1 {
            return;
        }
        if seen.insert((x.round() as i32, y.round() as i32)) {
            points.push((x, y));
        }
    };
    let step = grid.max(1.0);
    let mut y = step / 2.0;
    while y < viewport.1 {
        let mut x = step / 2.0;
        while x < viewport.0 {
            push_point(x, y, &mut points);
            x += step;
        }
        y += step;
    }
    for event in &events {
        let rect = &event.border_box;
        if rect.width <= 0.0 || rect.height <= 0.0 {
            continue;
        }
        let (x0, y0) = (rect.x + 0.5, rect.y + 0.5);
        let (x1, y1) = (rect.x + rect.width - 0.5, rect.y + rect.height - 0.5);
        let cx = rect.x + rect.width / 2.0;
        let cy = rect.y + rect.height / 2.0;
        for (x, y) in [
            (cx, cy),
            (x0, y0),
            (x1, y0),
            (x0, y1),
            (x1, y1),
            (cx, y0),
            (cx, y1),
            (x0, cy),
            (x1, cy),
        ] {
            push_point(x, y, &mut points);
        }
    }

    let mut counts: HashMap<&'static str, usize> = HashMap::new();
    let mut blocker_kind: HashMap<&'static str, usize> = HashMap::new();
    let mut blocker_nodes: HashMap<usize, usize> = HashMap::new();
    let mut blocker_examples: HashMap<&'static str, Vec<String>> = HashMap::new();
    let mut related_ink: HashMap<&'static str, usize> = HashMap::new();
    let mut examples: HashMap<&'static str, Vec<String>> = HashMap::new();
    for class in AuditClass::ALL {
        counts.insert(class.name(), 0);
        examples.insert(class.name(), Vec::new());
    }

    for &(x, y) in &points {
        let hit_path = hit_test(&ctx.layout, &ctx.info, x, y);
        let hit = hit_path.first().map(|item| AuditTree::key(item.info));

        let mut painted_tight = None;
        let mut painted_loose = None;
        for event in &events {
            let key = event.node as usize;
            if paint_event_ink_at(event, x, y).is_some() {
                painted_loose = Some(key);
                let clipped = event.clip.as_ref().is_some_and(|clip| {
                    x < clip.x || y < clip.y || x > clip.x + clip.width || y > clip.y + clip.height
                });
                if !clipped {
                    painted_tight = Some(key);
                }
            }
        }

        // The canvas background paints the whole viewport below every box.
        if painted_tight.is_none() && painted_loose.is_none() {
            painted_tight = canvas_owner;
            painted_loose = canvas_owner;
        }

        let class = match (painted_tight, hit) {
            (None, None) => AuditClass::Blank,
            (None, Some(_)) => {
                // A transparent wrapper is still a legitimate hit target as long
                // as something in its hit path is painted here.
                let ancestor_inked = hit_path.iter().any(|item| {
                    let key = AuditTree::key(item.info);
                    events.iter().any(|event| {
                        event.node as usize == key && paint_event_ink_at(event, x, y).is_some()
                    })
                });
                if ancestor_inked {
                    // A transparent wrapper (or a text node's element) is
                    // clickable without painting: normal.
                    AuditClass::Related
                } else {
                    AuditClass::HitWithoutInk
                }
            }
            (Some(_), None) => AuditClass::PaintedWithoutHit,
            (Some(painted), Some(hit_key)) => {
                let painted_norm = tree.normalize(painted);
                let hit_norm = tree.normalize(hit_key);
                if painted_norm == hit_norm {
                    if painted == hit_key {
                        AuditClass::Match
                    } else {
                        AuditClass::SameElement
                    }
                } else if tree.covers(painted_norm, hit_norm) || tree.covers(hit_norm, painted_norm)
                {
                    AuditClass::Related
                } else if painted_loose == Some(hit_key) {
                    // The hit-test target is the frontmost ink owner, but paint
                    // clips it away at this point.
                    AuditClass::Clip
                } else if border_boxes
                    .get(&hit_key)
                    .is_none_or(|rect| !rect_contains(rect, x, y))
                {
                    AuditClass::Coord
                } else {
                    AuditClass::Stacking
                }
            }
        };

        *counts.entry(class.name()).or_default() += 1;

        // Why did hit testing return nothing although something is painted?
        // The hit walk requires the point to be inside every ancestor's padding
        // box, so a zero-height (or otherwise mis-sized) ancestor blocks its
        // overflowing descendants from ever being hit.
        if class == AuditClass::PaintedWithoutHit
            && let Some(painted) = painted_tight
        {
            let mut blocker = None;
            for ancestor in tree.ancestors(painted) {
                let inside = border_boxes
                    .get(&ancestor)
                    .is_some_and(|rect| rect_contains(rect, x, y));
                if !inside {
                    blocker = Some(ancestor);
                    break;
                }
            }
            let kind = match blocker {
                Some(ancestor) if tree.parent.contains_key(&ancestor) => "ancestor-box",
                Some(_) => "root-box",
                None => "no-blocker",
            };
            *blocker_kind.entry(kind).or_default() += 1;
            if let Some(blocker) = blocker {
                *blocker_nodes.entry(blocker).or_default() += 1;
            }
            let bucket = blocker_examples.entry(kind).or_default();
            if bucket.len() < max_examples {
                let _label = blocker.map_or_else(|| "-".to_string(), |key| tree.label_of(key));
                let rect = blocker.and_then(|key| border_boxes.get(&key)).map(|rect| {
                    format!(
                        "{:.0}x{:.0}@({:.0},{:.0})",
                        rect.width, rect.height, rect.x, rect.y
                    )
                });
                bucket.push(format!(
                    "({x:>7.1},{y:>6.1}) painted={} box={}",
                    tree.label_of(painted),
                    rect.unwrap_or_default()
                ));
            }
        }

        let detail = format!(
            "({x:>7.1},{y:>6.1}) hit={} painted={}",
            hit.map_or_else(|| "-".to_string(), |key| tree.label_of(key)),
            painted_tight.map_or_else(|| "-".to_string(), |key| tree.label_of(key)),
        );
        if class == AuditClass::Related {
            *related_ink.entry("related").or_default() += 1;
        }
        let bucket = examples.entry(class.name()).or_default();
        if bucket.len() < max_examples {
            bucket.push(detail);
        }
    }

    let total = points.len();
    println!("\nsampled points: {total}");
    println!("{:<22} {:>8} {:>8}  meaning", "class", "points", "share");
    for class in AuditClass::ALL {
        let count = *counts.get(class.name()).unwrap_or(&0);
        let meaning = match class {
            AuditClass::Match => "same node painted and hit",
            AuditClass::Related => "hit node is an ancestor/descendant of the painted node",
            AuditClass::SameElement => "same DOM element painted and hit, different sub-node",
            AuditClass::Clip => "hit-test target is clipped away in paint",
            AuditClass::Coord => "hit node's own box misses the point",
            AuditClass::Stacking => "unrelated boxes, order disagrees",
            AuditClass::HitWithoutInk => "clickable, nothing visible",
            AuditClass::PaintedWithoutHit => "visible, hit test returns nothing",
            AuditClass::Blank => "nothing there",
        };
        println!(
            "{:<22} {:>8} {:>7.2}%  {meaning}",
            class.name(),
            count,
            if total == 0 {
                0.0
            } else {
                100.0 * count as f64 / total as f64
            }
        );
    }

    let visible_not_clickable: usize = AuditClass::ALL
        .iter()
        .filter(|class| class.is_visible_not_clickable())
        .map(|class| counts.get(class.name()).copied().unwrap_or(0))
        .sum();
    let clickable_not_visible: usize = AuditClass::ALL
        .iter()
        .filter(|class| class.is_clickable_not_visible())
        .map(|class| counts.get(class.name()).copied().unwrap_or(0))
        .sum();
    if !blocker_kind.is_empty() {
        println!("\npainted-without-hit: the ancestor box that blocks the hit walk");
        let mut kinds: Vec<_> = blocker_kind.iter().collect();
        kinds.sort_by(|a, b| b.1.cmp(a.1));
        for (kind, count) in kinds {
            println!("  {kind:<14} {count}");
        }
        let mut nodes: Vec<_> = blocker_nodes.iter().collect();
        nodes.sort_by(|a, b| b.1.cmp(a.1));
        println!("  blocking boxes:");
        for (node, count) in nodes.iter().take(10) {
            let rect = border_boxes.get(node).map(|rect| {
                format!(
                    "{:.0}x{:.0}@({:.0},{:.0})",
                    rect.width, rect.height, rect.x, rect.y
                )
            });
            println!(
                "    {:<40} {count:>6}  {}",
                tree.label_of(**node),
                rect.unwrap_or_else(|| "-".to_string())
            );
        }
        for (kind, lines) in &blocker_examples {
            println!("  examples ({kind}):");
            for line in lines {
                println!("    {line}");
            }
        }
    }

    println!("\nvisible but not clickable: {visible_not_clickable}");
    println!("clickable but not visible: {clickable_not_visible}");

    for class in AuditClass::ALL {
        let bucket = examples.get(class.name()).cloned().unwrap_or_default();
        if bucket.is_empty()
            || matches!(
                class,
                AuditClass::Match | AuditClass::SameElement | AuditClass::Blank
            )
        {
            continue;
        }
        println!("\n{}:", class.name());
        for line in bucket {
            println!("  {line}");
        }
    }

    // Machine-readable summary for before/after comparisons.
    println!(
        "\nAUDIT_JSON {{\"points\":{total},\"match\":{},\"same_element\":{},\"related\":{},\"clip\":{},\"coord\":{},\"stacking\":{},\"hit_without_ink\":{},\"painted_without_hit\":{},\"pwh_ancestor_box\":{},\"pwh_root_box\":{},\"visible_not_clickable\":{visible_not_clickable},\"clickable_not_visible\":{clickable_not_visible}}}",
        counts.get("match").copied().unwrap_or(0),
        counts.get("same-element").copied().unwrap_or(0),
        counts.get("related").copied().unwrap_or(0),
        counts.get("clip").copied().unwrap_or(0),
        counts.get("coord").copied().unwrap_or(0),
        counts.get("stacking").copied().unwrap_or(0),
        counts.get("hit-without-ink").copied().unwrap_or(0),
        counts.get("painted-without-hit").copied().unwrap_or(0),
        blocker_kind.get("ancestor-box").copied().unwrap_or(0),
        blocker_kind.get("root-box").copied().unwrap_or(0),
    );
    Ok(())
}
