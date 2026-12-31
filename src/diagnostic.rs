//! Keep control-plane errors informative without copying input into them.
//! In particular, Facet may include arbitrary values or keys in a parse error.
use facet_format::DeserializeErrorKind as Kind;
use facet_json::DeserializeError;

pub(crate) fn json(error: &DeserializeError) -> String {
    let problem = match &error.kind {
        Kind::UnexpectedChar { .. } => "unexpected character",
        Kind::UnexpectedEof { .. } => "unexpected end of input",
        Kind::InvalidUtf8 { .. } => "invalid UTF-8",
        Kind::UnexpectedToken { .. } => "unexpected token",
        Kind::TypeMismatch { .. } | Kind::ShapeMismatch { .. } => "type mismatch",
        Kind::UnknownField { .. } => "unknown field",
        Kind::UnknownVariant { .. } | Kind::NoMatchingVariant { .. } => "unknown variant",
        Kind::MissingField { .. } => "missing required field",
        Kind::DuplicateField { .. } => "duplicate field",
        Kind::NumberOutOfRange { .. } => "number out of range",
        Kind::InvalidValue { .. } => "invalid value",
        Kind::Validation { .. } => "validation failed",
        Kind::Reflect { .. } | Kind::Materialize { .. } => "schema mismatch",
        Kind::Unsupported { .. } => "unsupported input",
        Kind::Io { .. } => "read failure",
        Kind::Alloc { .. } => "allocation failure",
        _ => "JSON decode failure",
    };
    match error.span() {
        Some(span) => format!("{problem} at byte {}", span.offset),
        None => problem.to_owned(),
    }
}

/// In-process diagnostics are bounded per result. Preserve the outer
/// operation and the final cause, with visible elision at UTF-8 boundaries.
pub(crate) fn bounded(message: &str, limit: usize) -> String {
    const GAP: &str = " … [omitted] … ";
    let gap = GAP.chars().count();
    if message.chars().nth(limit).is_none() {
        return message.to_owned();
    }
    if limit < gap + 2 {
        return message.chars().take(limit).collect();
    }
    let head = (limit - gap) / 2;
    let tail = limit - gap - head;
    let start = message.char_indices().nth(head).unwrap().0;
    let end = message.char_indices().nth_back(tail - 1).unwrap().0;
    format!("{}{GAP}{}", &message[..start], &message[end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_short_errors_and_both_ends_of_long_unicode_causes() {
        for limit in [480, 512] {
            let exact = "ɪ".repeat(limit);
            assert_eq!(bounded(&exact, limit), exact);
            let message = format!(
                "save recording: {}: disk full (os error 112)",
                "音🧪".repeat(2000)
            );
            let short = bounded(&message, limit);
            assert_eq!(short.chars().count(), limit);
            assert!(short.starts_with("save recording: "));
            assert!(short.contains("[omitted]"));
            assert!(short.ends_with("disk full (os error 112)"));
        }
    }
}
