//! PCRE2's safe Rust wrapper does not expose match contexts or callouts. Keep
//! the interpreter, resource limits, and cancellation behind this small adapter.
#![allow(unsafe_code, reason = "PCRE2 cancellation requires an FFI callout")]

use pcre2_sys::*;
use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const MAX_MATCHES: usize = 250_000;

// The callback doesn't read the PCRE2 callout block; only the user-data pointer.
unsafe extern "C" {
    fn pcre2_set_callout_8(
        context: *mut pcre2_match_context_8,
        callback: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32>,
        data: *mut c_void,
    ) -> i32;
}

struct Budget<'a> {
    canceled: &'a AtomicBool,
    deadline: Instant,
}

impl Budget<'_> {
    fn expired(&self) -> bool {
        self.canceled.load(Ordering::Relaxed) || Instant::now() >= self.deadline
    }

    fn error(&self) -> String {
        if self.canceled.load(Ordering::Relaxed) {
            "Search canceled".into()
        } else {
            "Search exceeded time limit".into()
        }
    }
}

unsafe extern "C" fn callout(_: *mut c_void, data: *mut c_void) -> i32 {
    // SAFETY: with_matcher registers a pointer to its live, immutable Budget.
    if unsafe { &*data.cast::<Budget<'_>>() }.expired() {
        PCRE2_ERROR_CALLOUT
    } else {
        0
    }
}

struct Matcher {
    code: *mut pcre2_code_8,
    context: *mut pcre2_match_context_8,
    data: *mut pcre2_match_data_8,
}

impl Drop for Matcher {
    fn drop(&mut self) {
        // SAFETY: These are exclusively owned PCRE2 allocations (or null).
        unsafe {
            pcre2_match_data_free_8(self.data);
            pcre2_match_context_free_8(self.context);
            pcre2_code_free_8(self.code);
        }
    }
}

fn error_message(code: i32) -> String {
    let mut bytes = [0; 256];
    // SAFETY: PCRE2 may write at most the provided length into this buffer.
    let len = unsafe { pcre2_get_error_message_8(code, bytes.as_mut_ptr(), bytes.len()) };
    if len < 0 {
        format!("PCRE2 error {code}")
    } else {
        String::from_utf8_lossy(&bytes[..len as usize]).into_owned()
    }
}

fn with_matcher<T>(
    pattern: &str,
    canceled: &AtomicBool,
    options: u32,
    run: impl FnOnce(&Matcher, &Budget<'_>) -> Result<T, String>,
) -> Result<T, String> {
    let budget = Budget {
        canceled,
        deadline: Instant::now() + Duration::from_millis(750),
    };
    let mut code_error = 0;
    let mut error_at = 0;
    // Use a prefix to select LF/CRLF/CR by default without interfering with
    // user-supplied start-of-pattern options. Remove it from error offsets.
    const PREFIX: &str = "(*ANYCRLF)";
    let source = format!("{PREFIX}{pattern}");
    let mut matcher = Matcher {
        // SAFETY: source and error outputs are live for this call. Null selects
        // the default compile context. Matcher frees the returned code or null.
        code: unsafe {
            pcre2_compile_8(
                source.as_ptr(),
                source.len(),
                PCRE2_UTF | PCRE2_UCP | options | PCRE2_AUTO_CALLOUT | PCRE2_NEVER_BACKSLASH_C,
                &mut code_error,
                &mut error_at,
                null_mut(),
            )
        },
        context: null_mut(),
        data: null_mut(),
    };
    if matcher.code.is_null() {
        return Err(format!(
            "Invalid pattern at byte {}: {}",
            error_at.saturating_sub(PREFIX.len()),
            error_message(code_error)
        ));
    }
    // SAFETY: the default allocator is valid with a null general context.
    unsafe {
        matcher.context = pcre2_match_context_create_8(null_mut());
        matcher.data = pcre2_match_data_create_8(1, null_mut());
    }
    if matcher.context.is_null() || matcher.data.is_null() {
        return Err("Cannot allocate search state".into());
    }
    // SAFETY: this match context does not escape the function. The immutable
    // budget outlives it, and callbacks run synchronously on this thread.
    unsafe {
        pcre2_set_match_limit_8(matcher.context, 100_000);
        pcre2_set_depth_limit_8(matcher.context, 1_000);
        pcre2_set_heap_limit_8(matcher.context, 8 * 1024);
        pcre2_set_callout_8(
            matcher.context,
            Some(callout),
            (&raw const budget).cast_mut().cast(),
        );
    }
    run(&matcher, &budget)
}

/// Compile once, sharing one resource budget across the entire candidate list.
pub(in crate::workspace) fn filter<'a>(
    pattern: &str,
    texts: impl Iterator<Item = &'a str>,
    canceled: &AtomicBool,
) -> Result<Vec<usize>, String> {
    with_matcher(
        pattern,
        canceled,
        PCRE2_DOLLAR_ENDONLY,
        |matcher, budget| {
            let mut matches = Vec::new();
            for (index, text) in texts.enumerate() {
                if budget.expired() {
                    return Err(budget.error());
                }
                // SAFETY: valid UTF-8 input and live handles, with a boundary at offset zero.
                let rc = unsafe {
                    pcre2_match_8(
                        matcher.code,
                        text.as_ptr(),
                        text.len(),
                        0,
                        PCRE2_NO_UTF_CHECK,
                        matcher.data,
                        matcher.context,
                    )
                };
                if rc >= 0 {
                    matches.push(index);
                } else if rc != PCRE2_ERROR_NOMATCH {
                    return Err(if budget.expired() {
                        budget.error()
                    } else {
                        format!("Regex filter failed: {}", error_message(rc))
                    });
                }
            }
            if budget.expired() {
                return Err(budget.error());
            }
            Ok(matches)
        },
    )
}

pub(in crate::workspace) fn match_ranges(
    pattern: &str,
    text: &str,
    canceled: &AtomicBool,
) -> Result<Vec<std::ops::Range<usize>>, String> {
    regex_ranges(pattern, text, canceled, false)
}

pub(super) fn regex_ranges(
    pattern: &str,
    text: &str,
    canceled: &AtomicBool,
    insensitive: bool,
) -> Result<Vec<std::ops::Range<usize>>, String> {
    let options = PCRE2_MULTILINE | if insensitive { PCRE2_CASELESS } else { 0 };
    with_matcher(pattern, canceled, options, |matcher, budget| {
        let mut ranges = Vec::new();
        scan(matcher, budget, text, 0, MAX_MATCHES, false, &mut ranges)?;
        Ok(ranges)
    })
}

/// Each logical line is its own subject, sharing a compiled regex and budget.
pub(super) fn line_ranges(
    pattern: &str,
    text: &str,
    canceled: &AtomicBool,
    global: bool,
    insensitive: bool,
    limit: usize,
) -> Result<Vec<std::ops::Range<usize>>, String> {
    let options = PCRE2_DOLLAR_ENDONLY | if insensitive { PCRE2_CASELESS } else { 0 };
    with_matcher(pattern, canceled, options, |matcher, budget| {
        let mut base = 0;
        let mut ranges = Vec::new();
        for row in text.split('\n') {
            let line = row
                .strip_suffix('\r')
                .filter(|_| base + row.len() < text.len())
                .unwrap_or(row);
            scan(matcher, budget, line, base, limit, !global, &mut ranges)?;
            base += row.len() + 1;
        }
        Ok(ranges)
    })
}

fn scan(
    matcher: &Matcher,
    budget: &Budget<'_>,
    text: &str,
    base: usize,
    limit: usize,
    first_only: bool,
    ranges: &mut Vec<std::ops::Range<usize>>,
) -> Result<(), String> {
    let mut offset = 0;
    let mut after_empty = false;
    loop {
        if budget.expired() {
            return Err(budget.error());
        }
        // SAFETY: subject is valid UTF-8, offset is a character boundary, and
        // all PCRE2 handles were checked. No per-match UTF-8 rescanning is needed.
        let rc = unsafe {
            pcre2_match_8(
                matcher.code,
                text.as_ptr(),
                text.len(),
                offset,
                PCRE2_NO_UTF_CHECK
                    | if after_empty {
                        PCRE2_ANCHORED | PCRE2_NOTEMPTY_ATSTART
                    } else {
                        0
                    },
                matcher.data,
                matcher.context,
            )
        };
        if rc == PCRE2_ERROR_CALLOUT && budget.expired() {
            return Err(budget.error());
        }
        if rc == PCRE2_ERROR_NOMATCH {
            if !after_empty {
                break;
            }
            let Some(next) = text[offset..].chars().next() else {
                break;
            };
            offset += next.len_utf8();
            after_empty = false;
            continue;
        }
        if rc < 0 {
            return Err(format!("Search failed: {}", error_message(rc)));
        }
        // SAFETY: a successful match initializes both elements of group zero,
        // including when rc is 0 (additional captures were discarded).
        let (start, end) = unsafe {
            let v = pcre2_get_ovector_pointer_8(matcher.data);
            (*v, *v.add(1))
        };
        if start < offset
            || end < start
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            return Err("Search produced an invalid match range".into());
        }
        if let Some(last) = ranges.last_mut().filter(|last| last.start == base + start) {
            last.end = base + end;
        } else {
            if ranges.len() == limit {
                return Err(if limit == MAX_MATCHES {
                    "Search exceeded 250,000 matches".into()
                } else {
                    format!("Substitute limited to {limit} matches; narrow the range or pattern")
                });
            }
            ranges.push(base + start..base + end);
        }
        if first_only {
            break;
        }
        // After an empty match, let an anchored, nonempty alternative at
        // that offset consume text before advancing to the next scalar.
        offset = end;
        after_empty = start == end;
    }
    if budget.expired() {
        return Err(budget.error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_and_backtracking_limits_are_enforced() {
        let canceled = AtomicBool::new(true);
        assert_eq!(
            match_ranges("a", "a", &canceled).unwrap_err(),
            "Search canceled"
        );
        canceled.store(false, Ordering::Relaxed);
        let error = match_ranges(
            "(*NO_AUTO_POSSESS)(a+)+$",
            &format!("{}!", "a".repeat(40)),
            &canceled,
        )
        .unwrap_err();
        assert!(error.contains("limit"), "{error}");
    }
}
