//! Headless Web Platform Tests runner. See tests/wpt/README.md.
#[path = "wpt/catalog.rs"]
mod catalog;
#[path = "wpt/page.rs"]
mod page;
#[path = "wpt/report.rs"]
mod report;
#[path = "wpt/suite.rs"]
mod suite;
#[path = "wpt/test262.rs"]
mod test262;
#[cfg(test)]
#[path = "wpt/tests.rs"]
mod tests;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

use anyhow::{Context, Result, bail, ensure};
use orinium_browser::{
    ProcessHandler,
    browser::{BrowserApp, BrowserUi, Tab},
};
use report::{Entry, Outcome, Report, Status};
use suite::Suite;

const HELP: &str = "\
cargo run --example wpt -- [all|css|html|dom|PATH] [options]

Run HTML, .window.js, Window .any.js and single-reference HTML tests in Orinium.
Default: all test URLs in the official checkout (.local/wpt/MANIFEST.json).

  --root DIR        Local WPT checkout (use tests/wpt for the bundled sample)
  --filter TEXT     Match a substring of the root-relative test path
  --limit N         Run at most N tests in sorted order
  --timeout-ms N    Hard per-page deadline in milliseconds (default: 15000, long: 65000)
  --json FILE       Write a detailed JSON report
  --artifacts DIR   Save failing reftest images under DIR/<test>/
  --list            List selected tests without executing
  --open            Open the live CSS2 index in the GUI
  -h, --help        Show this help";

struct Options {
    root: PathBuf,
    selector: String,
    filter: String,
    limit: usize,
    timeout: Option<Duration>,
    json: Option<PathBuf>,
    artifacts: Option<PathBuf>,
    list: bool,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self> {
        let mut opt = Options {
            root: Path::new(env!("CARGO_MANIFEST_DIR")).join(".local/wpt"),
            selector: String::new(),
            filter: String::new(),
            limit: usize::MAX,
            timeout: None,
            json: None,
            artifacts: None,
            list: false,
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .with_context(|| format!("missing value for {arg}"))
            };
            match arg.as_str() {
                "--root" => opt.root = value()?.into(),
                "--filter" => opt.filter.clone_from(value()?),
                "--limit" => opt.limit = value()?.parse()?,
                "--timeout-ms" => opt.timeout = Some(Duration::from_millis(value()?.parse()?)),
                "--json" => opt.json = Some(value()?.into()),
                "--artifacts" => opt.artifacts = Some(value()?.into()),
                "--list" => opt.list = true,
                _ if arg.starts_with('-') => bail!("unknown option {arg}"),
                _ if opt.selector.is_empty() => opt.selector.clone_from(arg),
                _ => bail!("unexpected selector: {arg}"),
            }
        }
        if opt.selector.is_empty() {
            opt.selector = "all".into();
        }
        ensure!(
            opt.limit > 0 && opt.timeout.is_none_or(|t| !t.is_zero()),
            "limit and timeout must be positive"
        );
        Ok(opt)
    }
}

// Drain stdout while the child runs: a large result can exceed the OS pipe capacity.
const MARKER: &str = "ORINIUM_WPT_RESULT ";

fn isolated(suite: &Suite, case: &catalog::Case, opt: &Options) -> Result<Outcome> {
    if let Some(reason) = case.unsupported() {
        return Ok(Outcome::new(
            Status::Skip,
            format!("{}: {reason}", case.kind),
        ));
    }
    let id = &case.source;
    let mut cmd = Command::new(env::current_exe()?);
    cmd.arg("--worker").arg(&suite.root).arg(id);
    cmd.env("ORINIUM_WPT_KIND", &case.kind);
    if let Some(dir) = &opt.artifacts {
        cmd.arg(dir.join(id));
    }
    // Leave a five-second margin around the harness deadline for process
    // startup, final rendering and report delivery.
    let seconds = if case.long_timeout { 65 } else { 15 };
    supervise(cmd, opt.timeout.unwrap_or(Duration::from_secs(seconds)))
}

fn supervise(mut cmd: Command, timeout: Duration) -> Result<Outcome> {
    let start = Instant::now();
    let mut child = cmd.stdout(Stdio::piped()).spawn()?;
    let pipe = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        BufReader::new(pipe)
            .lines()
            .map_while(Result::ok)
            .filter_map(|line| line.strip_prefix(MARKER).map(str::to_owned))
            .last()
    });
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            child.wait()?;
            let _ = reader.join();
            return Ok(Outcome::new(
                Status::Timeout,
                format!("deadline {} ms", timeout.as_millis()),
            ));
        }
        thread::sleep(Duration::from_millis(5));
    };
    let line = reader
        .join()
        .map_err(|_| anyhow::anyhow!("worker output thread panicked"))?;
    if !status.success() {
        return Ok(Outcome::new(
            Status::Crash,
            format!("worker exited with {status}"),
        ));
    }
    Ok(serde_json::from_str(
        &line.context("worker returned no report")?,
    )?)
}

fn run(args: &[String]) -> Result<bool> {
    if args.iter().any(|s| s == "-h" || s == "--help") || args.first().is_some_and(|s| s == "help")
    {
        println!("{HELP}");
        return Ok(true);
    }
    if args == ["--open"] {
        let mut tab = Tab::default();
        tab.navigate("https://wpt.live/css/CSS2/".parse()?);
        let mut browser = BrowserApp::new((1200, 800), "Orinium WPT Browser".into())?;
        browser.set_default_ui(BrowserUi::with_tab(tab));
        browser.run()?;
        return Ok(true);
    }
    let opt = Options::parse(args)?;
    let suite = Suite::new(&opt.root)
        .context("
            WPT checkout not found. Set up .local/wpt as described in tests/wpt/README.md, or use --root tests/wpt to run the bundled sample
        ")?;
    let tests = catalog::discover(&suite, &opt)?;
    println!("{} tests in {}", tests.len(), opt.root.display());
    let mut report = Report::default();
    for case in tests {
        let test = case.id.clone();
        if opt.list {
            println!("{test}");
            continue;
        }
        let start = Instant::now();
        let outcome = isolated(&suite, &case, &opt)
            .unwrap_or_else(|err| Outcome::new(Status::Error, format!("{err:#}")));
        let duration_ms = start.elapsed().as_millis();
        println!(
            "[{}] {test} ({duration_ms} ms, {} subtests)",
            outcome.status,
            outcome.subtests.len()
        );
        if let Some(message) = &outcome.message {
            println!("  {message}");
        }
        for t in outcome.subtests.iter().filter(|t| t.status != Status::Pass) {
            println!(
                "  [{}] {}  {}",
                t.status,
                t.name,
                t.message.as_deref().unwrap_or("")
            );
        }
        report.record(Entry {
            test,
            duration_ms,
            outcome,
        });
    }
    if opt.list {
        return Ok(true);
    }
    for (name, counts) in &report.suites {
        println!("{name}: {counts}");
    }
    println!("Pages: {}\nSubtests: {}", report.summary, report.subtests);
    if let Some(path) = opt.json {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, serde_json::to_vec_pretty(&report)?)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(report.summary.success())
}

fn main() -> ExitCode {
    if let Some(handler) = ProcessHandler::current() {
        handler.handle();
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("error")).init();
    let args: Vec<_> = env::args().skip(1).collect();
    if let [mode, root, id, rest @ ..] = args.as_slice()
        && mode == "--worker"
    {
        // A panic in any of the page's background workers is a crash, not a timeout.
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            hook(info);
            std::process::exit(101);
        }));
        let outcome = Suite::new(Path::new(root))
            .and_then(|suite| {
                let kind = env::var("ORINIUM_WPT_KIND").unwrap_or_default();
                if kind == "test262" {
                    test262::run(&suite, id)
                } else if kind == "crashtest" {
                    page::crash_check(&suite, id)
                } else {
                    page::run(&suite, id, rest.first().map(Path::new))
                }
            })
            .unwrap_or_else(|err| Outcome::new(Status::Error, format!("{err:#}")));
        println!("\n{MARKER}{}", serde_json::to_string(&outcome).unwrap());
        return ExitCode::SUCCESS;
    }
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("wpt: {e:#}");
            eprintln!("\nUse `help` or `--help` for usage information.");
            ExitCode::from(2)
        }
    }
}
