//! Prompt file settings (front matter and the older header lines).

use regex::Regex;
use serde::Serialize;
use std::path::Path;
use std::sync::LazyLock;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptMeta {
    pub title: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cwd: Option<String>,
    pub agent: Option<String>,
    /// The raw JSON of an `orchestra:` front matter line (see [`crate::orchestrator::Orchestra`]).
    pub orchestra: Option<String>,
    pub prompt: String,
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("valid regex")
}

static FRONT: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)^---\r?\n(.*?)\r?\n---\r?\n?"));
static KV: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\s*([A-Za-zÇĞİÖŞÜçğıöşü_-]+)\s*:\s*(.*?)\s*$"));
static LEGACY: LazyLock<Regex> =
    LazyLock::new(|| re(r"Model:\s*`([^`]+)`\s*·\s*efor:\s*`([^`]+)`"));
static LOOSE_MODEL: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^\s*[-*>]?\s*\**model\**\s*[:=]\**\s*`?([A-Za-z][A-Za-z0-9._-]*)`?\**\s*$")
});
static LOOSE_EFFORT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^\s*[-*>]?\s*\**(effort|efor|reasoning)\**\s*[:=]\**\s*`?([A-Za-z]+)`?\**\s*$")
});
static BOX: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)📋 PAKET.*?```text\r?\n(.*)\r?\n```"));
static HEADING: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^\s*#{1,3}\s+(.+?)\s*#*\s*$"));

/// A prompt file's `agent:` value → "codex" | "claude" | "antigravity". Loose spellings ("Claude Code",
/// "agy", "Gemini (Antigravity)") are understood; anything else means Codex.
fn normalize_agent(a: &str) -> &'static str {
    if a.to_lowercase().contains("orchestr") {
        return crate::orchestrator::AGENT_NAME;
    }
    if let Some(x) = crate::queue::Agent::parse(a) {
        return x.key();
    }
    let a = a.to_lowercase();
    if a.contains("claude") {
        "claude"
    } else if a.contains("antigravity") || a.contains("agy") || a.contains("gemini") {
        "antigravity"
    } else {
        "codex"
    }
}

pub fn is_prompt_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .is_some_and(|e| matches!(e.as_str(), "md" | "markdown" | "txt" | "docx" | "pdf"))
}

fn ext_is(path: &Path, ext: &str) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

/// A PDF prompt is not converted: the agent gets the PDF itself as an attachment and reads it.
pub fn is_pdf(path: &Path) -> bool {
    ext_is(path, "pdf")
}

/// Reads a prompt file. `.md` / `.txt` as text, `.docx` converted to Markdown-ish text, `.pdf` as a
/// short instruction to read the attached PDF (the engine attaches the file).
pub fn read(path: &Path) -> std::io::Result<PromptMeta> {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if is_pdf(path) {
        std::fs::metadata(path)?;
        let name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let text = format!("The task is written in the attached PDF \"{name}\". Read the whole PDF first, then do what it asks.");
        return Ok(PromptMeta { title: stem, model: None, effort: None, cwd: None, agent: None, orchestra: None, prompt: text });
    }
    let text = if ext_is(path, "docx") {
        crate::docx::to_text(path)?
    } else {
        String::from_utf8_lossy(&std::fs::read(path)?).into_owned()
    };
    Ok(parse(&text, &stem))
}

fn split_lines(s: &str) -> impl Iterator<Item = &str> {
    s.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l))
}

pub fn parse(text: &str, file_stem: &str) -> PromptMeta {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut title: Option<String> = None;
    let mut model: Option<String> = None;
    let mut effort: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut agent: Option<String> = None;
    let mut orchestra: Option<String> = None;
    let mut prompt = text.to_string();

    if let Some(fm) = FRONT.captures(text) {
        for line in split_lines(&fm[1]) {
            let Some(kv) = KV.captures(line) else { continue };
            let v = kv[2].trim_matches(|c| c == '"' || c == '\'' || c == ' ');
            if v.is_empty() {
                continue;
            }
            let v = v.to_string();
            match kv[1].to_lowercase().as_str() {
                "model" => model = Some(v),
                "effort" | "efor" | "reasoning" | "reasoning_effort" => {
                    effort = Some(v.to_lowercase())
                }
                "cwd" | "dir" | "folder" | "klasör" | "klasor" | "repo" => cwd = Some(v),
                "agent" | "ajan" => agent = Some(v.to_lowercase()),
                "orchestra" | "orkestra" => orchestra = Some(v),
                "title" | "başlık" | "baslik" => title = Some(v),
                _ => {}
            }
        }
        prompt = text[fm.get(0).map_or(0, |m| m.end())..].to_string();
    }

    if model.is_none() {
        if let Some(m) = LEGACY.captures(text) {
            model = Some(m[1].trim().to_string());
            effort = Some(m[2].trim().to_lowercase());
        }
    }

    for line in split_lines(&prompt).take(30) {
        if line.chars().count() > 90 {
            continue;
        }
        if model.is_none() {
            if let Some(m) = LOOSE_MODEL.captures(line) {
                model = Some(m[1].to_string());
            }
        }
        if effort.is_none() {
            if let Some(m) = LOOSE_EFFORT.captures(line) {
                effort = Some(m[2].to_lowercase());
            }
        }
    }

    // Legacy day packages: the prompt is the text inside the "📋 PAKET" box.
    if let Some(b) = BOX.captures(&prompt) {
        prompt = b[1].to_string();
    }

    let mut title = title.unwrap_or_else(|| match HEADING.captures(&prompt) {
        Some(h) => h[1].replace(['*', '`'], "").trim().to_string(),
        None => file_stem.to_string(),
    });
    if title.chars().count() > 90 {
        title = title.chars().take(88).collect::<String>() + "…";
    }

    agent = agent.map(|a| normalize_agent(&a).to_string());

    PromptMeta { title, model, effort, cwd, agent, orchestra, prompt }
}

#[cfg(test)]
mod agent_tests {
    use super::normalize_agent;

    #[test]
    fn prompt_file_agent_names() {
        assert_eq!(normalize_agent("antigravity"), "antigravity");
        assert_eq!(normalize_agent("agy"), "antigravity");
        assert_eq!(normalize_agent("Gemini (Antigravity)"), "antigravity");
        assert_eq!(normalize_agent("claude"), "claude");
        assert_eq!(normalize_agent("Claude Code"), "claude");
        assert_eq!(normalize_agent("codex"), "codex");
        assert_eq!(normalize_agent("gpt"), "codex");
    }
}
