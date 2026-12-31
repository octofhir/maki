//! Compile in-memory FSH files with Maki against one offline release.
use crate::{
    CanonicalFacade, CanonicalOptions, FhirRelease, Package, ProfileExporter,
    canonical::CanonicalManagerConfig,
    cst::{
        FshSyntaxKind as Kind, FshSyntaxNode,
        ast::{self, AstNode, Extension, Profile},
        parse_fsh,
    },
    export::{ExtensionExporter, InvariantProcessor},
    semantic::{
        Alias, AliasTable,
        ruleset::{RuleSet, RuleSetExpander, RuleSetInsert},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::RwLock;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProfileSource {
    pub name: String,
    pub text: String,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileRequest {
    pub files: Vec<ProfileSource>,
    pub fhir_version: String,
    pub canonical: String,
}

fn line(text: &str, offset: usize) -> usize {
    1 + text.as_bytes()[..offset.min(text.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
}

/// The first error in a compilation. File indices are zero-based and lines one-based.
#[derive(Debug, thiserror::Error, Serialize)]
#[error("{message}")]
pub struct ProfileError {
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

fn error(message: impl ToString) -> ProfileError {
    ProfileError {
        message: message.to_string(),
        file: None,
        line: None,
    }
}

fn at(file: usize, line: usize, message: impl ToString) -> ProfileError {
    ProfileError {
        file: Some(file),
        line: Some(line),
        ..error(message)
    }
}

async fn session(
    temp: &Path,
    root: &Path,
    version: &str,
    parents: &BTreeSet<String>,
    world: &mut World,
) -> Result<Arc<crate::DefinitionSession>, ProfileError> {
    let release = match version {
        "4.0.1" => FhirRelease::R4,
        "5.0.0" => FhirRelease::R5,
        "6.0.0-ballot5" => FhirRelease::R6,
        _ => return Err(error(format!("Unsupported FHIR version: {version}"))),
    };
    let name = format!("hl7.fhir.{}.core", release.label().to_lowercase());
    let manifest = fs::read(root.join("package.json"))
        .map_err(|_| error(format!("Missing local FHIR package {name}#{version}")))?;
    let info: Value = serde_json::from_slice(&manifest).map_err(error)?;
    if info["name"] != name || info["version"] != version {
        return Err(error(format!("Expected FHIR package {name}#{version}")));
    }
    world.core_path = root.to_path_buf();
    let local = temp.join("core");
    fs::create_dir(&local).map_err(error)?;
    fs::write(local.join("package.json"), manifest).map_err(error)?;
    for parent in parents {
        let ty = parent
            .strip_prefix("http://hl7.org/fhir/StructureDefinition/")
            .unwrap_or(parent);
        if !ty.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            continue;
        }
        let file = format!("StructureDefinition-{ty}.json");
        if root.join(&file).is_file() {
            let data = fs::read(root.join(&file)).map_err(error)?;
            let sd: Value = serde_json::from_slice(&data).map_err(error)?;
            if sd["type"] != ty || sd["fhirVersion"].as_str().is_some_and(|v| v != version) {
                return Err(error(format!("Invalid core {file} for {version}")));
            }
            world.core.insert(ty.to_owned(), sd);
            fs::write(local.join(&file), data).map_err(error)?;
        }
    }
    let mut store = CanonicalManagerConfig::default();
    store.storage.cache_dir = temp.join("cache");
    store.storage.packages_dir = temp.join("packages");
    store.storage.fhir_cache_compat = false;
    store.storage.connection_pool_size = 2;
    let facade = CanonicalFacade::new(CanonicalOptions {
        config: Some(store),
        auto_install_core: false,
        quick_init: true,
        allow_r6: true,
        ..Default::default()
    })
    .await
    .map_err(error)?;
    facade
        .manager()
        .load_from_directory(&local, Some(&format!("{name}@{version}")))
        .await
        .map_err(error)?;
    Ok(Arc::new(facade.session([release]).await.map_err(error)?))
}

const CORE: &str = "http://hl7.org/fhir/StructureDefinition/";
#[derive(Clone)]
struct Source {
    file: usize,
    row: usize,
    text: String,
}
impl Source {
    fn err(&self, message: impl ToString) -> ProfileError {
        at(self.file, self.row, message)
    }
    fn rule(&self) -> Option<&str> {
        self.text.strip_prefix('*').map(str::trim_start)
    }
}

// Mask comments before grouping declarations. Preserve line breaks so that
// expanded rules still point to their original locations. The lexer distinguishes
// comments from URL separators and delimiters inside strings.
fn source_text(file: usize, input: &str) -> Result<String, ProfileError> {
    let (tokens, errors) = crate::cst::lex_with_trivia(input);
    if let Some(err) = errors.first() {
        return Err(at(file, line(input, err.span.start), &err.message));
    }
    let mut text = String::with_capacity(input.len());
    for token in tokens {
        match token.kind {
            Kind::CommentBlock | Kind::CommentLine => {
                if token.kind == Kind::CommentBlock && !token.text.ends_with("*/") {
                    return Err(at(
                        file,
                        line(input, token.span.start),
                        "Unclosed block comment",
                    ));
                }
                text.push(' ');
                text.extend(token.text.chars().filter(|&c| c == '\n'));
            }
            _ => text.push_str(&token.text),
        }
    }
    Ok(text)
}

fn arguments(s: &str) -> Option<(String, Vec<String>)> {
    let (name, params) = match s.split_once('(') {
        Some((name, args)) if args.strip_suffix(')')?.trim().is_empty() => (name.trim(), vec![]),
        Some((name, args)) => (
            name.trim(),
            args.strip_suffix(')')?
                .split(',')
                .map(|a| a.trim().to_owned())
                .collect(),
        ),
        None => (s, vec![]),
    };
    (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| (name.to_owned(), params))
}
fn definitions(files: &[ProfileSource]) -> Result<Vec<Vec<Source>>, ProfileError> {
    let mut blocks = vec![];
    let mut expander = RuleSetExpander::new();
    for (file, input) in files.iter().enumerate() {
        let mut groups: Vec<Vec<Source>> = vec![];
        let mut paths: Vec<String> = vec![];
        let cleaned = source_text(file, input.text.trim_start_matches('\u{feff}'))?;
        for (index, raw) in cleaned.lines().enumerate() {
            let text = raw.trim();
            if text.is_empty() {
                continue;
            }
            let mut source = Source {
                file,
                row: index + 1,
                text: text.to_owned(),
            };
            // Expand two-space FSH indentation before parsing each declaration.
            // Keep the original row for errors and reset scope at every header.
            if let Some(rule) = source.rule() {
                let indent = raw.len() - raw.trim_start().len();
                let level = indent / 2;
                if !indent.is_multiple_of(2) || level > paths.len() || raw[..indent].contains('\t')
                {
                    return Err(source.err("Use two spaces for each nested FSH rule"));
                }
                paths.truncate(level);
                let field = rule.split_whitespace().next().unwrap_or("");
                if matches!(field, "insert" | "obeys" | "") || field.starts_with('^') {
                    if level != 0 {
                        return Err(source.err("Use an explicit path for this nested rule"));
                    }
                    paths.clear();
                } else {
                    let path = if let Some(parent) = paths.last() {
                        format!("{parent}.{field}")
                    } else {
                        field.to_string()
                    };
                    if path.len() > 1024 {
                        return Err(source.err("FSH path is too long"));
                    }
                    let suffix = &rule[field.len()..];
                    if level != 0 {
                        source.text = format!("* {path}{suffix}");
                    }
                    paths.push(path);
                }
            } else {
                paths.clear();
            }
            if matches!(
                text.split_once(':').map(|p| p.0.trim()),
                Some("Alias" | "Profile" | "Extension" | "RuleSet" | "Invariant")
            ) {
                groups.push(vec![]);
            }
            let group = groups
                .last_mut()
                .ok_or_else(|| source.err("Unsupported or missing FSH declaration"))?;
            group.push(source);
        }
        for group in groups {
            let first = &group[0];
            if let Some(header) = first.text.strip_prefix("RuleSet:") {
                let (name, parameters) =
                    arguments(header.trim()).ok_or_else(|| first.err("Invalid RuleSet"))?;
                if expander.has_ruleset(&name)
                    || group.len() == 1
                    || group[1..].iter().any(|s| s.rule().is_none())
                {
                    return Err(first.err(format!("Empty, invalid or duplicate RuleSet {name}")));
                }
                expander.register_ruleset(RuleSet {
                    name,
                    parameters,
                    rules: group[1..].iter().map(|s| s.text.clone()).collect(),
                    source_file: input.name.clone().into(),
                    source_range: 0..input.text.len(),
                });
            } else {
                blocks.push(group)
            }
        }
    }
    let mut size = 0usize;
    for group in &mut blocks {
        let mut expanded = vec![];
        for item in group.drain(..) {
            if let Some(insert) = item.rule().and_then(|r| r.strip_prefix("insert ")) {
                let (ruleset_name, arguments) = arguments(insert.trim())
                    .ok_or_else(|| item.err("Invalid RuleSet insertion"))?;
                let lines = expander
                    .expand(&RuleSetInsert {
                        ruleset_name,
                        arguments,
                        source_range: 0..item.text.len(),
                    })
                    .map_err(|e| item.err(e))?;
                for text in lines {
                    if text.starts_with("* insert ") || text.contains("[{") {
                        return Err(item.err("Nested or unresolved RuleSet insert"));
                    }
                    size = size.saturating_add(text.len());
                    if size > 8 * 1024 * 1024 {
                        return Err(item.err("Expanded RuleSets exceed 8 MiB"));
                    }
                    expanded.push(Source { text, ..item });
                }
            } else {
                expanded.push(item)
            }
        }
        // A bare path may establish context for the next indented rule.
        for i in (1..expanded.len().saturating_sub(1)).rev() {
            if let Some(path) = expanded[i].rule()
                && !path.contains(char::is_whitespace)
                && expanded[i + 1]
                    .rule()
                    .is_some_and(|s| s.starts_with(&format!("{path}.")))
            {
                expanded.remove(i);
            }
        }
        *group = expanded;
    }
    Ok(blocks)
}

fn parse(lines: &[Source]) -> Result<FshSyntaxNode, ProfileError> {
    let mut text = String::new();
    for item in lines {
        text.push_str(&item.text);
        text.push('\n');
    }
    let (root, lex, errors) = parse_fsh(&text);
    let report = |row: usize, msg: &str| lines[row.saturating_sub(1).min(lines.len() - 1)].err(msg);
    if let Some(err) = lex.first() {
        return Err(report(line(&text, err.span.start), &err.message));
    }
    if let Some(err) = errors.first() {
        return Err(report(err.line as usize, &err.message));
    }
    if root.children().count() != 1 {
        return Err(lines[0].err("Expected a single FSH declaration"));
    }
    Ok(root.children().next().unwrap())
}

struct Definition {
    node: FshSyntaxNode,
    lines: Vec<Source>,
    name: String,
    parent: String,
    metadata: Value,
}
fn literal(raw: &str) -> Option<Value> {
    if let Some(code) = raw.strip_prefix('#')
        && !code.starts_with('"')
        && !code.is_empty()
        && !code.contains(char::is_whitespace)
    {
        return Some(json!(code));
    }
    let v: Value = serde_json::from_str(raw.strip_prefix('#').unwrap_or(raw)).ok()?;
    (v.is_boolean() || v.is_string() || v.is_number()).then_some(v)
}
fn caret(rule: &str, object: &mut Value) -> Option<()> {
    let (path, raw) = rule.strip_prefix('^')?.split_once('=')?;
    let value = literal(raw.trim())?;
    let mut target = object;
    for segment in path.trim().split('.') {
        let (name, index) = match segment.split_once('[') {
            Some((name, idx)) => (name, Some(idx.strip_suffix(']')?.parse::<usize>().ok()?)),
            None => (segment, None),
        };
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        if target.is_null() {
            *target = json!({})
        }
        target = target.as_object_mut()?.entry(name).or_insert(Value::Null);
        if let Some(index) = index {
            if target.is_null() {
                *target = json!([])
            }
            let values = target.as_array_mut()?;
            if values.len() == index {
                values.push(Value::Null)
            }
            target = values.get_mut(index)?;
        }
    }
    *target = value;
    Some(())
}
impl Definition {
    fn read(
        node: FshSyntaxNode,
        lines: Vec<Source>,
        canonical: &str,
    ) -> Result<Self, ProfileError> {
        let ext = node.kind() == Kind::Extension;
        let name = lines[0].text.split_once(':').unwrap().1.trim().to_owned();
        let mut metadata = json!({"name":name,"id":name,"status":"draft","abstract":false});
        let mut parent = if ext { "Extension" } else { "Resource" }.to_owned();
        let mut headers = HashSet::new();
        for item in &lines[1..] {
            if let Some(rule) = item.rule() {
                if let Some(stripped) = rule.strip_prefix('^') {
                    let key = stripped.split(['.', '[', ' ', '=']).next().unwrap();
                    if !matches!(
                        key,
                        "url"
                            | "version"
                            | "status"
                            | "publisher"
                            | "purpose"
                            | "copyright"
                            | "experimental"
                            | "abstract"
                            | "date"
                            | "language"
                            | "extension"
                            | "identifier"
                            | "contact"
                            | "useContext"
                            | "jurisdiction"
                            | "keyword"
                            | "mapping"
                            | "context"
                            | "contextInvariant"
                            | "fhirVersion"
                            | "baseDefinition"
                            | "description"
                            | "title"
                    ) || caret(rule, &mut metadata).is_none()
                    {
                        return Err(item.err(format!("Unsupported metadata rule {rule}")));
                    }
                }
                continue;
            }
            let (key, val) = item
                .text
                .split_once(':')
                .ok_or_else(|| item.err("Expected a FSH header or rule"))?;
            let val = val.trim();
            if !headers.insert(key) || val.is_empty() {
                return Err(item.err(format!("Invalid or duplicate {key}")));
            }
            match key {
                "Parent" => parent = val.to_owned(),
                "Id" => metadata["id"] = json!(val),
                "Title" | "Description" => {
                    metadata[key.to_lowercase()] =
                        json!(serde_json::from_str::<String>(val).map_err(|e| item.err(e))?)
                }
                "Context" if ext => {
                    let mut contexts = vec![];
                    for part in val.split(',').map(str::trim) {
                        let context = if part.starts_with('"') {
                            let expr =
                                serde_json::from_str::<String>(part).map_err(|e| item.err(e))?;
                            json!({"type":"fhirpath","expression":expr})
                        } else {
                            json!({"type":"element","expression":part})
                        };
                        contexts.push(context);
                    }
                    metadata["context"] = json!(contexts)
                }
                _ => return Err(item.err(format!("Unsupported FSH header {key}"))),
            }
        }
        if ext && parent != "Extension" {
            return Err(lines[0].err("Unsupported extension parent"));
        }
        if ext && metadata["context"].is_null() {
            metadata["context"] = json!([{"type":"element","expression":"Element"}])
        }
        if metadata["url"].is_null() {
            metadata["url"] = json!(format!(
                "{}/StructureDefinition/{}",
                canonical.trim_end_matches('/'),
                metadata["id"].as_str().unwrap()
            ))
        }
        metadata["id"] = json!(super::profile_exporter::sushi_id(
            metadata["id"].as_str().unwrap()
        ));
        if !metadata["url"].is_string() {
            return Err(lines[0].err("Invalid canonical URL"));
        }
        Ok(Self {
            node,
            lines,
            name,
            parent,
            metadata,
        })
    }
}

#[derive(Default)]
struct World {
    aliases: AliasTable,
    urls: HashMap<String, String>,
    invariants: HashMap<String, Value>,
    core: HashMap<String, Value>,
    core_path: PathBuf,
    // Only authored rows are needed here. Keep each ancestor once.
    local: HashMap<String, (String, HashMap<String, Value>)>,
}
impl World {
    fn remember(&mut self, sd: &Value) {
        let rows = sd["differential"]["element"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| Some((row["id"].as_str()?.to_owned(), row.clone())))
            .collect();
        self.local.insert(
            sd["url"].as_str().unwrap().into(),
            (sd["baseDefinition"].as_str().unwrap().into(), rows),
        );
    }

    fn inherited(&self, def: &Definition, id: &str, mut base: Value) -> Value {
        let first = self.url(&def.parent);
        let mut url = &first;
        let mut inherited = Vec::new();
        while let Some((parent, rows)) = self.local.get(url) {
            if let Some(row) = rows.get(id) {
                inherited.push(row);
            }
            url = parent;
        }
        for row in inherited.into_iter().rev() {
            for (key, value) in row.as_object().unwrap() {
                if matches!(key.as_str(), "binding" | "slicing")
                    && let (Some(target), Some(fields)) =
                        (base[key].as_object_mut(), value.as_object())
                {
                    target.extend(fields.clone());
                } else {
                    base[key] = value.clone();
                }
            }
        }
        base
    }

    fn core_file(&self, ty: &str) -> Option<PathBuf> {
        if !ty.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        let path = self
            .core_path
            .join(format!("StructureDefinition-{ty}.json"));
        path.is_file().then_some(path)
    }
    fn target(&self, name: &str) -> Option<String> {
        let name = self.aliases.resolve_or_original(name);
        (name.contains(':') || self.urls.contains_key(name) || self.core_file(name).is_some())
            .then(|| self.url(name))
    }
    fn url(&self, name: &str) -> String {
        let expanded = self.aliases.resolve_or_original(name);
        if expanded.contains(':') {
            expanded.to_owned()
        } else if let Some(url) = self.urls.get(expanded) {
            url.clone()
        } else {
            format!("{CORE}{expanded}")
        }
    }

    // Resolve paths against the selected release, including nested datatype
    // members absent from the resource snapshot (Patient.name.family).
    fn element(&self, ty: &str, path: &str) -> Option<Value> {
        let sd = self.core.get(ty)?;
        let mut rows = sd["snapshot"]["element"].as_array()?;
        let mut data: Value;
        let mut prefix = ty.to_owned();
        let mut el = rows.first()?.clone();
        if path == "." {
            return Some(el);
        }
        for segment in path.split('.') {
            let field = segment.split('[').next()?;
            let mut full = format!("{prefix}.{field}");
            if !rows
                .iter()
                .any(|v| v["path"] == full || v["path"] == format!("{full}[x]"))
            {
                let code = el["type"][0]["code"].as_str()?;
                let file = self.core_file(code)?;
                data = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
                rows = data["snapshot"]["element"].as_array()?;
                full = format!("{code}.{field}");
            }
            let choice = format!("{full}[x]");
            el = rows
                .iter()
                .find(|v| v["path"] == full || v["path"] == choice)?
                .clone();
            prefix = el["path"].as_str()?.to_owned();
        }
        Some(el)
    }
}

// Match only typed options declared on the selected release's choice element.
fn typed_choice<'a>(rows: &'a [Value], id: &str) -> Option<(&'a Value, &'a str)> {
    rows.iter().find_map(|row| {
        let stem = row["path"].as_str()?.strip_suffix("[x]")?;
        let suffix = id.strip_prefix(stem)?;
        let code = row["type"]
            .as_array()?
            .iter()
            .filter_map(|t| t["code"].as_str())
            .find(|code| code.eq_ignore_ascii_case(suffix))?;
        Some((row, code))
    })
}

fn check_card_flags(body: &str, el: &Value, base: &Value) -> bool {
    let mut any = false;
    for part in body.split_whitespace() {
        any = true;
        if let Some((min, max)) = part.split_once("..") {
            if min.is_empty() && max.is_empty()
                || !min.is_empty() && !min.parse::<u64>().is_ok_and(|n| el["min"] == n)
                || !max.is_empty()
                    && (el["max"] != max || max != "*" && max.parse::<u64>().is_err())
            {
                return false;
            }
        } else {
            let flag = match part {
                "MS" => "mustSupport",
                "SU" => "isSummary",
                "?!" => "isModifier",
                _ => return false,
            };
            if el[flag] != true {
                return false;
            }
        }
    }
    if let Some(max) = base["max"].as_str().and_then(|s| s.parse::<u64>().ok())
        && (el["min"].as_u64().is_some_and(|n| n > max)
            || el["max"]
                .as_str()
                .is_some_and(|s| s.parse::<u64>().map_or(true, |n| n > max)))
    {
        return false;
    }
    any && !matches!((el["min"].as_u64(),el["max"].as_str().and_then(|s|s.parse::<u64>().ok())),(Some(min),Some(max)) if min>max)
}
fn element_id(ty: &str, path: &str) -> String {
    if path == "." {
        return ty.to_owned();
    }
    let mut id = ty.to_owned();
    for segment in path.split('.') {
        id.push('.');
        let mut parts = segment.split('[');
        id.push_str(parts.next().unwrap());
        let mut sliced = false;
        for part in parts {
            if part == "x]" {
                id.push_str("[x]");
                continue;
            }
            id.push(if sliced { '/' } else { ':' });
            id.push_str(part.trim_end_matches(']'));
            sliced = true;
        }
    }
    id
}

// An inherited rule applies equally to FSH shorthand and caret assignments.
// Check the author's clause so diagnostics point to the line that weakened it.
fn check_inheritance(
    item: &Source,
    clause: &str,
    path: &str,
    parent: &Value,
    el: &Value,
) -> Result<(), ProfileError> {
    let problem = |msg: &str| item.err(format!("{path}: {msg}"));
    let field = clause.split([' ', '=']).next().unwrap_or_default();
    if field == "^meaningWhenMissing" && el["meaningWhenMissing"] != parent["meaningWhenMissing"] {
        return Err(problem(
            "A profile cannot change the meaning of a missing value",
        ));
    }
    if field == "^mustSupport" {
        if !el["mustSupport"].is_boolean() {
            return Err(problem("Must Support must be true or false"));
        }
        if parent["mustSupport"] == true && el["mustSupport"] != true {
            return Err(problem("The parent requires Must Support"));
        }
    }
    if field == "^slicing.rules"
        && parent["slicing"]["rules"] == "closed"
        && el["slicing"]["rules"] != "closed"
    {
        return Err(problem("The parent has closed this slicing"));
    }
    if field == "from" || field == "^binding.strength" {
        let strengths = ["example", "preferred", "extensible", "required"];
        let rank = |binding: &Value| strengths.iter().position(|s| binding["strength"] == *s);
        let strength = rank(&el["binding"]).ok_or_else(|| problem("Unknown binding strength"))?;
        if let Some(base) = rank(&parent["binding"])
            && strength < base
        {
            return Err(problem(&format!(
                "The parent requires a binding of strength {} or stronger",
                strengths[base]
            )));
        }
    }
    if field.contains("..") {
        let min = parent["min"].as_u64().unwrap_or(0);
        let max = parent["max"].as_str().unwrap_or("*");
        let narrower_min = el["min"].as_u64().unwrap_or(min);
        let narrower_max = el["max"].as_str().unwrap_or(max);
        let limit = |v: &str| v.parse::<u64>().unwrap_or(u64::MAX);
        if narrower_min < min
            || limit(narrower_max) > limit(max)
            || narrower_min > limit(narrower_max)
        {
            return Err(problem(&format!(
                "Choose a cardinality within the parent's {min}..{max}"
            )));
        }
    }
    Ok(())
}

// Check every authored rule against the exported differential. Parsing alone
// cannot guarantee that an exporter applied the entire rule.
fn verify(def: &Definition, sd: &mut Value, world: &World) -> Result<(), ProfileError> {
    let ty = sd["type"]
        .as_str()
        .ok_or_else(|| def.lines[0].err("Missing profile type"))?
        .to_owned();
    let core = world
        .core
        .get(&ty)
        .ok_or_else(|| def.lines[0].err(format!("Missing core definition for {ty}")))?;
    let base = core["snapshot"]["element"]
        .as_array()
        .ok_or_else(|| def.lines[0].err("Missing core snapshot"))?;
    if sd["differential"].is_null() {
        sd["differential"] = json!({"element":[]})
    }
    let elements = sd["differential"]["element"]
        .as_array_mut()
        .ok_or_else(|| def.lines[0].err("Missing differential"))?;
    let ext = def.node.kind() == Kind::Extension;
    if ext {
        for el in elements.iter_mut() {
            // ExtensionExporter returns full snapshot rows, including the
            // parent descriptions, inherited constraints, mappings and types.
            if let Some(original) = base.iter().find(|v| v["id"] == el["id"]) {
                let only = el["id"] == "Extension.value[x]"
                    && def
                        .lines
                        .iter()
                        .any(|s| s.rule().is_some_and(|r| r.starts_with("value[x] only ")));
                el.as_object_mut().unwrap().retain(|key, value| {
                    matches!(key.as_str(), "id" | "path" | "fixedUri")
                        || key == "type" && only
                        || matches!(key.as_str(), "min" | "max") && original[key] != *value
                        || (matches!(
                            key.as_str(),
                            "mustSupport" | "type" | "isSummary" | "isModifier" | "binding"
                        ) || key.starts_with("pattern")
                            || key.starts_with("fixed"))
                            && original[key] != *value
                });
            }
            if el["id"] == "Extension.url" {
                el["fixedUri"] = def.metadata["url"].clone();
                el.as_object_mut().unwrap().remove("patternString");
                el.as_object_mut().unwrap().remove("type");
            }
        }
    }
    for item in &def.lines {
        let Some(rule) = item.rule() else { continue };
        if rule.starts_with('^') {
            continue;
        }
        let err = || item.err(format!("Unsupported or omitted Maki rule: {rule}"));
        let (path, body) = if rule.starts_with("obeys ") {
            (".", rule)
        } else {
            rule.split_once(char::is_whitespace).ok_or_else(err)?
        };
        let body = body.trim_start();
        let mut id = element_id(&ty, path);
        let mut parent = if let Some(base) = world.element(&ty, path) {
            world.inherited(def, &id, base)
        } else if let Some((choice, code)) = typed_choice(base, &id) {
            let root = choice["id"].as_str().ok_or_else(err)?;
            let mut parent = world.inherited(def, root, choice.clone());
            if !parent["type"]
                .as_array()
                .is_some_and(|types| types.iter().any(|t| t["code"] == code))
            {
                return Err(item.err(format!("The parent does not allow {path}")));
            }
            let slice = path.rsplit('.').next().unwrap();
            id = format!("{root}:{slice}");
            let ix = elements
                .iter()
                .position(|e| e["id"] == id)
                .ok_or_else(err)?;
            let row = &mut elements[ix];
            if row["type"][0]["code"] != code || row["sliceName"] != slice {
                return Err(err());
            }
            for key in ["min", "max"] {
                if row[key].is_null() {
                    row[key] = parent[key].clone();
                }
            }
            if !elements.iter().any(|e| e["id"] == root) {
                elements.insert(ix,json!({"id":root,"path":root,"slicing":{"discriminator":[{"type":"type","path":"$this"}],"ordered":false,"rules":"open"}}));
            }
            parent["type"] = json!([{"code":code}]);
            world.inherited(def, &id, parent)
        } else {
            return Err(item.err(format!("Unknown path {ty}.{path}")));
        };
        let mut clause = body;
        let mut slice_type = None;
        if let Some(contains) = body.strip_prefix("contains ") {
            if parent["slicing"]["rules"] == "closed" {
                return Err(item.err(format!(
                    "Cannot add a slice to {path}. The parent has closed this slicing."
                )));
            }
            // A new slice can be optional even if the collection is required.
            parent["min"] = json!(0);
            let spec = if let Some((name, spec)) = contains.split_once(" named ") {
                slice_type = Some(
                    world
                        .target(name)
                        .ok_or_else(|| item.err(format!("Unknown extension {name}")))?,
                );
                spec
            } else {
                contains
            };
            let (slice, card) = spec.split_once(char::is_whitespace).ok_or_else(err)?;
            id += if path.ends_with(']') { "/" } else { ":" };
            id += slice;
            clause = card;
        }
        if clause.starts_with("obeys ") && !elements.iter().any(|e| e["id"] == id) {
            if path.contains('[') {
                return Err(err());
            }
            elements.insert(0, json!({"id":id,"path":id}));
        }
        let el = elements
            .iter_mut()
            .find(|e| e["id"] == id)
            .ok_or_else(err)?;
        if let Some(url) = slice_type {
            if el["type"][0]["code"] != "Extension" {
                return Err(err());
            }
            el["type"][0]["profile"] = json!([url]);
        }
        if let Some(names) = clause.strip_prefix("obeys ") {
            let mut constraints = el["constraint"].as_array().cloned().unwrap_or_default();
            for key in names.split(" and ") {
                let constraint = world.invariants.get(key).ok_or_else(err)?;
                constraints.retain(|v| v["key"] != key);
                constraints.push(constraint.clone());
            }
            el["constraint"] = json!(constraints);
        } else if let Some(types) = clause.strip_prefix("only ") {
            if !el["type"].is_array() {
                return Err(err());
            }
            let allowed = |code: &str| {
                parent["type"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|t| t["code"] == code))
            };
            // Resolve targets against this batch, including forward references.
            if let Some((kind, targets)) = types.split_once('(') {
                if !allowed(kind)
                    || !matches!(kind, "Reference" | "canonical" | "CodeableReference")
                {
                    return Err(err());
                }
                let names = targets.strip_suffix(')').ok_or_else(err)?;
                if names.contains(['(', ')']) {
                    return Err(err());
                }
                let urls = names
                    .split(" or ")
                    .map(|s| {
                        world
                            .target(s.trim())
                            .ok_or_else(|| item.err(format!("Unknown reference {s}")))
                    })
                    .collect::<Result<Vec<_>, ProfileError>>()?;
                el["type"] = json!([{"code":kind,"targetProfile":urls}]);
            } else if types.split(" or ").any(|t| !allowed(t.trim()))
                || el["type"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| p["code"].as_str().unwrap_or(""))
                    .ne(types.split(" or ").map(str::trim))
            {
                return Err(err());
            }
        } else if let Some(stripped) = clause.strip_prefix('^') {
            let key = stripped.split(['.', '[', ' ', '=']).next().unwrap();
            if !matches!(
                key,
                "short"
                    | "definition"
                    | "comment"
                    | "requirements"
                    | "meaningWhenMissing"
                    | "orderMeaning"
                    | "label"
                    | "sliceIsConstraining"
                    | "maxLength"
                    | "isSummary"
                    | "isModifier"
                    | "isModifierReason"
                    | "slicing"
                    | "binding"
                    | "extension"
                    | "constraint"
                    | "mapping"
                    | "alias"
                    | "code"
                    | "mustSupport"
            ) || caret(clause, el).is_none()
            {
                return Err(err());
            }
        } else if let Some(binding) = clause.strip_prefix("from ") {
            let mut parts = binding.split_whitespace();
            let url = world
                .aliases
                .resolve_or_original(parts.next().ok_or_else(err)?);
            let strength = parts
                .next()
                .unwrap_or("(required)")
                .trim_matches(['(', ')']);
            if parts.next().is_some()
                || el["binding"]["strength"] != strength
                || el["binding"]["valueSet"] != url
            {
                return Err(err());
            }
        } else if let Some(value) = clause.strip_prefix('=') {
            let exact = value.ends_with("(exactly)");
            let raw = value.trim_end_matches("(exactly)").trim();
            let obj = el.as_object_mut().unwrap();
            let key = obj
                .keys()
                .find(|k| k.starts_with("pattern") || k.starts_with("fixed"))
                .cloned()
                .ok_or_else(err)?;
            let ty = parent["type"][0]["code"].as_str().unwrap_or_default();
            let expected = if let Some((pattern, value)) =
                super::profile_exporter::numeric_pattern(path, ty, raw).map_err(|e| item.err(e))?
            {
                if key != pattern && key != pattern.replacen("pattern", "fixed", 1) {
                    return Err(err());
                }
                Some(value)
            } else if matches!(
                key.as_str(),
                "patternDate" | "patternDateTime" | "fixedDate" | "fixedDateTime"
            ) && !raw.starts_with('"')
            {
                Some(json!(raw))
            } else {
                literal(raw)
            };
            if expected.as_ref() != obj.get(&key) {
                return Err(err());
            }
            if exact && key.starts_with("pattern") {
                let value = obj.remove(&key).unwrap();
                let fixed = if parent["type"][0]["code"] == "uri" {
                    "fixedUri".to_owned()
                } else {
                    key.replacen("pattern", "fixed", 1)
                };
                obj.insert(fixed, value);
            }
        } else {
            // The extension exporter supplies snapshot rows. A written bound
            // equal to the parent is absent from its differential.
            let mut checked = el.clone();
            if ext {
                for key in ["min", "max"] {
                    if checked[key].is_null() {
                        checked[key] = parent[key].clone();
                    }
                }
            }
            check_inheritance(item, clause, path, &parent, el)?;
            if !check_card_flags(clause, &checked, &parent) {
                return Err(err());
            }
            continue;
        }
        check_inheritance(item, clause, path, &parent, el)?;
    }
    if ext
        && elements.iter().any(|e| {
            e["id"] == "Extension.value[x]"
                && e["max"] != "0"
                && e.as_object().is_some_and(|obj| obj.len() > 2)
        })
    {
        // SUSHI makes an extension simple when its value is constrained.
        if let Some(nested) = elements
            .iter_mut()
            .find(|e| e["id"] == "Extension.extension")
        {
            if nested["min"].as_u64().is_some_and(|n| n > 0)
                || (!nested["max"].is_null() && nested["max"] != "0")
            {
                return Err(
                    def.lines[0].err("An extension cannot have both a value and nested extensions")
                );
            }
            nested["max"] = json!("0");
        } else {
            elements.insert(
                0,
                json!({"id":"Extension.extension","path":"Extension.extension","max":"0"}),
            );
        }
    }
    elements.retain(|el| el.as_object().is_some_and(|o| o.len() > 2));
    Ok(())
}

/// Compile a related group of profiles and extensions as differential StructureDefinitions.
/// Pass the unpacked core package directory containing package.json. This function never
/// installs packages, writes to the supplied directory or reads paths from source names.
/// It accepts single-line rules, aliases, simple RuleSets and local invariants. Unsupported
/// rules fail the entire group. This is not full IG compilation or FHIR validation.
pub async fn compile_profiles(
    request: ProfileRequest,
    core_dir: &Path,
) -> Result<Vec<Value>, ProfileError> {
    if request.canonical.trim().is_empty() {
        return Err(error("Missing canonical base URL"));
    }
    let mut world = World::default();
    let mut defs = vec![];
    let mut urls = HashSet::new();
    let mut ids = HashSet::new();
    for lines in definitions(&request.files)? {
        let node = parse(&lines)?;
        let first = &lines[0];
        match node.kind() {
            Kind::Alias => {
                let alias = ast::Alias::cast(node).unwrap();
                let (Some(name), Some(url)) = (alias.name(), alias.value()) else {
                    return Err(first.err("Malformed alias"));
                };
                world
                    .aliases
                    .add_alias(Alias {
                        name,
                        url,
                        source_file: request.files[first.file].name.clone().into(),
                        source_span: 0..first.text.len(),
                    })
                    .map_err(|e| first.err(e))?;
            }
            Kind::Invariant => {
                let inv = ast::Invariant::cast(node).unwrap();
                let constraint = InvariantProcessor::process(&inv).map_err(|e| first.err(e))?;
                let mut value = serde_json::to_value(constraint).map_err(error)?;
                if let Some(s) = value["severity"].as_str() {
                    value["severity"] = json!(s.trim_start_matches('#'))
                }
                let key = value["key"]
                    .as_str()
                    .ok_or_else(|| first.err("Missing invariant key"))?
                    .to_owned();
                if world.invariants.insert(key, value).is_some() {
                    return Err(first.err("Duplicate invariant"));
                }
            }
            Kind::Profile | Kind::Extension => {
                let def = Definition::read(node, lines, &request.canonical)?;
                let url = def.metadata["url"].as_str().unwrap().to_owned();
                if !ids.insert(def.metadata["id"].as_str().unwrap().to_owned())
                    || !urls.insert(url.clone())
                    || world.urls.insert(def.name.clone(), url).is_some()
                {
                    return Err(def.lines[0].err("Duplicate profile name, id or URL"));
                }
                defs.push(def)
            }
            _ => return Err(first.err("Unsupported FSH definition")),
        }
    }
    if defs.is_empty() {
        return Err(error("Expected a Profile or Extension"));
    }
    let parents = defs
        .iter()
        .map(|d| world.aliases.resolve_or_original(&d.parent).to_owned())
        .collect();
    let temp = tempfile::tempdir().map_err(error)?;
    let session = session(
        temp.path(),
        core_dir,
        &request.fhir_version,
        &parents,
        &mut world,
    )
    .await?;
    let package = Arc::new(RwLock::new(Package::new()));
    let ex = ExtensionExporter::new(session.clone(), request.canonical.clone(), None)
        .await
        .map_err(error)?
        .with_sushi_metadata();
    let mut exporter = ProfileExporter::new(
        session,
        request.canonical,
        None,
        None,
        None,
        world.aliases.clone(),
        package.clone(),
    )
    .await
    .map_err(error)?
    .with_sushi_metadata();
    exporter.set_generate_snapshots(true);
    let mut output = vec![];
    let mut resolved: HashSet<String> = world
        .core
        .keys()
        .map(|key| format!("{CORE}{key}"))
        .collect();
    while !defs.is_empty() {
        let pos = defs
            .iter()
            .position(|d| resolved.contains(&world.url(&d.parent)))
            .ok_or_else(|| {
                defs[0].lines[0].err(format!("Unknown or cyclic parent {}", defs[0].parent))
            })?;
        let def = defs.remove(pos);
        let first = &def.lines[0];
        // Validate numeric assignments here as well as in the exporter so
        // invalid numbers point to the original line, even after an insert.
        if let Some(base) = world.core.get(&def.parent)
            && let Some(rows) = base["snapshot"]["element"].as_array()
        {
            for item in &def.lines {
                let Some((path, raw)) = item.rule().and_then(|s| s.split_once(" = ")) else {
                    continue;
                };
                let raw = raw.trim_end_matches("(exactly)").trim();
                if !raw.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '+')) {
                    continue;
                }
                let id = element_id(&def.parent, path.trim());
                let field = world.element(&def.parent, path.trim());
                let ty = field
                    .as_ref()
                    .and_then(|f| f["type"].as_array())
                    .filter(|types| types.len() == 1)
                    .and_then(|types| types[0]["code"].as_str())
                    .or_else(|| typed_choice(rows, &id).map(|(_, code)| code));
                if let Some(ty) = ty {
                    super::profile_exporter::numeric_pattern(&id, ty, raw)
                        .map_err(|e| item.err(e))?;
                }
            }
        }
        let mut sd = if let Some(p) = Profile::cast(def.node.clone()) {
            serde_json::to_value(exporter.export(&p).await.map_err(|e| first.err(e))?)
                .map_err(error)?
        } else {
            let ext = Extension::cast(def.node.clone()).unwrap();
            serde_json::to_value(ex.export(&ext).await.map_err(|e| first.err(e))?).map_err(error)?
        };
        sd.as_object_mut().unwrap().retain(|key, _| {
            matches!(
                key.as_str(),
                "resourceType" | "type" | "kind" | "derivation" | "differential" | "snapshot"
            )
        });
        sd["baseDefinition"] = json!(world.url(&def.parent));
        sd["fhirVersion"] = json!(request.fhir_version);
        sd.as_object_mut()
            .unwrap()
            .extend(def.metadata.as_object().unwrap().clone());
        if sd["baseDefinition"] != world.url(&def.parent) {
            return Err(first.err("Conflicting base definition"));
        }
        if sd["fhirVersion"] != request.fhir_version {
            return Err(first.err("Conflicting FHIR version"));
        }
        verify(&def, &mut sd, &world)?;
        let url = sd["url"].as_str().unwrap().to_owned();
        resolved.insert(url.clone());
        world.remember(&sd);
        package.write().await.add_resource(url, sd.clone());
        sd.as_object_mut().unwrap().remove("snapshot");
        output.push(sd);
    }
    Ok(output)
}
