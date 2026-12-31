//! In-memory renderer for the Liquid subset used by FHIR IG templates.
//! No filesystem access, plug-ins, shell commands or evaluation of generated HTML.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::LazyLock};
mod expression;
mod markdown;
use expression::text;
pub use markdown::markdown;

#[derive(Default)]
pub struct Templates {
    files: BTreeMap<String, Vec<Node>>,
}
enum Node {
    Literal(String),
    Output(String),
    Assign(String, String),
    Capture(String, Vec<Node>),
    Branch(Vec<(String, bool, Vec<Node>)>),
    Loop(String, String, usize, Vec<Node>),
    Include(String),
    Break,
}
fn command(s: &str) -> (&str, &str) {
    s.trim()
        .split_once(char::is_whitespace)
        .map_or((s.trim(), ""), |(k, v)| (k, v.trim()))
}

fn parse(input: &mut &str, depth: usize) -> Result<(Vec<Node>, String)> {
    ensure!(depth < 64, "Liquid block nesting exceeds 64");
    let mut out = Vec::new();
    while !input.is_empty() {
        let (i, output) = match (input.find("{%"), input.find("{{")) {
            (None, None) => {
                out.push(Node::Literal(input.to_string()));
                break;
            }
            (i, j) => (
                i.unwrap_or(usize::MAX).min(j.unwrap_or(usize::MAX)),
                j.unwrap_or(usize::MAX) < i.unwrap_or(usize::MAX),
            ),
        };
        let (lit, tag) = input.split_at(i);
        let lit = if tag.as_bytes().get(2) == Some(&b'-') {
            lit.trim_end()
        } else {
            lit
        };
        if !lit.is_empty() {
            out.push(Node::Literal(lit.into()));
        }
        let (body, tail) = tag[2..]
            .split_once(if output { "}}" } else { "%}" })
            .context("unterminated Liquid expression")?;
        *input = if body.ends_with('-') {
            tail.trim_start()
        } else {
            tail
        };
        let body = body.trim_matches('-').trim();
        if output {
            out.push(Node::Output(body.into()));
            continue;
        }
        let (cmd, arg) = command(body);
        let node = match cmd {
            "comment" | "raw" => {
                static END: LazyLock<Regex> =
                    LazyLock::new(|| Regex::new(r"\{%-?\s*end(raw|comment)\s*-?%\}").unwrap());
                let m = END
                    .find_iter(input)
                    .find(|m| m.as_str().contains(cmd))
                    .context("unclosed raw/comment")?;
                if cmd == "raw" {
                    out.push(Node::Literal(input[..m.start()].into()));
                }
                *input = &input[m.end()..];
                continue;
            }
            "assign" => {
                let (k, v) = arg.split_once('=').context("expected assignment")?;
                Node::Assign(k.trim().into(), v.trim().into())
            }
            "capture" => {
                let (nodes, end) = parse(input, depth + 1)?;
                ensure!(end == "endcapture", "expected endcapture");
                Node::Capture(arg.into(), nodes)
            }
            "if" | "unless" => {
                let mut cond = arg.to_string();
                let mut branches = Vec::new();
                let mut negate = cmd == "unless";
                loop {
                    let (nodes, end) = parse(input, depth + 1)?;
                    branches.push((cond, negate, nodes));
                    negate = false;
                    cond = match command(&end) {
                        ("else", _) => "true".to_string(),
                        ("elsif", expr) => expr.into(),
                        ("endif" | "endunless", _) => break,
                        _ => bail!("unexpected {end} after {body}"),
                    };
                }
                Node::Branch(branches)
            }
            "for" => {
                let (key, source) = arg.split_once(" in ").context("expected for ... in")?;
                let (source, offset) = source
                    .split_once(" offset:")
                    .map_or((source, 0), |(s, n)| (s, n.trim().parse().unwrap_or(0)));
                let (nodes, end) = parse(input, depth + 1)?;
                ensure!(end == "endfor", "expected endfor");
                Node::Loop(key.trim().into(), source.trim().into(), offset, nodes)
            }
            "break" => Node::Break,
            "include" | "include_relative" => Node::Include(arg.into()),
            "else" | "elsif" | "endif" | "endunless" | "endfor" | "endcapture" => {
                return Ok((out, body.into()));
            }
            _ => bail!("unsupported Liquid tag {body}"),
        };
        out.push(node);
    }
    Ok((out, String::new()))
}

impl Templates {
    pub fn add(&mut self, name: &str, source: &str) -> Result<()> {
        let (nodes, end) = parse(&mut source.trim_start_matches('\u{feff}'), 0)
            .with_context(|| format!("parsing {name}"))?;
        ensure!(end.is_empty(), "unexpected {end} in {name}");
        self.files.insert(name.to_string(), nodes);
        Ok(())
    }
    /// Render a page using a shared site context and page-specific opaque fragments.
    pub fn render(
        &self,
        name: &str,
        site: &Value,
        page: &Value,
        fragments: &BTreeMap<String, String>,
    ) -> Result<String> {
        let mut ctx = ContextData {
            site,
            page,
            fragments,
            env: self,
            vars: BTreeMap::new(),
            steps: 0,
        };
        let mut out = String::new();
        ctx.render_file(name, &mut out, 0)?;
        Ok(out)
    }
}

struct ContextData<'a> {
    site: &'a Value,
    page: &'a Value,
    fragments: &'a BTreeMap<String, String>,
    env: &'a Templates,
    vars: BTreeMap<String, Value>,
    steps: usize,
}
impl ContextData<'_> {
    fn render_file(&mut self, name: &str, out: &mut String, depth: usize) -> Result<()> {
        ensure!(depth < 40, "recursive Liquid include {name}");
        if let Some(raw) = self.fragments.get(name) {
            out.push_str(raw);
            return Ok(());
        }
        let nodes = self
            .env
            .files
            .get(name)
            .with_context(|| format!("missing Liquid include {name}"))?;
        self.run(nodes, out, depth + 1)
            .with_context(|| format!("in {name}"))?;
        Ok(())
    }
    fn include(&mut self, arg: &str, out: &mut String, depth: usize) -> Result<()> {
        static VAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\{(.*?)\}\}").unwrap());
        static ARG: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"([\w-]+)\s*=\s*("[^"]*"|'[^']*'|[^\s]+)"#).unwrap());
        let expanded = VAR.replace_all(arg, |c: &regex::Captures| text(&self.eval(&c[1])));
        let (name, params) = command(&expanded);
        let mut inc = json!({});
        for c in ARG.captures_iter(params) {
            inc[&c[1]] = self.eval(&c[2]);
        }
        let prev = self.vars.insert("include".into(), inc);
        self.render_file(name.trim_matches(['\'', '"']), out, depth)?;
        self.restore("include", prev);
        Ok(())
    }
    fn restore(&mut self, key: &str, prev: Option<Value>) {
        if let Some(val) = prev {
            self.vars.insert(key.into(), val);
        } else {
            self.vars.remove(key);
        }
    }
    fn run(&mut self, nodes: &[Node], out: &mut String, depth: usize) -> Result<bool> {
        for n in nodes {
            self.steps += 1;
            ensure!(
                self.steps <= 3_000_000 && out.len() < 32 * 1024 * 1024,
                "Liquid render limit exceeded"
            );
            match n {
                Node::Literal(s) => out.push_str(s),
                Node::Output(expr) => out.push_str(&text(&self.eval(expr))),
                Node::Assign(k, v) => {
                    self.vars.insert(k.clone(), self.eval(v));
                }
                Node::Capture(k, nodes) => {
                    let mut s = String::new();
                    self.run(nodes, &mut s, depth)?;
                    self.vars.insert(k.clone(), Value::String(s));
                }
                Node::Include(arg) => self.include(arg, out, depth)?,
                Node::Break => return Ok(true),
                Node::Branch(branches) => {
                    for (expr, negate, nodes) in branches {
                        if self.condition(expr) != *negate {
                            if self.run(nodes, out, depth)? {
                                return Ok(true);
                            }
                            break;
                        }
                    }
                }
                Node::Loop(key, expr, skip, items) => {
                    let values = match self.eval(expr) {
                        Value::Array(v) => v,
                        Value::Object(o) => o
                            .into_iter()
                            .map(|(k, v)| Value::Array(vec![Value::String(k), v]))
                            .collect(),
                        _ => continue,
                    };
                    let prev = self.vars.remove(key);
                    let parent = self.vars.remove("forloop");
                    let size = values.len().saturating_sub(*skip);
                    for (i, v) in values.into_iter().skip(*skip).enumerate() {
                        self.vars.insert(key.clone(), v);
                        self.vars.insert("forloop".into(),json!({"index":i+1,"index0":i,"first":i==0,"last":i+1==size,"length":size}));
                        if self.run(items, out, depth)? {
                            break;
                        }
                    }
                    self.restore(key, prev);
                    self.restore("forloop", parent);
                }
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn permissive_filter_argument() {
        let mut t = Templates::default();
        t.add("list", r#"{{ "a" | append: ","s | append: "b" }}"#)
            .unwrap();
        assert_eq!(
            t.render("list", &Value::Null, &Value::Null, &BTreeMap::new())
                .unwrap(),
            "a,b"
        );
    }
    #[test]
    fn context_includes_and_markdown() {
        let mut t = Templates::default();
        t.add(
            "card",
            "{% assign label = include.name | upcase %}{{label | escape}}",
        )
        .unwrap();
        t.add("index","{% capture md %}### Intro\n{% for pair in site.data.items %}{% unless pair[1].hide %}{% include {{page.card}} name=pair[1].title %}{% endunless %}{% endfor %}{% endcapture %}{{md | markdownify}}").unwrap();
        let out = t
            .render(
                "index",
                &json!({"data":{"items":{"r":{"title":"A & B"},"x":{"hide":true,"title":"C"}}}}),
                &json!({"card":"card"}),
                &BTreeMap::new(),
            )
            .unwrap();
        assert!(out.contains("id=\"intro\"") && out.contains("A &amp; B") && !out.contains("C"));
    }
    #[test]
    fn include_boundaries_and_opaque_html() {
        let mut t = Templates::default();
        t.add("a", "{% include a %}").unwrap();
        t.add("b", "{% include ../secret %}").unwrap();
        t.add("c", "{% include resource %}").unwrap();
        let render = |name| {
            t.render(
                name,
                &Value::Null,
                &Value::Null,
                &BTreeMap::from([("resource".into(), "{{literal}}".into())]),
            )
        };
        assert!(render("a").is_err());
        assert!(render("b").is_err());
        assert_eq!(render("c").unwrap(), "{{literal}}");
    }
}
