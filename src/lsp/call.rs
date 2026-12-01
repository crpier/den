//! The single-line callable subset of LSP snippets used by Rust completion.
use crate::editing::CallTemplate;
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn expand(source: &str, signature: Option<String>) -> Option<(String, CallTemplate)> {
    let mut rest = source;
    let mut replacement = String::new();
    let mut slots = Vec::new();
    let mut exit = None;
    while let Some(ch) = take(&mut rest) {
        if ch == '\\' {
            replacement.push(escaped(&mut rest)?);
        } else if ch == '$' {
            let braced = rest.starts_with('{');
            if braced {
                rest = &rest[1..];
            }
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            let index = rest[..digits].parse::<usize>().ok()?;
            rest = &rest[digits..];
            if index > 8 {
                return None;
            }
            let start = replacement.len();
            if braced {
                if let Some(body) = rest.strip_prefix(':') {
                    rest = body;
                    loop {
                        match take(&mut rest)? {
                            '}' => break,
                            '\\' => replacement.push(escaped(&mut rest)?),
                            '$' | '{' => return None, // No nested placeholders or variables.
                            ch => replacement.push(ch),
                        }
                    }
                } else {
                    rest = rest.strip_prefix('}')?;
                }
            }
            if index == 0 {
                if start != replacement.len() || exit.replace(start).is_some() {
                    return None;
                }
            } else {
                slots.push((index, start..replacement.len()));
                if slots.len() > 8 {
                    return None;
                }
            }
        } else {
            replacement.push(ch);
        }
    }
    let end = replacement
        .trim_end()
        .trim_end_matches(';')
        .trim_end()
        .len();
    let closer = end.checked_sub(1)?;
    let close = char::from(replacement.as_bytes()[closer]);
    let open = match close {
        ')' => '(',
        ']' => '[',
        '}' => '{',
        _ => return None,
    };
    let opening = replacement.find(open)?;
    if opening == 0 {
        return None;
    }
    let boundaries: Vec<_> = replacement
        .grapheme_indices(true)
        .map(|(index, _)| index)
        .chain([replacement.len()])
        .collect();
    let mut previous_end = opening + 1;
    let mut arguments = Vec::with_capacity(slots.len());
    for (expected, (index, slot)) in (1..).zip(slots) {
        if index != expected
            || slot.start < previous_end
            || slot.end > closer
            || boundaries.binary_search(&slot.start).is_err()
            || boundaries.binary_search(&slot.end).is_err()
        {
            return None;
        }
        previous_end = slot.end;
        arguments.push(slot);
    }
    let exit = exit.unwrap_or(replacement.len());
    if exit < previous_end || boundaries.binary_search(&exit).is_err() {
        return None;
    }
    // Calls with arguments leave the delimiter on the final Tab. A no-argument
    // snippet may deliberately put the initial cursor inside the call (print!).
    let exit = if arguments.is_empty() {
        exit
    } else {
        exit.max(end)
    };
    Some((
        replacement,
        CallTemplate {
            arguments,
            exit,
            signature,
        },
    ))
}

fn take(rest: &mut &str) -> Option<char> {
    let ch = rest.chars().next()?;
    *rest = &rest[ch.len_utf8()..];
    Some(ch)
}

fn escaped(rest: &mut &str) -> Option<char> {
    let ch = take(rest)?;
    matches!(ch, '\\' | '$' | '}').then_some(ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callable_subset_expands_arguments_and_rejects_ambiguous_snippets() {
        let (text, call) = expand("push(${1:value});$0", None).unwrap();
        assert_eq!(text, "push(value);");
        assert_eq!(call.arguments.len(), 1);
        assert_eq!(call.arguments[0], 5..10);
        assert_eq!(call.exit, 12);
        let (text, call) = expand("join(${1:世界}, ${2:sep})$0", None).unwrap();
        assert_eq!(text, "join(世界, sep)");
        assert_eq!(call.arguments, [5..11, 13..16]);
        assert_eq!(expand("print!($0)", None).unwrap().1.exit, 7);
        for unsupported in [
            "let ${1:name} = $0;",
            "f(${1:a}, $1)",
            "f(${1|a,b|})",
            "f(${1:${2:value}})",
            "f($NAME)",
            "f($2, $1)",
        ] {
            assert!(expand(unsupported, None).is_none(), "{unsupported}");
        }
    }
}
