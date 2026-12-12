//! Server-rendered pages: the templates, the static files and the sample
//! content, embedded in the binary, or read from the source tree in dev mode.

use std::path::{Path, PathBuf};

use include_dir::{include_dir, Dir, DirEntry};
use minijinja::value::Value as TemplateValue;
use minijinja::{escape_formatter, path_loader, AutoEscape, Environment, Output, State, UndefinedBehavior};
use serde_json::{json, Map, Value};

use crate::error::AppError;
use crate::screens::{Screen, DESIGN_INDEX_TITLE, SCREENS};

static TEMPLATES: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/templates");
static STATIC: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/static");
/// The canvas's sample content, keyed by template path. Each value is that
/// template's variables (the lists its loops run over).
const SAMPLE: &str = include_str!("../fixtures/sample.json");

pub struct Views {
    /// `Some`: dev mode, read everything from this crate's source directory
    /// on every request, so an edit shows on reload.
    source_dir: Option<PathBuf>,
    env: Environment<'static>,
    sample: Value,
}

fn configure(env: &mut Environment<'_>) {
    // A template that names a variable nobody supplied fails, loudly, instead
    // of rendering a blank. (Auto-escaping is on for `.html` by default.)
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_formatter(html_formatter);
}

/// minijinja's own HTML escaping also turns `/` into `&#x2f;`, which is
/// harmless and makes every link in the page source unreadable. Strings in
/// HTML templates are escaped here instead (`& < > " '`); everything else
/// goes to the default formatter.
fn html_formatter(out: &mut Output, state: &State, value: &TemplateValue) -> Result<(), minijinja::Error> {
    use std::fmt::Write;
    match value.as_str() {
        Some(text) if matches!(state.auto_escape(), AutoEscape::Html) && !value.is_safe() => {
            for c in text.chars() {
                match c {
                    '&' => out.write_str("&amp;"),
                    '<' => out.write_str("&lt;"),
                    '>' => out.write_str("&gt;"),
                    '"' => out.write_str("&quot;"),
                    '\'' => out.write_str("&#x27;"),
                    c => out.write_char(c),
                }
                .map_err(|_| minijinja::Error::new(minijinja::ErrorKind::WriteFailure, "formatting failed"))?;
            }
            Ok(())
        }
        _ => escape_formatter(out, state, value),
    }
}

fn add_embedded(env: &mut Environment<'static>, dir: &'static Dir<'static>) -> anyhow::Result<()> {
    for entry in dir.entries() {
        match entry {
            DirEntry::Dir(d) => add_embedded(env, d)?,
            DirEntry::File(f) => {
                let name = f.path().to_str().ok_or_else(|| anyhow::anyhow!("template path is not UTF-8"))?;
                let source = f
                    .contents_utf8()
                    .ok_or_else(|| anyhow::anyhow!("template {name} is not UTF-8"))?;
                env.add_template(name, source)
                    .map_err(|e| anyhow::anyhow!("template {name}: {e:#}"))?;
            }
        }
    }
    Ok(())
}

impl Views {
    /// `dev`: read from the source tree (the directory this crate was built
    /// from) instead of the embedded copies.
    pub fn new(dev: bool) -> anyhow::Result<Self> {
        let mut env = Environment::new();
        configure(&mut env);
        add_embedded(&mut env, &TEMPLATES)?;
        Ok(Self {
            source_dir: dev.then(|| Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()),
            env,
            sample: serde_json::from_str(SAMPLE)?,
        })
    }

    fn render(&self, template: &str, ctx: &Value) -> Result<String, AppError> {
        match &self.source_dir {
            None => Ok(self.env.get_template(template)?.render(ctx)?),
            Some(dir) => {
                let mut env = Environment::new();
                configure(&mut env);
                env.set_loader(path_loader(dir.join("templates")));
                Ok(env.get_template(template)?.render(ctx)?)
            }
        }
    }

    fn sample_for(&self, template: &str) -> Result<Map<String, Value>, AppError> {
        let fresh;
        let sample = match &self.source_dir {
            None => &self.sample,
            Some(dir) => {
                let text = std::fs::read_to_string(dir.join("fixtures/sample.json"))
                    .map_err(|e| AppError::Internal(format!("sample data: {e}")))?;
                fresh = serde_json::from_str::<Value>(&text)
                    .map_err(|e| AppError::Internal(format!("sample data: {e}")))?;
                &fresh
            }
        };
        Ok(sample.get(template).and_then(Value::as_object).cloned().unwrap_or_default())
    }

    /// A template with the variables every page takes (`title`, `nav`,
    /// `origin`) and the page's own.
    pub fn page(
        &self,
        template: &str,
        title: &str,
        nav: Value,
        origin: &str,
        vars: Map<String, Value>,
    ) -> Result<String, AppError> {
        let mut ctx = vars;
        ctx.insert("title".into(), json!(title));
        ctx.insert("nav".into(), nav);
        ctx.insert("origin".into(), json!(origin));
        self.render(template, &Value::Object(ctx))
    }

    /// A canvas screen with its sample content, under the given nav bar.
    /// `vars` are the page's real values; they win over the sample's.
    pub fn screen(&self, screen: &Screen, nav: Value, origin: &str, vars: Map<String, Value>) -> Result<String, AppError> {
        let mut ctx = self.sample_for(screen.template)?;
        ctx.extend(vars);
        self.page(screen.template, screen.title, nav, origin, ctx)
    }

    /// The list of design-reference boards.
    pub fn design_index(&self, origin: &str) -> Result<String, AppError> {
        let boards: Vec<Value> = SCREENS
            .iter()
            .filter(|s| s.is_design())
            .map(|s| json!({ "href": s.example, "title": s.title, "canvas": s.canvas.trim_end_matches(".dc.html") }))
            .collect();
        let mut vars = Map::new();
        vars.insert("boards".into(), json!(boards));
        self.page("design/index.html", DESIGN_INDEX_TITLE, Value::Null, origin, vars)
    }

    /// A file under `static/`, with its content type.
    pub fn static_file(&self, path: &str) -> Option<(&'static str, Vec<u8>)> {
        if path.split('/').any(|part| part.is_empty() || part.starts_with('.')) {
            return None;
        }
        let bytes = match &self.source_dir {
            None => STATIC.get_file(path)?.contents().to_vec(),
            Some(dir) => std::fs::read(dir.join("static").join(path)).ok()?,
        };
        let content_type = match path.rsplit('.').next() {
            Some("css") => "text/css; charset=utf-8",
            Some("js") => "text/javascript; charset=utf-8",
            Some("svg") => "image/svg+xml",
            Some("png") => "image/png",
            Some("ico") => "image/x-icon",
            Some("woff2") => "font/woff2",
            _ => "application/octet-stream",
        };
        Some((content_type, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_escaped_and_slashes_left_alone() {
        let mut env = Environment::new();
        configure(&mut env);
        env.add_template("t.html", "<a href=\"{{ href }}\">{{ text }}</a>{{ n }}").unwrap();
        let out = env
            .get_template("t.html")
            .unwrap()
            .render(json!({ "href": "/deals/0415", "text": "<b>\"R&D\" isn't</b>", "n": 3 }))
            .unwrap();
        assert_eq!(
            out,
            "<a href=\"/deals/0415\">&lt;b&gt;&quot;R&amp;D&quot; isn&#x27;t&lt;/b&gt;</a>3"
        );
    }

    #[test]
    fn a_missing_variable_is_an_error() {
        let mut env = Environment::new();
        configure(&mut env);
        env.add_template("t.html", "{{ missing }}").unwrap();
        assert!(env.get_template("t.html").unwrap().render(json!({})).is_err());
    }
}
