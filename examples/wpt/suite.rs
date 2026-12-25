use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use orinium_browser::browser::core::resource_loader::DataURI;
use url::Url;

const ORIGIN: &str = "http://web-platform.test:8000/";

/// Maps the test server's single origin onto a local checkout. Never fall back
/// to a network or file: fetch, including for scripts requested by the page.
pub struct Suite {
    pub root: PathBuf,
}

impl Suite {
    pub fn new(path: &Path) -> Result<Self> {
        let root = path
            .canonicalize()
            .with_context(|| format!("WPT root {}", path.display()))?;
        ensure!(root.is_dir(), "expected a directory for --root");
        Ok(Self { root })
    }

    fn resolve(&self, path: &Path) -> Result<PathBuf> {
        ensure!(
            path.components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
            "invalid WPT path: {}",
            path.display()
        );
        let file = self
            .root
            .join(path)
            .canonicalize()
            .with_context(|| format!("cannot resolve {}", path.display()))?;
        ensure!(
            file.starts_with(&self.root),
            "outside WPT root: {}",
            path.display()
        );
        Ok(file)
    }

    pub fn discover(&self, selector: &str, filter: &str, limit: usize) -> Result<Vec<String>> {
        let start = if selector == "all" {
            self.root.clone()
        } else {
            self.resolve(Path::new(selector))?
        };
        let mut paths = vec![start];
        let mut candidates = Vec::new();
        while let Some(path) = paths.pop() {
            if path.is_dir() {
                for entry in fs::read_dir(path)? {
                    let entry = entry?;
                    let ty = entry.file_type()?;
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with('.')
                        || ty.is_symlink()
                        || (ty.is_dir()
                            && matches!(
                                &*name,
                                "resources" | "support" | "reference" | "tools" | "docs"
                            ))
                    {
                        continue;
                    }
                    if ty.is_file() || ty.is_dir() {
                        paths.push(entry.path());
                    }
                }
                continue;
            }
            let id = path
                .strip_prefix(&self.root)?
                .to_str()
                .context("non-UTF8 test path")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            if id.contains(filter)
                && [".html", ".htm", ".window.js", ".any.js"]
                    .iter()
                    .any(|ext| id.ends_with(ext))
            {
                candidates.push(id);
            }
        }

        // Sort before opening pages so a small --limit doesn't read the entire checkout.
        candidates.sort_unstable();
        let mut tests = Vec::new();
        for id in candidates {
            if tests.len() == limit {
                break;
            }
            if id.ends_with(".js") {
                tests.push(id);
                continue;
            }
            // Cheap prefilter for large trees. The worker verifies actual DOM elements.
            let bytes = fs::read(self.root.join(&id))?;
            let source = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
            if source.contains("testharness.js")
                || source.split("<link").skip(1).any(|s| {
                    s.split_once('>')
                        .is_some_and(|(attrs, _)| attrs.contains("rel") && attrs.contains("match"))
                })
            {
                tests.push(id);
            }
        }
        ensure!(
            !tests.is_empty(),
            "no matching testharness or reference tests"
        );
        Ok(tests)
    }

    pub fn url(&self, id: &str) -> Result<Url> {
        self.resolve(Path::new(id))?;
        let mut url = Url::parse(ORIGIN)?;
        url.path_segments_mut()
            .unwrap()
            .pop_if_empty()
            .extend(id.split('/'));
        Ok(url)
    }

    pub fn read(&self, url: &Url) -> Result<Vec<u8>> {
        if url.scheme() == "data" {
            return DataURI::decode(url.as_str());
        }
        ensure!(
            url.origin() == Url::parse(ORIGIN)?.origin(),
            "requires another origin: {url}"
        );
        let relative = url.path().strip_prefix('/').context("missing URL path")?;
        // Decode path escapes before checking components and canonicalized symlinks.
        let path = percent_encoding::percent_decode_str(relative).decode_utf8()?;
        ensure!(!path.contains([':', '\\']), "invalid URL path {url}");
        let file = self.resolve(Path::new(path.as_ref()))?;
        ensure!(
            file.is_file() && !path.ends_with(".py") && !path.contains(".sub."),
            "expected a static file for {url}"
        );
        fs::read(file).with_context(|| format!("reading {url}"))
    }
}
