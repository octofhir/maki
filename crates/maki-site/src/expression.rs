use super::*;
pub(super) fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Array(a) => a.iter().map(text).collect(),
        _ => v.to_string(),
    }
}
pub(super) fn truth(v: &Value) -> bool {
    !matches!(v, Value::Null | Value::Bool(false))
}
fn split(s: &str, sep: char) -> Vec<&str> {
    let mut quote = None;
    s.split(|c| {
        if quote == Some(c) {
            quote = None
        } else if quote.is_none() {
            if c == '\'' || c == '"' {
                quote = Some(c)
            } else {
                return c == sep;
            }
        }
        false
    })
    .map(str::trim)
    .collect()
}
fn index<'a>(v: &'a Value, key: &str) -> &'a Value {
    if let Some(a) = v.as_array() {
        return match key {
            "first" => a.first(),
            "last" => a.last(),
            s => s.parse::<usize>().ok().and_then(|i| a.get(i)),
        }
        .unwrap_or(&Value::Null);
    }
    &v[key]
}
impl ContextData<'_> {
    fn lookup(&self, s: &str) -> Value {
        let s = s.trim();
        // Jekyll's permissive Liquid parser accepts trailing tokens after a
        // quoted argument (e.g. the separator in US Core's resource list).
        if let Some(quote @ ('"' | '\'')) = s.chars().next()
            && let Some((literal, _)) = s[1..].split_once(quote)
        {
            return Value::String(literal.into());
        }
        match s {
            "true" => return json!(true),
            "false" => return json!(false),
            "nil" | "null" => return Value::Null,
            "empty" | "blank" => return json!(""),
            _ => {}
        }
        if let Ok(i) = s.parse::<i64>() {
            return json!(i);
        }
        if let Some(inner) = s.strip_prefix("{{").and_then(|t| t.strip_suffix("}}")) {
            return self.lookup(inner);
        }
        let (head, mut tail) = s.split_at(s.find(['.', '[']).unwrap_or(s.len()));
        let mut v = match head {
            "site" => self.site,
            "page" => self.page,
            _ => self.vars.get(head).unwrap_or(&Value::Null),
        };
        while !tail.is_empty() {
            if let Some(rest) = tail.strip_prefix('[') {
                let Some((key, end)) = rest.split_once(']') else {
                    return Value::Null;
                };
                v = index(v, &text(&self.lookup(key)));
                tail = end;
            } else {
                let rest = tail.trim_start_matches('.');
                let (key, end) = rest.split_at(rest.find(['.', '[']).unwrap_or(rest.len()));
                tail = end;
                if key.is_empty() {
                    continue;
                }
                if matches!(key, "size" | "size()") {
                    return json!(match v {
                        Value::String(s) => s.chars().count(),
                        Value::Array(a) => a.len(),
                        Value::Object(o) => o.len(),
                        _ => 0,
                    });
                }
                v = index(v, key);
            }
        }
        v.clone()
    }
    pub(super) fn condition(&self, expr: &str) -> bool {
        let expr = expr.trim();
        for op in [" or ", " and "] {
            if let Some((l, r)) = expr.split_once(op) {
                return if op == " or " {
                    self.condition(l) || self.condition(r)
                } else {
                    self.condition(l) && self.condition(r)
                };
            }
        }
        for op in [" contains ", "==", "!=", "<=", ">=", "<", ">"] {
            if let Some((l, r)) = expr.split_once(op) {
                let a = self.eval(l);
                let b = self.eval(r);
                let eq = if matches!(r.trim(), "empty" | "blank") {
                    text(&a).trim().is_empty()
                } else {
                    a == b
                };
                let n = a.as_f64().unwrap_or_default();
                let m = b.as_f64().unwrap_or_default();
                return match op {
                    "==" => eq,
                    "!=" => !eq,
                    "<" => n < m,
                    ">" => n > m,
                    ">=" => n >= m,
                    "<=" => n <= m,
                    _ => a
                        .as_array()
                        .map_or_else(|| text(&a).contains(&text(&b)), |v| v.contains(&b)),
                };
            }
        }
        truth(&self.eval(expr))
    }
    pub(super) fn eval(&self, expr: &str) -> Value {
        let mut parts = split(expr, '|').into_iter();
        let mut v = self.lookup(parts.next().unwrap_or_default());
        for filter in parts {
            let (f, args) = filter.split_once(':').unwrap_or((filter, ""));
            let args = split(args, ',')
                .into_iter()
                .map(|s| self.lookup(s))
                .collect::<Vec<_>>();
            let arg = |i: usize| args.get(i).map(text).unwrap_or_default();
            let s = || text(&v);
            v = match f.trim() {
                "jsonify" => Value::String(v.to_string()),
                "escape" => {
                    Value::String(html_escape::encode_double_quoted_attribute(&s()).into_owned())
                }
                "escape_once" => Value::String(
                    html_escape::encode_double_quoted_attribute(
                        &html_escape::decode_html_entities(&s()),
                    )
                    .into_owned(),
                ),
                "markdownify" => Value::String(markdown(&s())),
                "default" if !truth(&v) || v == "" || v.as_array().is_some_and(Vec::is_empty) => {
                    args[0].clone()
                }
                "downcase" => Value::String(s().to_lowercase()),
                "upcase" => Value::String(s().to_uppercase()),
                "capitalize" => {
                    let t = s();
                    let mut c = t.chars();
                    Value::String(
                        c.next()
                            .map(|x| x.to_uppercase().to_string())
                            .unwrap_or_default()
                            + &c.as_str().to_lowercase(),
                    )
                }
                "append" => Value::String(s() + &arg(0)),
                "prepend" => Value::String(arg(0) + &s()),
                "replace" | "remove" if !arg(0).is_empty() => {
                    Value::String(s().replace(&arg(0), &arg(1)))
                }
                "remove_first" => Value::String(s().replacen(&arg(0), "", 1)),
                "strip" => Value::String(s().trim().into()),
                "split" if arg(0).is_empty() => {
                    Value::Array(s().chars().map(|c| json!(c)).collect())
                }
                "split" => Value::Array(
                    s().trim_end_matches(arg(0).as_str())
                        .split(&arg(0))
                        .map(|v| json!(v))
                        .collect(),
                ),
                "slice" => Value::String(
                    s().chars()
                        .skip(arg(0).parse().unwrap_or(0))
                        .take(arg(1).parse().unwrap_or(1))
                        .collect(),
                ),
                "join" => Value::String(
                    v.as_array()
                        .into_iter()
                        .flatten()
                        .map(text)
                        .collect::<Vec<_>>()
                        .join(&arg(0)),
                ),
                "first" | "last" => index(&v, f.trim()).clone(),
                "plus" => json!(
                    s().parse::<i64>()
                        .unwrap_or(0)
                        .saturating_add(arg(0).parse().unwrap_or(0))
                ),
                "sort" => {
                    if let Some(a) = v.as_array_mut() {
                        a.sort_by_cached_key(text);
                    }
                    v
                }
                "uniq" => {
                    let mut seen = std::collections::BTreeSet::new();
                    if let Some(a) = v.as_array_mut() {
                        a.retain(|x| seen.insert(text(x)));
                    }
                    v
                }
                "map" => Value::Array(
                    v.as_array()
                        .into_iter()
                        .flatten()
                        .map(|x| x[arg(0)].clone())
                        .collect(),
                ),
                "find" | "where" => {
                    let a = v
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|x| x[arg(0)] == args.get(1).unwrap_or(&Value::Null).clone())
                        .cloned();
                    if f.trim() == "find" {
                        a.into_iter().next().unwrap_or_default()
                    } else {
                        Value::Array(a.collect())
                    }
                }
                "group_by" => {
                    let mut m = serde_json::Map::new();
                    for row in v.as_array().into_iter().flatten() {
                        let name = text(&row[arg(0)]);
                        m.entry(name.clone())
                            .or_insert_with(|| json!({"name":name,"items":[]}))["items"]
                            .as_array_mut()
                            .unwrap()
                            .push(row.clone());
                    }
                    Value::Array(m.into_values().collect())
                }
                "date" => {
                    let s = s();
                    let fmt = arg(0);
                    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(&s)
                        && chrono::format::StrftimeItems::new(&fmt).parse().is_ok()
                    {
                        Value::String(d.format(&fmt).to_string())
                    } else {
                        v
                    }
                }
                _ => v,
            };
        }
        v
    }
}
