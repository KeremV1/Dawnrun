//! `.docx` → plain Markdown-ish text for prompts: paragraphs, headings (`#`), list items (`-`),
//! tabs and line breaks. Formatting, tables' layout, images and comments are dropped.

use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)<w:p[ >/]|</w:p>|<w:pStyle w:val="([^"]*)"\s*/>|<w:numPr>|<w:tab/>|<w:br/>|<w:cr/>|<w:t(?:\s[^>]*)?>([^<]*)</w:t>"#,
    )
    .expect("valid regex")
});

pub fn to_text(path: &Path) -> std::io::Result<String> {
    let file = std::fs::File::open(path)?;
    let mut zip = zip::ZipArchive::new(file).map_err(std::io::Error::other)?;
    let mut xml = String::new();
    zip.by_name("word/document.xml")
        .map_err(std::io::Error::other)?
        .read_to_string(&mut xml)?;
    Ok(xml_to_text(&xml))
}

/// Heading level from a paragraph style id: `Heading1`, `Title`, Turkish Word's `Balk1`, …
fn heading_level(style: &str) -> Option<usize> {
    let s = style.to_lowercase();
    if s == "title" || s == "konubal" {
        return Some(1);
    }
    let digits = s.trim_start_matches(|c: char| !c.is_ascii_digit());
    let named = s.starts_with("heading") || s.starts_with("balk") || s.starts_with("başlık");
    if named {
        return digits.parse::<usize>().ok().map(|n| n.clamp(1, 6));
    }
    None
}

pub fn xml_to_text(xml: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut para = String::new();
    let mut prefix = String::new();
    let mut in_para = false;
    let flush = |out: &mut Vec<String>, para: &mut String, prefix: &mut String| {
        let line = para.trim_end();
        if line.trim().is_empty() {
            out.push(String::new());
        } else {
            out.push(format!("{prefix}{line}"));
        }
        para.clear();
        prefix.clear();
    };
    for c in TOKEN.captures_iter(xml) {
        let tok = c.get(0).map_or("", |m| m.as_str());
        if let Some(style) = c.get(1) {
            if let Some(n) = heading_level(style.as_str()) {
                prefix = format!("{} ", "#".repeat(n));
            }
        } else if let Some(t) = c.get(2) {
            para.push_str(&unescape(t.as_str()));
        } else if tok == "</w:p>" {
            if in_para {
                flush(&mut out, &mut para, &mut prefix);
            }
            in_para = false;
        } else if tok.starts_with("<w:p") {
            if in_para {
                flush(&mut out, &mut para, &mut prefix);
            }
            // `<w:p/>` is an empty paragraph on its own
            in_para = !tok.ends_with('/');
            if !in_para {
                out.push(String::new());
            }
        } else if tok == "<w:numPr>" {
            if prefix.is_empty() {
                prefix = "- ".into();
            }
        } else if tok == "<w:tab/>" {
            para.push('\t');
        } else {
            para.push('\n');
        }
    }
    if in_para {
        flush(&mut out, &mut para, &mut prefix);
    }
    // Paragraphs are separated by one blank line; runs of empty paragraphs collapse.
    let mut text = String::new();
    for line in out.iter().filter(|l| !l.is_empty()) {
        if !text.is_empty() {
            let list = line.starts_with("- ") && text.lines().last().is_some_and(|p| p.starts_with("- "));
            text.push_str(if list { "\n" } else { "\n\n" });
        }
        text.push_str(line);
    }
    text
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_headings_lists() {
        let xml = r#"<w:document><w:body>
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Logo</w:t></w:r></w:p>
<w:p><w:r><w:t xml:space="preserve">Make the </w:t></w:r><w:r><w:t>logo &amp; icon</w:t></w:r></w:p>
<w:p/>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/></w:numPr></w:pPr><w:r><w:t>one</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/></w:numPr></w:pPr><w:r><w:t>two</w:t><w:tab/><w:t>x</w:t></w:r></w:p>
<w:p><w:pPr><w:pStyle w:val="Balk2"/></w:pPr><w:r><w:t>Bitti</w:t></w:r></w:p>
</w:body></w:document>"#;
        assert_eq!(xml_to_text(xml), "# Logo\n\nMake the logo & icon\n\n- one\n- two\tx\n\n## Bitti");
    }
}
