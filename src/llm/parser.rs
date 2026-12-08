//! LLM prompt block parser: extracts positive/negative prompts from
//! fenced code blocks in LLM chat markdown output.

/// Extracted prompt blocks from an LLM markdown response.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractedPrompts {
    pub positive: Option<String>,
    pub negative: Option<String>,
}

impl ExtractedPrompts {
    pub fn is_empty(&self) -> bool {
        self.positive.is_none() && self.negative.is_none()
    }
}

/// Whether the (trimmed) text is predominantly ASCII/English characters.
/// Used as a heuristic to detect prompt code blocks that were not tagged
/// with an explicit language identifier.
fn is_purely_english_enough(text: &str) -> bool {
    let mut total = 0usize;
    let mut ascii = 0usize;
    for ch in text.chars() {
        if ch.is_whitespace() {
            continue;
        }
        total += 1;
        if ch.is_ascii() {
            ascii += 1;
        }
    }
    total > 0 && ascii * 10 >= total * 6
}

/// Scans fenced code blocks (```lang ... ```) in `markdown` and extracts
/// positive / negative prompt blocks.
///
/// Language tag matching is case-insensitive (after trimming):
/// - `"prompt"`, `"positive"`, `"pos"`, `"positive_prompt"`, `"english"` -> positive
/// - `"negative"`, `"neg"`, `"negative_prompt"` -> negative
///
/// The LAST non-empty tagged match wins (multi-step refinements pick the
/// final prompt). Falls back to the last untagged / `"text"` / `"txt"`
/// block that is predominantly ASCII if no explicit positive tag was found.
pub fn extract_prompt_blocks(markdown: &str) -> ExtractedPrompts {
    let mut result = ExtractedPrompts::default();
    let mut fallback_positive: Option<String> = None;

    let mut open: Option<(String, Vec<String>)> = None; // (tag, lines)

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            match open.take() {
                None => {
                    // Opening fence: rest is the language tag (may be empty).
                    open = Some((rest.trim().to_lowercase(), Vec::new()));
                }
                Some((_tag, lines)) => {
                    // Closing fence.
                    let tag = _tag;
                    let content = lines.join("\n").trim().to_string();
                    if content.is_empty() {
                        continue;
                    }
                    match tag.as_str() {
                        "prompt" | "positive" | "pos" | "positive_prompt" | "english" => {
                            result.positive = Some(content);
                        }
                        "negative" | "neg" | "negative_prompt" => {
                            result.negative = Some(content);
                        }
                        "" | "text" | "txt" => {
                            if is_purely_english_enough(&content) {
                                fallback_positive = Some(content);
                            }
                        }
                        _ => {}
                    }
                }
            }
            continue;
        }
        if let Some((_tag, lines)) = open.as_mut() {
            lines.push(line.to_string());
        }
    }

    // Unclosed fence at EOF: treat its content as a block.
    if let Some((tag, lines)) = open.take() {
        let content = lines.join("\n").trim().to_string();
        if !content.is_empty() {
            match tag.as_str() {
                "prompt" | "positive" | "pos" | "positive_prompt" | "english" => {
                    result.positive = Some(content);
                }
                "negative" | "neg" | "negative_prompt" => {
                    result.negative = Some(content);
                }
                "" | "text" | "txt" => {
                    if is_purely_english_enough(&content) {
                        fallback_positive = Some(content);
                    }
                }
                _ => {}
            }
        }
    }

    if result.positive.is_none() {
        result.positive = fallback_positive;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_positive_and_negative_blocks() {
        let md = "\
Here are your prompts:

```prompt
a cozy cabin in the woods, warm lantern light
```

```negative
blurry, low quality, text watermark
```
";
        let out = extract_prompt_blocks(md);
        assert_eq!(
            out.positive.as_deref(),
            Some("a cozy cabin in the woods, warm lantern light")
        );
        assert_eq!(
            out.negative.as_deref(),
            Some("blurry, low quality, text watermark")
        );
        assert!(!out.is_empty());
    }

    #[test]
    fn extract_picks_last_prompt_block_on_refinement() {
        let md = "\
```prompt
first draft prompt
```

some explanation...

```prompt
refined: detailed first draft prompt with extra style
```
";
        let out = extract_prompt_blocks(md);
        assert_eq!(
            out.positive.as_deref(),
            Some("refined: detailed first draft prompt with extra style")
        );
    }

    #[test]
    fn extract_fallback_plain_english_code_block() {
        let md = "\
```
a cinematic portrait of a robot, dramatic lighting
```
";
        let out = extract_prompt_blocks(md);
        assert_eq!(
            out.positive.as_deref(),
            Some("a cinematic portrait of a robot, dramatic lighting")
        );
    }

    #[test]
    fn extract_ignores_japanese_only_plain_block() {
        let md = "\
```
夕暮れの山並みの絵
```
";
        let out = extract_prompt_blocks(md);
        assert!(out.is_empty());
    }
}