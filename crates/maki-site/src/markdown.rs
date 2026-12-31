use pulldown_cmark::{Options, Parser, html};
use regex::{Captures, Regex};
use std::{collections::BTreeMap, sync::LazyLock};

/// GFM tables, Kramdown block attributes and heading anchors.
pub fn markdown(source: &str) -> String {
    static ATTR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^[ \t]*\{:\s*([.#][\w.-]+(?:\s+[#.][\w-]+)*)\}\s*$").unwrap()
    });
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?s)(</(p|table|h[1-6]|ul|ol|blockquote)>)\s*(?:<p>)?<!--attr:([^>]+)-->(?:</p>)?"#,
        )
        .unwrap()
    });
    static HEADING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<h([1-6])([^>]*)>(.*?)</h[1-6]>").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    static TOC: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)\{:toc\}\s*\* This will not be displayed").unwrap());
    let source = source.replace("\r\n", "\n");
    // Liquid includes can indent the opening fence inside a collapsible panel.
    static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[ \t]+(~~~+)").unwrap());
    static INLINE_ID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{:#([\w.-]+)[^}]*\}").unwrap());
    // Liquid loops leave blank lines between raw HTML rows. Under CommonMark
    // those lines end the HTML block and indented children become code.
    static CONTAINER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)</?(?:table|ul|ol)\b[^>]*>").unwrap());
    let mut depth = 0usize;
    let mut fence = None;
    let mut normalized = String::new();
    for line in source.lines() {
        let trimmed = line.trim_start();
        let marker = trimmed
            .starts_with("```")
            .then_some('`')
            .or_else(|| trimmed.starts_with("~~~").then_some('~'));
        if marker.is_some() && (fence.is_none() || marker == fence) {
            fence = if fence.is_none() { marker } else { None };
        } else if fence.is_none() {
            if depth > 0 && trimmed.is_empty() {
                continue;
            }
            for tag in CONTAINER.find_iter(line) {
                depth = if tag.as_str().starts_with("</") {
                    depth.saturating_sub(1)
                } else {
                    depth + 1
                };
            }
        }
        // A Liquid include can end a raw block directly before a Markdown
        // heading. CommonMark requires a blank line to leave the HTML block.
        if fence.is_none() && trimmed.starts_with('#') && normalized.trim_end().ends_with("</div>")
        {
            normalized.push('\n');
        }
        normalized.push_str(line);
        normalized.push('\n');
    }
    let source = FENCE.replace_all(&normalized, "\n$1");
    let source = INLINE_ID.replace_all(&source, r#"<a id="$1"></a>"#);
    let source = source.replace("{::download=\"true\"}", "");
    let source = ATTR.replace_all(&source, "\n<!--attr:$1-->\n");
    let source = TOC.replace_all(&source, "<!--toc-->");
    let mut html = String::new();
    html::push_html(
        &mut html,
        Parser::new_ext(
            &source,
            Options::ENABLE_TABLES
                | Options::ENABLE_FOOTNOTES
                | Options::ENABLE_STRIKETHROUGH
                | Options::ENABLE_TASKLISTS,
        ),
    );
    let mut pos = 0;
    while let Some(c) = BLOCK.captures_at(&html, pos) {
        let m = c.get(0).unwrap();
        let mut attrs = String::new();
        for name in c[3].split_whitespace() {
            if let Some(class) = name.strip_prefix('.') {
                attrs.push_str(&format!(" class=\"{class}\""))
            }
            if let Some(id) = name.strip_prefix('#') {
                attrs.push_str(&format!(" id=\"{id}\""))
            }
        }
        let open = format!("<{}>", &c[2]);
        let start = html[..m.start()].rfind(&open);
        let end = m.start() + c[1].len();
        html.replace_range(end..m.end(), "");
        pos = end;
        if let Some(i) = start {
            html.insert_str(i + open.len() - 1, &attrs);
            pos += attrs.len();
        }
    }
    let mut anchors = BTreeMap::new();
    let mut toc = String::new();
    let html = HEADING.replace_all(&html, |c: &Captures| {
        let label = TAG.replace_all(&c[3], "");
        let slug = html_escape::decode_html_entities(&label)
            .trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(*c, '-' | '_' | ' '))
            .collect::<String>()
            .replace(' ', "-");
        let count = anchors.entry(slug.clone()).or_insert(0);
        let mut id = if *count == 0 {
            slug
        } else {
            format!("{slug}-{count}")
        };
        *count += 1;
        let attrs = if let Some((_, v)) = c[2].split_once("id=\"") {
            id = v.split('"').next().unwrap_or_default().into();
            c[2].to_string()
        } else {
            format!("{} id=\"{id}\"", &c[2])
        };
        if !attrs.contains("no_toc") {
            toc.push_str(&format!(
                r##"<li class="toc-level-{}"><a href="#{id}">{label}</a></li>"##,
                &c[1]
            ));
        }
        format!("<h{}{attrs}>{}</h{}>", &c[1], &c[3], &c[1])
    });
    html.replace("<!--toc-->", &format!("<ul id=\"markdown-toc\">{toc}</ul>"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn liquid_indentation_does_not_swallow_later_headings() {
        let html = markdown(
            "<div markdown=\"1\">\n\n      ~~~\n{}\n~~~\n</div>\n\n### Later\n\n**Search**{:#search style=\"font-size: 20px;\"}",
        );
        assert!(html.contains("<h3 id=\"later\">Later</h3>"));
        assert!(html.contains("id=\"search\""));
    }
    #[test]
    fn liquid_list_and_table_items_stay_html() {
        let html = markdown(
            "<ul>\n\n         <li><a href=\"page.html\">Page</a></li>\n\n</ul>\n\n<table>\n\n     <tr><td>Test</td></tr>\n</table>\n\n    literal",
        );
        assert!(html.contains("<li><a href=\"page.html\">Page</a></li>"));
        assert!(html.contains("<tr><td>Test</td></tr>"));
        assert!(html.contains("<pre><code>literal"));
    }
    #[test]
    fn heading_directly_after_toc_div() {
        let html = markdown("<div>Index</div>\n### Version\n- url: <https://example.org/v1/>");
        assert!(html.contains("<h3 id=\"version\">Version</h3>"));
        assert!(html.contains("href=\"https://example.org/v1/\""));
    }
    #[test]
    fn heading_ids_and_tables() {
        let html = markdown("### Test\n\n### Test\n\n| A | B |\n|---|---|\n|1|2|\n{:.grid}\n");
        assert!(html.contains("id=\"test-1\""));
        assert!(html.contains("<table class=\"grid\">"));
    }
}
