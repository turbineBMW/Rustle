//! Subjects as the message list shows them: the reply prefixes and the
//! mailing-list tag that open most threaded mail are noise in a narrow column,
//! where they push the words that tell one message from the next out of
//! sight. The reader keeps the subject as sent.

/// Reply prefixes in the languages mail clients most often write them.
/// Forwards keep their `Fwd:`, which says something about the message.
const REPLY_PREFIXES: &[&str] = &["re", "aw", "sv", "vs", "antw", "odp", "ynt", "回复", "答复"];

/// A subject split for the list: the tag of the list or project it came
/// through, if it opened with one, and the rest.
#[derive(Debug, PartialEq, Eq)]
pub struct ListSubject {
    /// `FieldHook` from `[Liftwerx-Solutions-Inc/FieldHook]`: the last part
    /// of a path, since the owner adds little next to the sender.
    pub tag: Option<String>,
    pub text: String,
}

/// Strip leading reply prefixes and one leading `[tag]`, in any order
/// (`Re: [list] Re: hello` gives `list` and `hello`). A subject that would be
/// left empty is returned whole.
pub fn for_list(subject: &str) -> ListSubject {
    let mut rest = subject.trim();
    let mut tag = None;
    loop {
        if let Some(after) = strip_reply(rest) {
            rest = after;
        } else if let Some((name, after)) = strip_tag(rest).filter(|_| tag.is_none()) {
            tag = Some(name);
            rest = after;
        } else {
            break;
        }
    }
    if rest.is_empty() {
        return ListSubject {
            tag: None,
            text: subject.trim().to_string(),
        };
    }
    ListSubject {
        tag,
        text: rest.to_string(),
    }
}

/// `Re: x`, `RE:x`, `Re[2]: x`, `AW: x`, `回复：x` -> `x`.
fn strip_reply(subject: &str) -> Option<&str> {
    for prefix in REPLY_PREFIXES {
        // The prefixes are ASCII or have no case.
        let matches = subject
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix));
        if !matches {
            continue;
        }
        let mut rest = &subject[prefix.len()..];
        // A count some clients add: Re[2]: or Re(2):
        for (open, close) in [('[', ']'), ('(', ')')] {
            if let Some(inner) = rest.strip_prefix(open) {
                if let Some(end) = inner.find(close) {
                    if inner[..end].chars().all(|c| c.is_ascii_digit()) {
                        rest = &inner[end + close.len_utf8()..];
                    }
                }
            }
        }
        if let Some(after) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('：')) {
            return Some(after.trim_start());
        }
    }
    None
}

/// `[list] x` -> (`list`, `x`). The tag is short and has no brackets inside;
/// a subject that merely starts with a bracketed phrase of its own is longer.
fn strip_tag(subject: &str) -> Option<(String, &str)> {
    let inner = subject.strip_prefix('[')?;
    let end = inner.find(']')?;
    let name = inner[..end].trim();
    if name.is_empty() || name.contains('[') || name.chars().count() > 60 {
        return None;
    }
    let short = name.rsplit('/').next().unwrap_or(name).trim();
    let short = if short.is_empty() { name } else { short };
    Some((short.to_string(), inner[end + 1..].trim_start()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(subject: &str) -> (Option<String>, String) {
        let parsed = for_list(subject);
        (parsed.tag, parsed.text)
    }

    #[test]
    fn github_notifications_lose_the_prefix_and_keep_the_repo() {
        assert_eq!(
            split("Re: [Liftwerx-Solutions-Inc/FieldHook] refactor(projects): split (PR #998)"),
            (
                Some("FieldHook".to_string()),
                "refactor(projects): split (PR #998)".to_string()
            )
        );
    }

    #[test]
    fn prefixes_and_tags_in_any_order() {
        assert_eq!(
            split("[dev] Re: RE: Aw: hello"),
            (Some("dev".to_string()), "hello".to_string())
        );
        assert_eq!(split("Re[2]: hi"), (None, "hi".to_string()));
        assert_eq!(split("SV:hej"), (None, "hej".to_string()));
        assert_eq!(split("回复：你好"), (None, "你好".to_string()));
    }

    #[test]
    fn only_the_first_tag_goes() {
        assert_eq!(
            split("[a] [b] text"),
            (Some("a".to_string()), "[b] text".to_string())
        );
    }

    #[test]
    fn forwards_and_plain_subjects_are_kept() {
        assert_eq!(split("Fwd: invoice"), (None, "Fwd: invoice".to_string()));
        assert_eq!(split("Report"), (None, "Report".to_string()));
        assert_eq!(split("Regarding: x"), (None, "Regarding: x".to_string()));
        assert_eq!(split("Read me"), (None, "Read me".to_string()));
    }

    #[test]
    fn nothing_left_means_the_whole_subject() {
        assert_eq!(split("Re: [list]"), (None, "Re: [list]".to_string()));
        assert_eq!(split("Re:"), (None, "Re:".to_string()));
        assert_eq!(split(""), (None, String::new()));
    }
}
