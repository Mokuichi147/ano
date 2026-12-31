//! The tags in a reply that is read aloud, which tell the voice how to say
//! it (`[cheerful, energetic]`, `<whisper>…</whisper>`). The voice gets them;
//! the reader does not see them. A conversation held aloud can be read in
//! any of the UIs, so all of them take the tags out.

/// How it is said, from there on, and the sounds made at one place. Only
/// those the agent is told of (src/interface/web/voice-tags.txt): anything
/// else in brackets is part of the text.
const BRACKETED: [&str; 25] = [
    "warm, smiling tone",
    "cheerful, energetic",
    "amused, smiling tone",
    "playful, teasing",
    "gentle, reassuring",
    "calm, measured narration",
    "shy, hesitant",
    "startled, breathy",
    "gentle, concerned",
    "stern",
    "sad, subdued",
    "relieved",
    "skeptical",
    "tense",
    "confused, hesitant",
    "sulky",
    "brief pause",
    "pause",
    "long pause",
    "soft inhalation",
    "soft exhale",
    "soft breathy giggle",
    "soft breathy chuckle",
    "soft breathy sigh",
    "sharp gasp",
];

/// Those around the words they change.
const SCOPES: [&str; 7] = [
    "whisper", "soft", "slow", "fast", "forceful", "emphasis", "stress",
];

/// `text` as the reader sees it, without the tags. Code stays as it is.
pub fn hidden(text: &str) -> String {
    without_tags(text, false)
}

/// The same for a reply still coming: what may become a tag at its end is
/// left out until it is known.
pub fn hidden_so_far(text: &str) -> String {
    without_tags(text, true)
}

fn without_tags(text: &str, more_comes: bool) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['[', '<', '`', '~']) {
        shown.push_str(&rest[..at]);
        rest = &rest[at..];
        let length = if rest.starts_with(['`', '~']) {
            let length = code(rest, shown.is_empty() || shown.ends_with('\n'));
            shown.push_str(&rest[..length]);
            length
        } else if let Some(length) = tag(rest) {
            // The spaces on both sides of it would add up.
            let after = &rest[length..];
            let spaces = if shown.is_empty() {
                after.len() - after.trim_start().len()
            } else if shown.ends_with(char::is_whitespace) {
                after.len() - after.trim_start_matches(' ').len()
            } else {
                0
            };
            length + spaces
        } else if more_comes && all_tags().any(|tag| tag.starts_with(rest)) {
            return shown;
        } else {
            shown.push_str(&rest[..1]);
            1
        };
        rest = &rest[length..];
    }
    shown.push_str(rest);
    shown
}

/// How much of `text`, which begins with a backtick or a tilde, is code; the
/// marks alone when they begin none.
fn code(text: &str, line_start: bool) -> usize {
    let mark = &text[..1];
    let run = |text: &str| text.len() - text.trim_start_matches(mark).len();
    let marks = run(text);
    let fence = line_start && marks >= 3;
    if mark == "~" && !fence {
        return marks;
    }
    // Code within a line does not go on past its paragraph.
    let text = match text.find("\n\n") {
        Some(end) if !fence => &text[..end],
        _ => text,
    };
    let mut at = marks;
    while let Some(next) = text[at..].find(mark) {
        at += next;
        let closing = run(&text[at..]);
        let closes = if fence {
            closing >= marks && text[..at].ends_with('\n')
        } else {
            closing == marks
        };
        at += closing;
        if closes {
            return at;
        }
    }
    // A block that is not closed goes on to the end.
    if fence {
        text.len()
    } else {
        marks
    }
}

/// The length of the tag `text` begins with.
fn tag(text: &str) -> Option<usize> {
    let tag = all_tags().find(|tag| text.starts_with(tag.as_str()))?;
    // `[pause](https://…)` is a link.
    let link = tag.starts_with('[') && text[tag.len()..].starts_with('(');
    (!link).then_some(tag.len())
}

fn all_tags() -> impl Iterator<Item = String> {
    let bracketed = BRACKETED.iter().map(|tag| format!("[{tag}]"));
    let scopes = SCOPES
        .iter()
        .flat_map(|tag| [format!("<{tag}>"), format!("</{tag}>")]);
    bracketed.chain(scopes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reader_sees_no_tags() {
        for (text, shown) in [
            (
                "[cheerful, energetic]やったあ！[soft breathy giggle]ねえ、<whisper>秘密だよ。</whisper>",
                "やったあ！ねえ、秘密だよ。",
            ),
            ("[stern]\nだめです。", "だめです。"),
            ("Well, [pause] yes.", "Well, yes."),
            ("一つ目。\n[relieved] 二つ目。", "一つ目。\n二つ目。"),
            ("終わり。[soft breathy sigh]", "終わり。"),
        ] {
            assert_eq!(hidden(text), shown);
        }
    }

    #[test]
    fn what_is_no_tag_stays() {
        for text in [
            "[注1] と [x] と `a[pause]`",
            "[pause](https://example.com/) を開く",
            "a < b ~ c <b>",
            "```\n[pause]\n<fast>\n```",
            "~~~\n[pause]\n```\n<fast>\n~~~\n",
            "```\n[pause] 閉じていない",
            "``a ` [pause]``",
        ] {
            assert_eq!(hidden(text), text);
        }
        assert_eq!(hidden("`閉じない [pause]あ"), "`閉じない あ");
        assert_eq!(
            hidden("` は記号。\n\n[pause]次の `"),
            "` は記号。\n\n次の `"
        );
    }

    #[test]
    fn a_tag_on_its_way_does_not_flash() {
        let text = "[sad, subdued]ごめんね。[soft breathy sigh]<whisper>またね。</whisper>";
        let shown = hidden(text);
        for (end, _) in text.char_indices() {
            let so_far = hidden_so_far(&text[..end]);
            assert!(shown.starts_with(&so_far), "{so_far}");
        }
        // It was no tag.
        assert_eq!(hidden_so_far("[so"), "");
        assert_eq!(hidden_so_far("[sofa"), "[sofa");
        assert_eq!(hidden("[so"), "[so");
    }

    /// The tags the agent is told of are those taken out.
    #[test]
    fn the_agent_is_told_of_the_same_tags() {
        let told = include_str!("../../src/interface/web/voice-tags.txt");
        for tag in all_tags() {
            assert!(told.contains(&tag), "{tag}");
        }
        let left = hidden(told);
        assert!(!left.contains(['[', '<']), "{left}");
    }
}
