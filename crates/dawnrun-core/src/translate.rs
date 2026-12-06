//! Translating prompt text into English before it reaches the job's agent.
//!
//! The window offers two actions on a waiting job's prompt:
//! - **Whole prompt:** the user's prompt (often dictated in Turkish) is translated into English.
//! - **Addition:** a short note the user wants to add is translated and appended below the prompt
//!   as its own block, so the original text stays as it was.
//!
//! A small model does the work (Codex Luna, Claude Haiku or a small Gemini of Antigravity, whichever has
//! the most quota left). This module
//! holds the pure parts: the instruction text, cleaning the reply, the appended block, and picking the agent.

use crate::defaults::{antigravity_default_family, antigravity_slug, AgyFamily};

/// What is being translated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Whole,
    Addition,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "whole" => Some(Mode::Whole),
            "addition" => Some(Mode::Addition),
            _ => None,
        }
    }
}

/// How much of the prompt goes along as context when translating an addition.
const CONTEXT_CHARS: usize = 4000;

/// The full request sent to the translating model.
pub fn request(mode: Mode, text: &str, prompt_context: &str) -> String {
    let rules = "Rules:\n\
- Output ONLY the English text. No preface, no notes, no quotes, no code fences around the whole reply.\n\
- Keep the meaning exactly. Do not add, drop, or soften anything.\n\
- Keep file paths, URLs, code, commands, identifiers, product and brand names, numbers and units unchanged.\n\
- Keep the Markdown structure (headings, lists, code blocks).\n\
- Write it as clear instructions for an AI coding agent.\n\
- If the text is already English, return it unchanged.\n";
    match mode {
        Mode::Whole => format!(
            "Translate the following task prompt for an AI coding agent into English.\n\n{rules}\n<<<PROMPT\n{}\nPROMPT>>>",
            text.trim()
        ),
        Mode::Addition => {
            let ctx: String = prompt_context.trim().chars().take(CONTEXT_CHARS).collect();
            format!(
                "The user wants to add the notes below to an existing task prompt for an AI coding agent. \
Translate the notes into English. Use the prompt only to pick the right terms; do not repeat or rewrite it. \
Write the result as a short list of instructions (\"- …\") unless it is a single sentence.\n\n{rules}\n\
<<<EXISTING PROMPT (context only, excerpt)\n{ctx}\nEXISTING PROMPT>>>\n\n<<<NOTES\n{}\nNOTES>>>",
                text.trim()
            )
        }
    }
}

/// Removes what small models sometimes wrap around the answer: a code fence around everything,
/// the delimiters from the request, a leading "Here is the translation:" line.
pub fn clean(reply: &str) -> String {
    let mut s = reply.trim().to_string();
    for tag in ["<<<PROMPT", "PROMPT>>>", "<<<NOTES", "NOTES>>>"] {
        s = s.replace(tag, "");
    }
    let mut s = s.trim().to_string();
    if s.starts_with("```") && s.ends_with("```") && s.len() >= 6 {
        let inner = &s[3..s.len() - 3];
        // drop the fence's language tag line ("```markdown")
        let inner = match inner.split_once('\n') {
            Some((first, rest)) if !first.trim().contains(' ') => rest,
            _ => inner,
        };
        s = inner.trim().to_string();
    }
    if let Some((first, rest)) = s.split_once('\n') {
        let f = first.trim().to_lowercase();
        if (f.starts_with("here is") || f.starts_with("here's") || f.starts_with("translation")) && f.ends_with(':') {
            s = rest.trim().to_string();
        }
    }
    s
}

/// The block appended below the prompt. `stamp` is shown to the agent ("30.11.2026 14:20").
pub fn addition_block(text: &str, stamp: &str) -> String {
    format!(
        "---\n\n## ★ Additional instructions from the user ({stamp})\n\n\
These were added after the prompt above. Where they conflict with it, follow these.\n\n{}\n",
        text.trim()
    )
}

/// `prompt` with `block` appended after one blank line.
pub fn append(prompt: &str, block: &str) -> String {
    let mut s = prompt.trim_end().to_string();
    if !s.is_empty() {
        s.push_str("\n\n");
    }
    s.push_str(block.trim());
    s.push('\n');
    s
}

/// Which agent translates: the one with more of its 5-hour window left. Candidates are given in a fixed
/// order (`name`, left): `None` means the agent is not available; `Some(None)` is an unknown quota, which
/// counts as 50 % left. An agent at or below 1 % left is skipped. Ties go to Claude Haiku (no Codex window
/// to start), then keep the given order. Returns the agent names in the order to try.
pub fn pick(candidates: &[(&'static str, Option<Option<f64>>)]) -> Vec<&'static str> {
    let mut c: Vec<(&'static str, f64)> = candidates.iter().filter_map(|(name, left)| left.map(|l| (*name, l.unwrap_or(50.0)))).collect();
    c.retain(|(_, s)| *s > 1.0);
    // stable sort: equal scores keep the given order after Claude
    c.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| (a.0 != "claude").cmp(&(b.0 != "claude"))));
    c.into_iter().map(|(a, _)| a).collect()
}

/// The small model to use from a Codex model list (newest first): the first "luna" model.
pub fn codex_small_model<'a>(ids: impl IntoIterator<Item = &'a str>) -> Option<String> {
    ids.into_iter().find(|id| id.to_lowercase().contains("luna")).map(str::to_string)
}

/// The cheap Gemini family for Antigravity: one whose id contains "flash" or "lite" when there is one,
/// else the default Gemini family. Never an Orchestrator or a Claude/GPT model.
pub fn antigravity_small_family(fams: &[AgyFamily]) -> Option<AgyFamily> {
    let gemini = |f: &&AgyFamily| f.id.starts_with("gemini-") && !f.id.contains("orchestrator") && !f.efforts.is_empty();
    fams.iter()
        .filter(gemini)
        .find(|f| {
            let id = f.id.to_lowercase();
            id.contains("flash") || id.contains("lite")
        })
        .cloned()
        .or_else(|| antigravity_default_family(fams).and_then(|id| fams.iter().find(|f| f.id == id).cloned()))
}

/// The slug and the display name ("Antigravity Gemini 4 Neon (Low)") to translate with, at the lowest effort.
pub fn antigravity_small_model(fams: &[AgyFamily]) -> Option<(String, String)> {
    let f = antigravity_small_family(fams)?;
    let (slug, effort) = antigravity_slug(fams, &f.id, Some("low"));
    let name = match effort {
        Some(e) => {
            let mut c = e.chars();
            let cap: String = c.next().map(|x| x.to_uppercase().chain(c).collect()).unwrap_or_default();
            format!("Antigravity {} ({cap})", f.name)
        }
        None => format!("Antigravity {}", f.name),
    };
    Some((slug, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_whole_contains_text_and_rules() {
        let r = request(Mode::Whole, "  Uygulamanın renklerini değiştir  ", "");
        assert!(r.contains("<<<PROMPT\nUygulamanın renklerini değiştir\nPROMPT>>>"));
        assert!(r.contains("Output ONLY the English text"));
    }

    #[test]
    fn request_addition_has_context_excerpt() {
        let long = "x".repeat(10_000);
        let r = request(Mode::Addition, "eklerdeki renkleri kullan", &long);
        assert!(r.contains("<<<NOTES\neklerdeki renkleri kullan\nNOTES>>>"));
        assert!(r.contains(&"x".repeat(CONTEXT_CHARS)));
        assert!(!r.contains(&"x".repeat(CONTEXT_CHARS + 1)));
    }

    #[test]
    fn clean_strips_fences_tags_and_preface() {
        assert_eq!(clean("```markdown\n- Use the colors\n```"), "- Use the colors");
        assert_eq!(clean("```\nUse the colors\n```"), "Use the colors");
        assert_eq!(clean("Here is the translation:\n- Use the colors"), "- Use the colors");
        assert_eq!(clean("<<<NOTES\n- Use the colors\nNOTES>>>"), "- Use the colors");
        assert_eq!(clean("  plain  "), "plain");
        // a fence inside the text stays
        assert_eq!(clean("Run:\n```\nnpm test\n```"), "Run:\n```\nnpm test\n```");
    }

    #[test]
    fn append_adds_block_after_blank_line() {
        let b = addition_block("- Use the palette in the attachments", "30.11.2026 14:20");
        let out = append("# Task\n\nBuild it.\n\n\n", &b);
        assert!(out.starts_with("# Task\n\nBuild it.\n\n---\n\n## ★ Additional instructions from the user (30.11.2026 14:20)"));
        assert!(out.ends_with("- Use the palette in the attachments\n"));
        assert!(out.contains("follow these"));
    }

    #[test]
    fn pick_prefers_more_quota_left() {
        let p = |cx, cl, ag| pick(&[("codex", cx), ("claude", cl), ("antigravity", ag)]);
        assert_eq!(p(Some(Some(80.0)), Some(Some(20.0)), None), vec!["codex", "claude"]);
        assert_eq!(p(Some(Some(10.0)), Some(Some(60.0)), None), vec!["claude", "codex"]);
        assert_eq!(p(Some(Some(50.0)), Some(Some(50.0)), None), vec!["claude", "codex"]);
        assert_eq!(p(None, Some(Some(5.0)), None), vec!["claude"]);
        assert_eq!(p(Some(Some(0.5)), Some(Some(30.0)), None), vec!["claude"]);
        assert_eq!(p(Some(None), None, None), vec!["codex"]);
        assert!(p(None, None, None).is_empty());
        // three candidates
        assert_eq!(p(Some(Some(40.0)), Some(Some(30.0)), Some(Some(90.0))), vec!["antigravity", "codex", "claude"]);
        assert_eq!(p(Some(Some(50.0)), Some(Some(50.0)), Some(Some(50.0))), vec!["claude", "codex", "antigravity"]);
        assert_eq!(p(Some(Some(70.0)), None, Some(Some(70.0))), vec!["codex", "antigravity"]);
        assert_eq!(p(None, None, Some(Some(1.0))), Vec::<&str>::new());
    }

    fn fam(id: &str, name: &str, efforts: &[&str]) -> AgyFamily {
        AgyFamily { id: id.into(), name: name.into(), efforts: efforts.iter().map(|e| e.to_string()).collect() }
    }

    #[test]
    fn antigravity_small_model_is_cheapest_gemini_at_low() {
        let fams = vec![
            fam("claude-opus-5-5", "Claude Opus 5.5", &["low", "high"]),
            fam("gemini-4-orchestrator-neon", "Orchestrator (Neon)", &[]),
            fam("gemini-4-neon", "Gemini 4 Neon", &["low", "medium", "high"]),
            fam("gemini-4-hydrogen", "Gemini 4 Hydrogen", &["medium", "high"]),
        ];
        assert_eq!(antigravity_small_model(&fams), Some(("gemini-4-neon-low".into(), "Antigravity Gemini 4 Neon (Low)".into())));
        let mut with_flash = fams.clone();
        with_flash.push(fam("gemini-4-flash", "Gemini 4 Flash", &["low", "high"]));
        assert_eq!(antigravity_small_model(&with_flash).map(|x| x.0), Some("gemini-4-flash-low".into()));
        let only_third = vec![fam("claude-opus-5-5", "Claude Opus 5.5", &["low"])];
        assert_eq!(antigravity_small_model(&only_third), None);
    }

    #[test]
    fn small_codex_model_is_first_luna() {
        let ids = ["gpt-6.2-sol", "gpt-6-luna", "gpt-5.6-luna"];
        assert_eq!(codex_small_model(ids), Some("gpt-6-luna".into()));
        assert_eq!(codex_small_model(["gpt-6.2-sol"]), None);
    }
}
